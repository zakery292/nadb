(ns jepsen.nadb.final
  "After the load: is everything that was confirmed there? One client asks, step
  by step, when the faults are healed and nobody writes any more:

    :settle       all nodes run, one leads, and all data nodes have on disk and
                  applied what it has
    :peacekeeper  every row of the workload's tables, through the Peacekeeper
    :other-port   the same through the MySQL port of each other data node (which
                  hands statements to the Peacekeeper: the same data, another way)
    :other-leads  the Peacekeeper is killed, so that another data node leads and
                  answers from its own copy; until each data node has led
    :restart-all  all nodes killed together, once all is on every disk, and started
    :restarted, :restarted-other-port   the first two again

  A read counts only if the same node led in the same term, with no higher term
  anywhere, right before and right after it. MySQL has only the first read."
  (:require [clojure.string :as str]
            [clojure.tools.logging :refer [info]]
            [jepsen [control :as c]
                    [db :as jdb]
                    [generator :as gen]]
            [jepsen.mysql.client :as mc]
            [jepsen.nadb.db :as db]
            [next.jdbc :as j]
            [next.jdbc.result-set :as rs]))

(def lower {:builder-fn rs/as-unqualified-lower-maps})

(defn numbers [s] (mapv parse-long (remove str/blank? (str/split (str s) #","))))

(defn rows
  "key -> what is there: the list, the register's value, or true."
  [test conn]
  (let [q (fn [sql f] (into {} (map f) (j/execute! conn [sql] lower)))]
    (case (:workload test)
      :append (apply merge (for [i (range 3)] (q (str "select id, val as v from txn" i) (juxt :id (comp numbers :v)))))
      :linear (q "select id, v from `linear`" (juxt :id (comp numbers :v)))
      :wr     (q "select id, val as v from registers" (juxt :id :v))
      :set    (q "select id from elements" (juxt :id (constantly true))))))

(def workloads #{:append :linear :wr :set})

(defn until
  "f, once a second, until it gives something, or an error after `secs`."
  [secs what f]
  (let [end (+ (System/currentTimeMillis) (* 1000 secs))]
    (loop []
      (let [[r e] (try [(f) nil] (catch InterruptedException e (throw e)) (catch Exception e [nil e]))]
        (cond r r
              (< end (System/currentTimeMillis)) (throw (ex-info (str "not within " secs " s: " what) {} e))
              :else (do (Thread/sleep 500) (recur)))))))

(defn settled
  "Where all nodes are, if all is on every disk and applied by each data node."
  [test]
  (let [st (db/statuses test)
        pk (db/leading st)
        at (:buffer pk)
        data (set (db/data-nodes test))]
    (when (and pk
               (every? (fn [n] (let [s (st n)] (and s (= at (:buffer s) (:on-disk s))
                                                    (or (not (data n)) (= at (:commit s) (:applied s))))))
                       (:nodes test)))
      {:peacekeeper (:node pk), :term (:term pk), :positions st})))

(defn settle [test] (until 90 "all nodes up, one leading, all with the same log on disk and applied" #(settled test)))

(defn read-through
  "All rows through the port of a node: (f peacekeeper) says which."
  [test f]
  (if (= :mysql (:db-kind test))
    (with-open [conn (mc/open test (first (:nodes test)))] {:through (first (:nodes test)), :rows (rows test conn)})
    (until 60 "a read with the same Peacekeeper before and after it"
      (fn []
        (let [a (db/peacekeeper test)
              n (when a (f (:node a)))
              r (when n (with-open [conn (mc/open test n)] (rows test conn)))
              b (when r (db/peacekeeper test))]
          (when (and b (= (:node a) (:node b)) (= (:term a) (:term b)))
            {:through n, :peacekeeper (:node a), :term (:term a), :applied (:applied a), :rows r}))))))

(defn on [test nodes f]
  (c/on-nodes test nodes (fn [test node] (f (:db test) test node))))

(defn others [test pk] (remove #{pk} (db/data-nodes test)))

(defn through-others [test]
  (let [pk (:node (until 60 "a Peacekeeper" #(db/peacekeeper test)))]
    (vec (for [n (others test pk)] (read-through test (constantly n))))))

(defn each-leads
  "Kills who leads until every data node has led (the first one has been read).
  Which of two others comes to lead is chance: with 8 kills the third of three
  was missed about once in 60 runs of all tests."
  [test]
  (loop [led #{(:peacekeeper (settle test))}, reads [], tries 0]
    (if (or (every? led (db/data-nodes test)) (= 20 tries))
      (if (every? led (db/data-nodes test))
        reads
        (throw (ex-info (str "after " tries " kills these never led: " (str/join ", " (remove led (db/data-nodes test)))) {:led led})))
      (let [pk (:peacekeeper (settle test))
            _  (on test [pk] jdb/kill!)
            r  (try (read-through test identity)
                    (finally (on test [pk] jdb/start!)))]
        (settle test)
        (recur (conj led (:peacekeeper r)) (if (led (:peacekeeper r)) reads (conj reads r)) (inc tries))))))

(defn step! [test step]
  (case step
    :settle       (settle test)
    :peacekeeper  [(read-through test identity)]
    :other-port   (through-others test)
    :other-leads  (each-leads test)
    :restart-all  (let [before (settle test)]
                    (on test (:nodes test) jdb/kill!)
                    (on test (:nodes test) jdb/start!)
                    {:before before, :after (settle test)})
    :restarted            [(read-through test identity)]
    :restarted-other-port (through-others test)))

(defn invoke! [test op]
  (try (assoc op :type :ok, :value [(:value op) (step! test (:value op))])
       (catch InterruptedException e (throw e))
       (catch Exception e
         (info e "final" (:value op))
         (assoc op :type :fail, :error (str (.getMessage e) (some->> (.getCause e) .getMessage (str "; last: ")))))))

(defn steps [test]
  (if (= :mysql (:db-kind test))
    [:peacekeeper]
    [:settle :peacekeeper :other-port :other-leads :restart-all :restarted :restarted-other-port]))

(defn generator [test]
  (gen/on-threads #{0} (mapv (fn [s] {:f :final, :value s}) (steps test))))

(defn reads
  "[{:step ... :rows ...}] of a history; nil unless every step was done."
  [test history]
  (let [ok (filter #(and (= :final (:f %)) (= :ok (:type %))) history)]
    (when (= (steps test) (mapv (comp first :value) ok))
      (vec (for [o ok, :let [[s r] (:value o)], :when (vector? r), x r] (assoc x :step s, :time (:time o)))))))
