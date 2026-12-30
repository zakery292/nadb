(ns jepsen.nadb.confirmed
  "What became of every confirmed write. Elle at `serializable` says nothing
  about one that is gone: a write nobody read may stand after all the reads. This
  checker uses real time, and keeps three things apart:

  never checked   no successful read of its key began after it was confirmed:
                  during the load, and with the reads after it (jepsen.nadb.final)
  old at first    a read that began after the confirmation lacks it, but it is
                  there in the end: the answer was old
  absent          one of the reads after the load lacks it: it is lost

  A register shows only its last value. So a write counts as missing there if
  what was read had been confirmed before that write was even asked for.
  Also: writes that were refused (:fail) and are there all the same."
  (:require [jepsen [checker :as checker]
                    [history :as h]]
            [jepsen.nadb.final :as final]))

(defn sec [ns] (/ (Math/round (/ (double ns) 1e8)) 10.0))

(defn lists
  "Per operation: what it wrote [key element] and read [key set]."
  [op]
  (case (:f op)
    :add  {:wrote [[:all (:value op)]]}
    :read {:read [[:all (set (:value op))]]}
    :txn  {:wrote (for [[f k e] (:value op) :when (= :append f)] [k e])
           :read  (for [[f k v] (:value op) :when (= :r f)] [k (set v)])}
    nil))

(defn registers
  "The last write of each key, and reads before a write of its own."
  [op]
  (when (= :txn (:f op))
    {:wrote (vec (into {} (for [[f k v] (:value op) :when (= :w f)] [k v])))
     :read  (loop [[[f k v] & more] (:value op), own #{}, out []]
              (cond (nil? f) out
                    (= :w f) (recur more (conj own k) out)
                    (own k)  (recur more own out)
                    :else    (recur more own (conj out [k v]))))}))

(defn check [test history]
  (let [wr?    (= :wr (:workload test))
        parts  (if wr? registers lists)
        mine   (filter #(and (integer? (:process %)) (not= :final (:f %))) history)
        oks    (filter #(= :ok (:type %)) mine)
        begun  #(:index (h/invocation history %))
        ; [key value] -> when its writer was asked and confirmed
        writes (for [op oks, [k v] (:wrote (parts op))]
                 {:key k, :value v, :asked (begun op), :confirmed (:index op), :time (:time op)})
        writer (when wr? (into {} (map (juxt (juxt :key :value) identity)) writes))
        lacks? (if wr?
                 (fn [seen w] (and (not= seen (:value w))
                                   (or (nil? seen)
                                       (boolean (some-> (writer [(:key w) seen]) :confirmed (< (:asked w)))))))
                 (fn [seen w] (not (contains? seen (:value w)))))
        reads  (->> (for [op oks, :let [i (delay (begun op))], [k v] (:read (parts op))] [k {:begun @i, :seen v, :op op}])
                    (group-by first)
                    (into {} (map (fn [[k rs]] [k (vec (sort-by :begun (map second rs)))]))))
        ends   (final/reads test history)
        ends   (when ends
                 (mapv (fn [e] (assoc e :rows (case (:workload test)
                                                :set {:all (set (keys (:rows e)))}
                                                :wr  (:rows e)
                                                (update-vals (:rows e) set))))
                       ends))
        nothing (if wr? nil #{})
        judged (for [w writes
                     :let [later (drop-while #(< (:begun %) (:confirmed w)) (reads (:key w)))
                           olds  (filter #(lacks? (:seen %) w) later)
                           gone  (filter #(lacks? (get (:rows %) (:key w) nothing) w) ends)]]
                 (assoc w :unchecked (empty? later)
                          :old  (first (sort-by (comp :time :op) olds))
                          :gone (vec (for [g gone] [(:step g) (:peacekeeper g) (:through g)]))))
        judged (vec judged)
        absent (filter (comp seq :gone) judged)
        olds   (filter #(and (:old %) (empty? (:gone %))) judged)
        refused (when ends
                  (for [op mine :when (= :fail (:type op))
                        [k v] (:wrote (parts (h/invocation history op)))
                        :when (some #(let [s (get (:rows %) k nothing)] (if wr? (= s v) (contains? s v))) ends)]
                    {:key k, :value v, :refused (:index op)}))
        show   (fn [w] (-> (select-keys w [:key :value :confirmed :gone])
                           (assoc :confirmed-at (sec (:time w)))
                           (merge (when-let [r (:old w)] {:missing-in (:index (:op r)), :read-at (sec (:time (:op r)))}))))]
    {:valid?      (cond (or (seq absent) (seq olds) (seq refused)) false
                        ends true
                        :else :unknown)
     :confirmed   (count writes)
     :never-checked-by-the-load (count (filter :unchecked judged))
     :never-checked (if ends 0 (count (filter :unchecked judged)))
     :old-at-first (count olds)
     :absent      (if ends (count absent) :not-looked)
     :refused-but-there (if ends (count refused) :not-looked)
     :reads-after-the-load (if ends (mapv #(-> (dissoc % :rows :time) (assoc :keys (count (:rows %)))) ends) :not-all-done)
     :first-evidence-at (when-let [ts (seq (concat (keep (comp :time :op :old) judged)
                                                   (when (seq absent) [(apply min (map :time ends))])))]
                          (sec (apply min ts)))
     :examples    {:absent (mapv show (take 20 absent))
                   :old    (mapv show (take 20 olds))
                   :refused (vec (take 20 refused))}}))

(defn checker []
  (reify checker/Checker
    (check [_ test history _] (check test history))))
