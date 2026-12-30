(ns jepsen.nadb.gaps
  "How long clients had to do without, four figures kept apart:
  1. without any confirmed operation; 2. without a confirmed write; 3. from the
  moment a majority with a data node is healthy again to the first confirmed
  write. The third is worked out from what the nemesis logged: which nodes run,
  are not frozen, and hear each other. Not in that log: whether a restarted
  node has caught up. If the only healthy majority has a node that has not,
  that wait is in the figure too.
  4. :able-to-write estimates the same waits from a connected data copy
  covering the highest sampled commit. Samples can miss commits or catch-up.
  This does not test voting eligibility or the presence of a leader.
  The first two count from the start of the load to its end. Operations that got
  their answer only after the load are listed apart (:after-the-load)."
  (:require [clojure.string :as str]
            [jepsen.checker :as checker]
            [jepsen.nadb.db :as db]))

(defn sec [ns] (/ (Math/round (/ (double ns) 1e7)) 100.0))

(defn real?
  "A client's operation, but not closed-predicate's waiting for its rows."
  [op] (and (integer? (:process op)) (not (#{:await-init :final} (:f op)))))

(defn write? [op]
  (case (:f op)
    (:add :transfer :write :init :insert :delete :change-name :change-gender) true
    :txn (let [v (:value op)
               ; closed-predicate: [system txn]
               v (if (and (= 2 (count v)) (not (vector? (first v)))) (second v) v)]
           (boolean (some #(and (sequential? %) (not (#{:r :rp} (first %)))) v)))
    false))

(defn load-time
  "[start end] of the load: from the first thing a client asked for, as long as
  the run was told to last. What clients still wait for then is another matter."
  [test history]
  (let [t0 (or (:time (first (filter #(and (= :invoke (:type %)) (real? %)) history))) 0)]
    [t0 (+ t0 (long (* 1e9 (:time-limit test))))]))

(defn longest
  "The six longest stretches of the load without a confirmed operation, each with
  what the nemesis had done last when it began. The time before the first one
  (:from-the-start) and after the last one (:to-the-end) count."
  [test history counts?]
  (let [[start end] (load-time test history)
        gap (fn [a b nem nem' more]
              (merge {:seconds (sec (- b a)), :from (sec a), :fault-before nem
                      :fault-within (when (not= nem nem') nem')} more))]
    (loop [[o & more] (seq history), prev start, pnem [], nem [], any? false, out []]
      (cond (or (nil? o) (< end (:time o)))
            (vec (take 6 (sort-by (comp - :seconds)
                                  (conj out (gap prev end pnem nem (if any? {:to-the-end true} {:from-the-start true, :to-the-end true}))))))
            (and (= :nemesis (:process o)) (not= :log (:type o)))
            (recur more prev pnem [(:f o) (:value o) (sec (:time o))] any? out)
            (and (= :ok (:type o)) (real? o) (counts? o))
            (recur more (:time o) nem nem true
                   (conj out (gap prev (:time o) pnem nem (when-not any? {:from-the-start true}))))
            :else (recur more prev pnem nem any? out)))))

(defn after-the-load
  "Operations that were still under way when the load ended: how many, how they
  ended, and the longest waits, as seconds after the end and in all."
  [test history]
  (let [[_ end] (load-time test history)
        late (->> history
                  (reduce (fn [[open out] o]
                            (cond (not (real? o)) [open out]
                                  (#{:final} (:f o)) [open out]
                                  (= :invoke (:type o)) [(assoc open (:process o) o) out]
                                  :else (let [i (open (:process o))]
                                          [(dissoc open (:process o))
                                           (if (and i (< (:time i) end (:time o)))
                                             (conj out {:after-the-end (sec (- (:time o) end)), :took (sec (- (:time o) (:time i)))
                                                        :write (write? o), :ended (:type o), :index (:index o)})
                                             out)])))
                          [{} []])
                  second)]
    {:count (count late), :ended (frequencies (map :ended late))
     :seconds (reduce max 0.0 (map :after-the-end late))
     :longest (vec (take 6 (sort-by (comp - :after-the-end) late)))}))

(defn deeds
  "[what, when asked, when done, result]. The nemesis logs each deed twice."
  [history]
  (->> history (filter #(and (= :nemesis (:process %)) (not= :log (:type %))))
       (partition 2) (map (fn [[a b]] {:f (:f b), :asked (:time a), :time (:time b), :value (:value b)
                                       :peacekeeper (:peacekeeper b), :statuses (:statuses b)}))))

(defn after
  "The state of the cluster after a deed: which nodes are down, frozen, and
  whom each does not hear."
  [state {:keys [f value]}]
  (let [each (fn [s g] (if (map? value) (reduce-kv (fn [s n r] (g s n (let [r (if (map? r) (:did r) r)] (str/replace (if (keyword? r) (name r) (str r)) "-" " ")))) s value) s))]
    (case f
      :kill   (each state (fn [s n r] (if (re-find #"^(killed|not running)" r) (-> s (update :down conj n) (update :frozen disj n)) s)))
      :start  (each state (fn [s n r] (if (re-find #"^(started|running)" r) (update s :down disj n) s)))
      :pause  (each state (fn [s n r] (if (re-find #"^paused" r) (update s :frozen conj n) s)))
      :resume (each state (fn [s n r] (if (re-find #"^resumed" r) (update s :frozen disj n) s)))
      :start-partition (if (and (sequential? value) (= :isolated (first value)))
                         (update state :deaf #(merge-with into % (update-vals (second value) set)))
                         state)
      :stop-partition (assoc state :deaf {})
      state)))

(defn healthy?
  "Are there two nodes, one with data, that run and hear each other?"
  [{:keys [nodes data down frozen deaf]}]
  (boolean (some (fn [[a b]]
                   (and (or (data a) (data b))
                        (not-any? #(or (down %) (frozen %)) [a b])
                        (not (contains? (get deaf a #{}) b))
                        (not (contains? (get deaf b #{}) a))))
                 (for [a nodes, b nodes :when (neg? (compare a b))] [a b]))))

(defn observe
  "Track the greatest sampled commit, including witnesses. A node can vouch
  for a prefix by commit or applied, never by the length of an uncommitted
  suffix. A crash preserves evidence only through the sampled disk position."
  [s {:keys [f value peacekeeper statuses]}]
  (let [record (fn [s n r]
                 (if-let [k (when (and n (map? r))
                              (some->> (keep r [:commit :applied]) seq (apply max)))]
                   (-> s (update :high (fnil max 0) k)
                       (update-in [:prefix n] (fnil max 0) k))
                   s))
        s (reduce-kv record (record s (:node peacekeeper) peacekeeper) (or statuses {}))]
    (if (and (#{:kill :pause} f) (map? value))
      (reduce-kv
       (fn [s n r]
         (let [s (record s n r)
               did (if (map? r) (:did r) r)]
           (if (and (= :kill f) (#{:killed :not-running "killed" "not running"} did)
                    (not ((:down s) n)))
             (update-in s [:prefix n] #(min (or % 0) (or (:on-disk r) 0)))
             s)))
       s value)
      s)))

(defn current-data
  "A data node with evidence through the highest observed commit, itself
  connected in both directions to a majority in this three-node harness."
  [{:keys [nodes data down frozen deaf high prefix]}]
  (let [up? #(not (or (down %) (frozen %)))]
    (when (pos? (or high 0))
      (some (fn [a]
              (when (and (data a) (up? a) (>= (get prefix a 0) high)
                         (some #(and (not= a %) (up? %)
                                     (not (contains? (deaf a) %))
                                     (not (contains? (deaf %) a))) nodes))
                a)) nodes))))

(defn able-window
  "Use the same majority recovery and endpoint as the original clock. Start
  at the beginning of the last uninterrupted stretch with evidence through
  the observed commit. A missing sample gives no duration, never zero."
  [steps w]
  (let [window (take-while (fn [[_ d ok]] (and ok (or (nil? w) (<= (:time d) w)))) steps)
        start (reduce (fn [acc [s d _]]
                        (when-let [n (current-data s)]
                          (or acc {:at (sec (:time d)) :by (:f d) :node n
                                   :commit (:high s) :time (:time d)})))
                      nil window)]
    (cond
      (nil? w) {:reason :no-write-in-window}
      (nil? start) {:reason :no-current-copy-observed}
      :else (assoc (dissoc start :time) :first-write (sec (- w (:time start)))))))

(defn recoveries
  "One entry for each time a healthy majority came back: seconds to the first
  confirmed write; :lost-again-after if the majority went first (counted to
  when that deed was done; it was asked for up to 5 s earlier)."
  [test history]
  (let [start  {:nodes (:nodes test), :data (set (db/data-nodes test)), :down #{}, :frozen #{}, :deaf {}}
        writes (vec (map :time (filter #(and (= :ok (:type %)) (real? %) (write? %)) history)))
        steps  (->> (deeds history)
                    (reductions (fn [[s _ _] d] (let [s' (after (observe s d) d)] [s' d (healthy? s')])) [start nil true]))]
    (loop [[[_ _ was] & [[s d now] & _ :as more]] steps, out []]
      (if (nil? d)
        out
        (recur more
               (if (and now (not was))
                 (let [t     (:time d)
                       lost  (some (fn [[_ d' ok]] (when-not ok (:time d'))) (rest more))
                       w     (first (drop-while #(< % t) writes))]
                   (conj out (merge {:able (able-window more (when (and w (or (nil? lost) (<= w lost))) w))
                                     :at (sec t), :by (:f d)
                                     :out-of-action (vec (sort (into (:down s) (:frozen s))))}
                                    (cond (nil? w) {:first-write nil}
                                          (and lost (< lost w)) {:first-write nil, :lost-again-after (sec (- lost t))}
                                          :else {:first-write (sec (- w t))}))))
                 out))))))

(defn checker []
  (reify checker/Checker
    (check [_ test history _]
      (let [any (longest test history (constantly true))
            wr  (longest test history write?)
            rec (when-not (= :mysql (:db-kind test)) (recoveries test history))]
        {:valid? true
         :any-success   {:seconds (:seconds (first any)), :longest any}
         :write-success {:seconds (:seconds (first wr)), :longest wr}
         :after-the-load (after-the-load test history)
         :healthy-majority-to-write
         {:seconds (when-let [xs (seq (keep :first-write rec))] (apply max xs))
          :times (when rec (mapv #(dissoc % :able) rec))}
         :able-to-write
         {:seconds (when-let [xs (seq (keep (comp :first-write :able) rec))] (apply max xs))
          :unknown (count (filter #(= :no-current-copy-observed (get-in % [:able :reason])) rec))
          :times (mapv #(assoc (:able %) :majority-at (:at %)) rec)}}))))
