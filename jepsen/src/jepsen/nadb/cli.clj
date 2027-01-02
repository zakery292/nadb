(ns jepsen.nadb.cli
  "Command line of the nadb tests. The workloads append, closed-predicate, mav
  and nonrepeatable-read and the MySQL client are jepsen-io/mysql's."
  (:gen-class)
  (:require [clojure.java.shell :refer [sh]]
            [clojure.string :as str]
            [jepsen [checker :as checker]
                    [cli :as cli]
                    [generator :as gen]
                    [history :as h]
                    [nemesis :as nemesis]
                    [store :as store]
                    [tests :as tests]]
            [jepsen.checker.timeline :as timeline]
            [jepsen.nemesis.combined :as nc]
            [jepsen.mysql [append :as append]
                          [cli :as mysql.cli]
                          [closed-predicate :as closed-predicate]
                          [mav :as mav]
                          [nonrepeatable-read :as nonrepeatable-read]]
            [jepsen.nadb [client :as nadb.client]
                         [confirmed :as confirmed]
                         [db :as nadb.db]
                         [final :as final]
                         [gaps :as gaps]
                         [level :as level]
                         [linear :as linear]
                         [manifest :as manifest]
                         [remote :as remote]
                         [settled :as settled]
                         [workloads :as w]]))

(def workloads
  {:append             append/workload
   :closed-predicate   closed-predicate/workload
   :mav                mav/workload
   :nonrepeatable-read nonrepeatable-read/workload
   :set                w/set-workload
   :bank               w/bank-workload
   :bank-lock          w/bank-workload
   :bank-cond          w/bank-workload
   :wr                 w/wr-workload
   :linear             linear/workload})

(def three ["10.77.7.11" "10.77.7.12" "10.77.7.13"])

(defn link-cut
  "Two nodes that do not hear each other while the third hears both (Jepsen's
  bridge, for three nodes)."
  [[a b]] {a #{b}, b #{a}})

(defn with-peacekeeper
  "Writes into the history who led right before each fault (:peacekeeper; nil if
  nobody could be found) and what the fault was to hit (:aimed-at). A partition
  for :asleep cuts off the node that was paused last."
  ([nem] (with-peacekeeper nem (atom nil)))
  ([nem asleep]
   (reify
     nemesis/Reflection (fs [_] (nemesis/fs nem))
     nemesis/Nemesis
     (setup! [_ test] (with-peacekeeper (nemesis/setup! nem test) asleep))
     (invoke! [_ test op]
       (if (#{:kill :pause :start-partition} (:f op))
         (let [sts   (nadb.db/statuses test)
               p     (nadb.db/leading sts)
               n     @asleep
               alone (into {n (set (remove #{n} (:nodes test)))} (for [m (:nodes test) :when (not= m n)] [m #{n}]))
               done  (cond (not= :asleep (:value op)) (nemesis/invoke! nem test op)
                           n     (nemesis/invoke! nem test (assoc op :value alone))
                           :else (assoc op :value :nobody-asleep))]
           (when (= :pause (:f op))
             (reset! asleep (when (map? (:value done)) (first (keys (:value done))))))
           (assoc done :aimed-at (:value op) :statuses sts
                  :peacekeeper (select-keys p [:node :term :applied])))
         (nemesis/invoke! nem test op)))
     (teardown! [_ test] (nemesis/teardown! nem test)))))

(defn asleep
  "A machine that sleeps through its replacement: the Peacekeeper is frozen, for
  longer than the others need to elect one and confirm writes; cut off while it
  still sleeps; then it wakes, and hears from nobody that it has been replaced.
  What clients asked it meanwhile lies in its sockets. (Woken with its links whole
  it often hears from its successor first, and an old answer is a matter of luck.)"
  []
  (gen/cycle
    [(gen/sleep 2)
     {:type :info, :f :pause, :value :primaries}
     (gen/sleep 4)
     {:type :info, :f :start-partition, :value :asleep}
     {:type :info, :f :resume, :value :all}
     (gen/sleep 2)
     {:type :info, :f :stop-partition, :value nil}]))

(defn aims
  "Faults aimed at the Peacekeeper: how many hit the node that led? For kill and
  pause that node said so itself right before; for a partition the node cut off
  is the one that led."
  []
  (reify checker/Checker
    (check [_ _ history _]
      (let [ds   (filter #(and (= :nemesis (:process %)) (= :primaries (:aimed-at %))) history)
            hit? (fn [{:keys [f value peacekeeper]}]
                   (case f
                     (:kill :pause) (and (map? value) (seq value) (every? #(and (map? %) (= :peacekeeper (:role %)) (#{:killed :paused} (:did %))) (vals value)))
                     (let [cut (second value)] (and (map? cut) (= 2 (count (get cut (:node peacekeeper))))))))]
        {:valid? true
         :aimed (count ds), :hit (count (filter hit? ds))
         :not (vec (for [d ds :when (not (hit? d))] (select-keys d [:index :f :value :peacekeeper])))}))))

(defn fell
  "Did a node end that nobody killed: a crash, or a refusal to start (a nadb that
  finds files missing in its directory does not start)? kill -9 takes no files
  away, so either is a finding, and the run is invalid."
  []
  (reify checker/Checker
    (check [_ test _ _]
      (let [f (nadb.db/fallen test)]
        {:valid? (empty? f), :nodes f}))))

(defn nemesis-package
  "Not nemesis.combined's own nemesis-package: that one sets up the clock
  nemesis too, wanted or not, and here a clock belongs to the whole machine."
  [{:keys [db nodes nemesis] :as opts}]
  (let [o {:db db, :nodes nodes, :faults (set nemesis), :interval (:nemesis-interval opts)
           :partition {:targets (vec (mapcat {:one [:one], :ring [:majorities-ring], :primaries [:primaries]
                                               :link [(link-cut (take 2 nodes)) (link-cut (drop 1 nodes))]}
                                              (:partitions opts)))}
           :pause {:targets (:pause-targets opts)}
           :kill  {:targets (:kill-targets opts)}}]
    (if (:asleep (:faults o))
      ; (The nemeses of the two packages, and an order of its own for what they do.)
      (let [o (assoc o :faults #{:pause :partition})
            p (nc/compose-packages [(nc/partition-package o) (nc/db-package o)])]
        (assoc p :nemesis (with-peacekeeper (:nemesis p)), :generator (asleep)))
      (update (nc/compose-packages
                (cond-> []
                  (:partition (:faults o))                 (conj (nc/partition-package o))
                  (some #{:kill :pause} (:faults o))       (conj (nc/db-package o))))
              :nemesis with-peacekeeper))))

(defn error-counts
  "How often each error came, by outcome: what the server said, in its words."
  []
  (reify checker/Checker
    (check [_ _ history _]
      {:valid? true
       :errors (->> history
                    (filter #(and (integer? (:process %)) (:error %)))
                    (map (juxt :type :f (fn [o] (let [e (:error o)] (if (map? e) (:type e e) e)))))
                    frequencies
                    (sort-by val >)
                    (take 40)
                    vec)})))

(defn stats
  "Attempts and outcomes. closed-predicate's clients also wait for the rows of a
  new key (:await-init); those reads are counted under :waiting only."
  []
  (reify checker/Checker
    (check [_ _ history _]
      (let [done  (filter #(and (integer? (:process %)) (#{:ok :fail :info} (:type %))) history)
            tally (fn [ops] (let [m (frequencies (map :type ops))]
                              {:count (count ops), :ok-count (:ok m 0), :fail-count (:fail m 0), :info-count (:info m 0)}))
            real  (filter gaps/real? done)]
        (merge {:valid? true, :by-f (update-vals (group-by :f real) tally)
                :waiting (tally (filter #(= :await-init (:f %)) done))}
               (tally real))))))

(defn stretches
  "For each thing the nemesis did: the seconds until the first confirmed
  operation after it, and the longest stretch without one before its next deed."
  []
  (reify checker/Checker
    (check [_ test history _]
      (let [load-end (second (gaps/load-time test history))
            sec   #(/ (Math/round (/ (double %) 1e8)) 10.0)
            oks   (vec (map :time (filter #(and (= :ok (:type %)) (gaps/real? %)) history)))
            ; Deeds come as two entries, what was asked and what was done.
            deeds (->> history (filter #(and (= :nemesis (:process %)) (not= :log (:type %))))
                       (partition 2) (map (fn [[a b]] [(:f a) (:value a) (:time b) (:value b)])))]
        {:valid? true
         :deeds (vec (for [[[f v t done] nxt] (partition 2 1 [nil] deeds)
                           :let [end  (if nxt (nth nxt 2) load-end)
                                 in   (filter #(< t % end) oks)
                                 pts  (concat [t] in [end])]
                           :when (and end (< t end))]
                       {:at (sec t), :f f, :what (if (= :start-partition f) [v done] done)
                        :first-ok (when (seq in) (sec (- (first in) t)))
                        :longest (sec (apply max (map - (rest pts) pts)))}))}))))

;; (Maps of keys to results are left out: a sorted one with numbers for keys
;; cannot even be asked for a keyword.)
(defn maps-in [r] (filter #(and (map? %) (keyword? (first (keys %)))) (tree-seq coll? #(if (map? %) (vals %) (seq %)) r)))

(defn anomalies
  "What a workload's checker found, also where its results are nested
  (closed-predicate has one for each key)."
  [r]
  (let [ms    (maps-in r)
        types (->> ms (mapcat :anomaly-types) (remove #{:empty-transaction-graph}) distinct sort)
        b     (:balance r)]
    (concat types
            (when (:sum r) (keys (:errors (:sum r))))
            (when (and b (not (:valid? b))) [:below-zero])
            (when (seq (:errs r)) [(str (count (:errs r)) " bad reads")])
            (when (pos? (:lost-count r 0)) [(str (:lost-count r) " lost")])
            (when (and (false? (:valid? r)) (empty? types) (not (:sum r)) (empty? (:errs r)) (zero? (:lost-count r 0)))
              [:invalid-see-results]))))

(defn elle-evidence
  "Seconds into the run by which the first of the anomalies was complete."
  [r]
  (let [t (fn [a] (seq (keep :time (filter :process (maps-in a)))))
        ts (for [m (maps-in r), as (vals (:anomalies m)), a (when (sequential? as) as) :let [x (t a)] :when x] (apply max x))
        ; (The bank's checker names the first wrong read, others all of them.)
        ts (concat ts (keep #(:time (:op (:first-error %))) (maps-in r)) (keep :time (:errs r)))]
    (when (seq ts) (confirmed/sec (apply min ts)))))

(defn checked-model
  "What the checker of this run holds the history against."
  [{:keys [workload expected-consistency-model isolation]}]
  (case workload
    (:append :wr) (str (name expected-consistency-model) "+confirmed-writes-in-real-time-and-after-restart")
    :closed-predicate (name expected-consistency-model)
    :linear "strict-serializable+confirmed-writes-in-real-time-and-after-restart"
    :set "confirmed-inserts-in-real-time-and-after-restart"
    :bank (if (= :serializable isolation)
            "sum-of-each-read,none-below-zero"
            ; Two withdrawals may both find enough at these levels, by the
            ; standard and in MySQL: counted, not an error.
            (str "sum-of-each-read(below-zero-is-allowed-at-" (name isolation) "-and-only-counted)"))
    (:bank-lock :bank-cond) "sum-of-each-read,none-below-zero"
    "second-read-fits-first"))

(defn keep-data!
  "The nodes' data directories: into the run's folder unless the run is valid."
  [test r]
  (let [d (str nadb.db/home "/nodes-kept")]
    (when-not (or (= :mysql (:db-kind test)) (true? (:valid? r)))
      (let [x (sh "tar" "-C" nadb.db/home "-I" "xz -T1 -1" "-cf" (.getPath (store/path! test "data-nodes.tar.xz")) "nodes-kept")]
        (when-not (zero? (:exit x)) (throw (ex-info "could not keep the data directories" x)))))
    (sh "rm" "-rf" d)))

(defn summarized
  "Adds one line for the run to store/summary.tsv."
  [inner]
  (reify checker/Checker
    (check [_ test history opts]
      (let [r (checker/check inner test history opts)
            s (:stats r)
            n (:count s 0) f (:fail-count s 0) i (:info-count s 0)
            g (:gap r)
            line
              (str (str/join "\t" [(str (:start-time test)) (:name test) (:time-limit test)
                                   (str "ops=" n) (str "ok=" (- n f i)) (str "fail=" f) (str "info=" i)
                                   (str "waiting=" (:count (:waiting s) 0))
                                   (str "no-success=" (:seconds (:any-success g)))
                                   (str "no-write=" (:seconds (:write-success g)))
                                   (str "majority-to-write=" (or (:seconds (:healthy-majority-to-write g)) "-"))
                                   (str "after-load=" (:seconds (:after-the-load g)))
                                   (str "peacekeeper-hit=" (let [a (:aims r)] (if (pos? (:aimed a 0)) (str (:hit a) "/" (:aimed a)) "-")))
                                   (str "fell=" (count (:nodes (:fell r))))
                                   (str "level=" (name (:isolation test)) (if (:valid? (:level r)) ",read-back" ",NOT-SO"))
                                   (str "served=" (let [t (:told r)]
                                                    (if (pos? (+ (:told t 0) (:null t 0)))
                                                      (str "told:" (:told t) ",null:" (:null t) ",old-term:" (:count (:old-term t)) ",behind:" (:count (:behind t))
                                                           ",two-nodes:" (count (:two-nodes t)) ",different:" (:count (:different t)))
                                                      "not-told")))
                                   (str "checked=" (checked-model test))
                                   (str "valid=" (:valid? r))
                                   (str "workload=" (:valid? (:workload r)))
                                   (vec (anomalies (:workload r)))
                                   (let [c (:confirmed r)]
                                     (if (:confirmed c)
                                       (str "confirmed writes: " (:confirmed c)
                                            " never-checked-by-the-load=" (:never-checked-by-the-load c)
                                            " never-checked=" (:never-checked c)
                                            " old-at-first=" (:old-at-first c)
                                            " absent=" (if (number? (:absent c)) (:absent c) "not-looked")
                                            " refused-but-there=" (if (number? (:refused-but-there c)) (:refused-but-there c) "not-looked"))
                                       ""))
                                   (str "first-evidence=" (let [ts (remove nil? [(elle-evidence (:workload r)) (:first-evidence-at (:confirmed r))])]
                                                            (if (seq ts) (apply min ts) "-")))
                                   (if-let [b (:balance (:workload r))]
                                     (str "reads=" (:reads b) " below-zero=" (:below-zero b) " lowest=" (:lowest b)) "")
                                   (str "able-to-write=" (or (:seconds (:able-to-write g)) "-"))
                                   (str "able-unknown=" (get-in g [:able-to-write :unknown] 0))])
                   "\n")]
        (spit "store/summary.tsv" line :append true)
        (spit (store/path! test "summary.tsv") line)
        (keep-data! test r)
        (manifest/ended! test {:checked (checked-model test), :summary (str/trim line), :valid? (:valid? r)})
        r))))

(defn nadb-test [opts]
  (let [mysql?   (= :mysql (:db opts))
        opts     (assoc opts
                        :db-kind (:db opts)
                        :faults (:nemesis opts)
                        :nodes (if mysql? ["10.77.7.19"] three)
                        :shape (if mysql? :mysql (:shape opts)))
        workload ((workloads (:workload opts)) opts)
        db       ((if mysql? nadb.db/mysql nadb.db/nadb) opts)
        nem      (if (or mysql? (empty? (:nemesis opts)))
                   nc/noop
                   (nemesis-package (assoc opts :db db)))
        t        (:time-limit opts)
        ; The last faults are healed 20 s before the clients stop.
        calm     (min 20 (quot t 3))
        clients  (gen/stagger (/ (:rate opts)) (:generator workload))
        clients  (if-let [s (:side-generator workload)] (gen/any clients s) clients)
        clients  (or (:whole-generator workload) clients)]
    (merge tests/noop-test
           opts
           (select-keys workload [:accounts :total-amount :max-transfer])
           {:name      (str (if mysql? "mysql" (str "nadb-" (name (:shape opts)) "-" (name (:durability opts))))
                            "-" (name (:workload opts))
                            "-" (mysql.cli/short-isolation (:isolation opts))
                            "-" (if (seq (:nemesis opts)) (str/join "+" (map name (:nemesis opts))) "healthy")
                            (when (:drop-acked opts) "-LYING")
                            (when (:old-reads opts) "-OLD-READS")
                            (when (:wrong-level opts) "-WRONG-LEVEL"))
            :pure-generators true
            :logging   {:overrides {"org.mariadb.jdbc" :error}}
            :os        (manifest/os)
            :remote    remote/remote
            :db        db
            :client    (nadb.client/around (:client workload))
            :nemesis   (:nemesis nem)
            :generator (gen/phases
                         (->> clients
                              (gen/nemesis
                                [(gen/time-limit (- t calm) (:generator nem))
                                 (:final-generator nem)])
                              (gen/time-limit t))
                         (when-let [f (:final-generator workload)]
                           (gen/clients (gen/time-limit 60 f)))
                         (when (final/workloads (:workload opts))
                           (gen/clients (final/generator {:db-kind (:db-kind opts)}))))
            :checker   (summarized (checker/compose
                         {:stats      (stats)
                          :errors     (error-counts)
                          :gap        (gaps/checker)
                          :stretches  (stretches)
                          :exceptions (checker/unhandled-exceptions)
                          :timeline   (timeline/html)
                          :level      (level/checker)
                          :told       (level/told)
                          :aims       (aims)
                          :fell       (fell)
                          :confirmed  (if (final/workloads (:workload opts))
                                        (confirmed/checker)
                                        (checker/unbridled-optimism))
                          ; (The reads after the load are the checker's above.)
                          :workload   (let [c (:checker workload)]
                                        (reify checker/Checker
                                          (check [_ test history o]
                                            (settled/settle
                                              (when (#{:append :wr} (:workload opts)) (:expected-consistency-model opts))
                                              (checker/check c test (h/remove #(= :final (:f %)) history) o)))))}))})))

(defn faults [s] (if (= s "none") [] (mapv keyword (str/split s #","))))

(def options
  [[nil "--db DB" "nadb, or mysql: a single MySQL 8.0 to compare with (no faults)"
    :default :nadb :parse-fn keyword :validate [#{:nadb :mysql} "nadb or mysql"]]
   [nil "--shape SHAPE" "2d1w (two data nodes, a witness) or 3d"
    :default :2d1w :parse-fn keyword :validate [#{:2d1w :3d} "2d1w or 3d"]]
   [nil "--durability LEVEL" "nadb serve --durability"
    :default :instant :parse-fn keyword :validate [#{:default :instant} "default or instant"]]
   ["-w" "--workload NAME" "Which workload"
    :default :append :parse-fn keyword :validate [workloads (cli/one-of workloads)]]
   ["-i" "--isolation LEVEL" "read-committed, repeatable-read or serializable"
    :default :serializable :parse-fn keyword
    :validate [#{:read-uncommitted :read-committed :repeatable-read :serializable} "no such level"]]
   [nil "--expected-consistency-model MODEL" "What Elle checks for; without it the isolation level's own"
    :parse-fn keyword]
   [nil "--nemesis FAULTS" "none, or of kill,pause,partition; or asleep: frozen, replaced, cut off, woken"
    :default [] :parse-fn faults :validate [#(or (= [:asleep] %) (every? #{:kill :pause :partition} %)) "kill, pause, partition; or asleep alone"]]
   [nil "--nemesis-interval SECS" "About so long between faults" :default 7 :parse-fn read-string]
   [nil "--kill-targets TARGETS" "one,primaries,majority,all" :default [:one :primaries] :parse-fn faults]
   [nil "--pause-targets TARGETS" "one,primaries,majority,all" :default [:one :primaries] :parse-fn faults]
   ["-r" "--rate HZ" "Operations per second, about" :default 200 :parse-fn read-string]
   [nil "--key-count N" "Keys in use at one time" :default 10 :parse-fn parse-long]
   [nil "--max-txn-length N" "Operations in a transaction" :default 4 :parse-fn parse-long]
   [nil "--max-writes-per-key N" "Writes to one key" :default 256 :parse-fn parse-long]
   [nil "--no-key" "No cluster key: nodes with --insecure-lan, anybody may log in"]
   [nil "--partitions KINDS" "of link,primaries,one,ring; isolating the Peacekeeper is primaries"
    :default [:link :primaries :one :ring] :parse-fn faults
    :validate [(partial every? #{:link :primaries :one :ring}) "link, primaries, one, ring"]]
   [nil "--drop-acked N" "The client confirms every Nth pure write without sending it: must be reported"
    :parse-fn parse-long]
   [nil "--old-reads N" "linear: every Nth read is answered with an older value: must be reported"
    :parse-fn parse-long]
   [nil "--wrong-level LEVEL" "Connections get this isolation level, not the run's own: must be reported"
    :parse-fn keyword :validate [#{:read-uncommitted :read-committed :repeatable-read :serializable} "no such level"]]
   ["-l" "--log-sql" "Log SQL (some workloads)"]])

(defn -main [& args]
  (cli/run! (merge (cli/single-test-cmd
                     {:test-fn  #(nadb-test (assoc % :arguments (vec args)))
                      :opt-spec options
                      :opt-fn   (fn [p] (update-in p [:options :expected-consistency-model]
                                                   #(or % (get-in p [:options :isolation]))))})
                   (cli/serve-cmd))
            args))
