(ns jepsen.nadb.level
  "Every connection of every workload gets the isolation level the run is named
  after and is asked what it has; the answer is asked again after each confirmed
  operation, together with who answered it. Not all clients did that themselves.

  What nadb says of a SELECT, in that SELECT itself (@@nadb_node, @@nadb_term,
  @@nadb_applied): the node proven to lead for it, in which term, and up to
  which log entry it read; NULL if it does not know. `linear` and `set` ask in
  every read; writes cannot. A version without them, and all else: :not-told."
  (:require [clojure.string :as str]
            [clojure.tools.logging :refer [warn]]
            [jepsen.checker :as checker]
            [jepsen.mysql.client :as mc]
            [jepsen.util :refer [timeout]]
            [next.jdbc :as j]
            [next.jdbc.result-set :as rs]))

(def seen "Connections opened, and those without the level." (atom {:connections 0, :wrong []}))
(def tells? "Does this version have the variables? nil: not known yet." (atom nil))
(def columns "For the list of a SELECT." ", @@nadb_node as node, @@nadb_term as term, @@nadb_applied as applied")

(def lower {:builder-fn rs/as-unqualified-lower-maps})
(defn level-of [s] (keyword (str/lower-case (if (keyword? s) (name s) (str s)))))

(defn tells!
  "Only an answer of the node, not a lost connection, says no."
  [test conn]
  (when (nil? @tells?)
    (if (= :mysql (:db-kind test))
      (reset! tells? false)
      (try (j/execute-one! conn ["select @@nadb_node, @@nadb_term, @@nadb_applied"])
           (reset! tells? true)
           (catch java.sql.SQLException e
             (if (and (pos? (.getErrorCode e)) (re-find #"nadb_node" (str (.getMessage e))))
               (reset! tells? false)
               (throw e)))))))

(defn asked "SELECT <list>, and who served it, if this version says it." [select-list rest-of-it]
  (str "select " select-list (when @tells? columns) " " rest-of-it))

(defn of-rows
  "What the rows of one answer say; nil if this version does not, or no row."
  [rows]
  (when-let [said (and @tells? (seq (distinct (map #(select-keys % [:node :term :applied]) rows))))]
    (if (next said) {:node :DIFFERENT, :said (vec (take 5 said))}
        (let [{:keys [node term applied]} (first said)]
          {:node (or node :null), :term term, :applied applied}))))

(defn level! [test node conn]
  ; --wrong-level: every connection gets that one instead; the run has to fail.
  (tells! test conn)
  (mc/set-transaction-isolation! conn (or (:wrong-level test) (:isolation test)))
  (let [has (level-of (:level (j/execute-one! conn ["select @@transaction_isolation as level"] lower)))]
    (swap! seen (fn [s] (cond-> (update s :connections inc)
                          (not= has (:isolation test)) (update :wrong #(vec (take 20 (conj % [node has]))))))))
  conn)

(defn with-level [open]
  (fn opened
    ([test node] (opened test node {}))
    ; ({:db nil}: the connection that makes the database.)
    ([test node opts] (let [conn (open test node opts)]
                        (if (contains? opts :db) conn (level! test node conn))))))

(defonce wrapped (alter-var-root #'mc/open with-level))

(defn served
  "After an operation, on its connection: the level, beside what the operation
  itself was told. Asking takes a moment, by which the operation ends later in
  the history than it did: :asked-ms says how long."
  [told conn]
  (let [t0 (System/nanoTime)
        r  (try (timeout 3000 {:level :no-answer} (j/execute-one! conn ["select @@transaction_isolation as level"] lower))
                (catch InterruptedException e (throw e))
                (catch Exception _ {:level :no-answer}))]
    (merge {:level (level-of (:level r))}
           (or told {:node :not-told})
           (let [ms (quot (- (System/nanoTime) t0) 1000000)] (when (< 5 ms) {:asked-ms ms})))))

(defn checker
  "Invalid if any connection or confirmed operation had another level. An
  operation whose connection was lost before it could be asked again
  (:no-answer) had been asked when it was opened."
  []
  (reify checker/Checker
    (check [_ test history _]
      (let [has   (->> history (filter #(and (= :ok (:type %)) (:served %))) (map (comp level-of :level :served)) frequencies)
            other (dissoc has (:isolation test) :no-answer)
            {:keys [connections wrong]} @seen]
        {:valid? (and (pos? connections) (empty? wrong) (empty? other) (pos? (get has (:isolation test) 0)))
         :level (:isolation test), :connections connections, :wrong-connections wrong
         :operations has}))))

(defn told
  "Do the answers that say who served them fit together? By the client's clock,
  each against those that had arrived before it was asked for:
    :old-term    its term is lower than one of theirs
    :behind      it read less of the log than one of them
    :two-nodes   terms in which two nodes answered
    :different   rows of one answer that say different things
  They are single SELECTs, so none may be: a read of the present sees all that
  an earlier one saw. (Not so for reads in a transaction: a snapshot may be
  behind.) :null counts what nadb said it does not know. This is recorded, as
  :fits?, and judges nothing: it names the node of an old answer that the
  workload's checker found in the values."
  []
  (reify checker/Checker
    (check [_ _ history _]
      (loop [[o & more] history, began {}, term 0, applied 0, r {:told 0, :null 0, :by {}, :old-term [], :behind [], :different []}]
        (if (nil? o)
          (let [two (->> (keys (:by r)) (group-by :term) (filter #(< 1 (count (val %)))) keys vec)
                bad (fn [k] {:count (count (k r)), :first (vec (take 20 (k r)))})]
            (assoc r :valid? true
                     :fits? (and (empty? two) (every? #(empty? (% r)) [:old-term :behind :different]))
                     :two-nodes two, :old-term (bad :old-term), :behind (bad :behind), :different (bad :different)))
          (let [{n :node t :term a :applied :as s} (:served o)
                p (:process o)]
            (cond
              (not (number? p)) (recur more began term applied r)
              (= :invoke (:type o)) (recur more (assoc began p [term applied]) term applied r)
              (= :DIFFERENT n) (recur more began term applied (update r :different conj (:index o)))
              (or (= :null n) (and (number? n) (not (and t a)))) (recur more began term applied (update r :null inc))
              (not (and (= :ok (:type o)) (number? n))) (recur more began term applied r)
              :else
              (let [[t0 a0] (get began p [0 0])
                    e (assoc (select-keys s [:node :term :applied]) :index (:index o))]
                (recur more began (max term t) (max applied a)
                       (cond-> (-> r (update :told inc) (update-in [:by {:node n :term t}] (fnil inc 0)))
                         (< t t0) (update :old-term conj (assoc e :after-term t0))
                         (< a a0) (update :behind conj (assoc e :after-applied a0))))))))))))
