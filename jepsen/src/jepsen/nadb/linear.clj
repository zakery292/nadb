(ns jepsen.nadb.linear
  "Does every read show what was confirmed before it began? One statement per
  operation, each on one row: append a number to a list, or read the list,
  autocommit. Elle checks it as strict-serializable, real time included; with
  one row and one statement that is linearizability of each row.

  What it looks for: a Peacekeeper that was frozen or cut off, comes back and
  answers from its old state. Sixteen slow readers keep their connections, also
  after an error, and begin a read now and then; so some begin while the node is
  frozen and another one already leads and confirms writes. A read that was
  under way before would prove nothing: it may show the old state."
  (:require [clojure.string :as str]
            [jepsen [checker :as checker]
                    [client :as client]
                    [core :as jepsen]
                    [generator :as gen]
                    [util :refer [timeout]]]
            [jepsen.tests.cycle.append :as append]
            [jepsen.mysql.client :as c]
            [jepsen.nadb [client :refer [describe]]
                         [level :as level]]
            [clj-commons.slingshot :refer [throw+]]
            [next.jdbc :as j]))

(def slow-readers 16)

(defn connect [test node] (c/open test node))

(defn read-list
  "[the list, who served the read]"
  [conn k]
  (let [r (j/execute-one! conn [(level/asked "v" "from `linear` where id = ?") k] level/lower)]
    [(when-let [s (:v r)] (mapv parse-long (remove str/blank? (str/split s #",")))) (when r (level/of-rows [r]))]))

(defn old-value
  "--old-reads N: every Nth read is answered with what was read of that row a
  second or longer ago. The checker has to find it."
  [test counter seen k fresh]
  (let [now   (System/currentTimeMillis)
        [t v :as old] (get @seen k)]
    (when (or (nil? old) (< 3000 (- now t))) (swap! seen assoc k [now fresh]))
    (if (and old (zero? (mod (swap! counter inc) (:old-reads test))) (< 1000 (- now t) 3000)) v fresh)))

(defrecord LinearClient [node conn counter seen]
  client/Client
  (open! [this test node] (assoc this :node node :conn (atom (connect test node))))
  (setup! [_ test]
    (when (= (jepsen/primary test) node)
      (locking test
        (j/execute! @conn ["create table if not exists `linear` (id int not null primary key, v text)"]))))
  (invoke! [_ test op]
    (let [[f k v] (when (= :txn (:f op)) (first (:value op)))]
      (cond
        (= :append f)
        ; Errors of writes go to jepsen.nadb.client/outcome.
        (timeout 10000 (assoc op :type :info, :error :timeout)
          (j/execute! @conn ["insert into `linear` (id, v) values (?, ?) on duplicate key update v = concat(v, ?)"
                             k (str v) (str "," v)])
          (assoc op :type :ok))
        ; A read that failed did nothing: :fail, and this client goes on, with
        ; its connection if that still stands.
        :else
        (try
          (let [[r said] (timeout 40000 (throw+ {:type :timeout}) (read-list @conn k))
                r (if (:old-reads test) (old-value test counter seen k r) r)]
            (cond-> (assoc op :type :ok, :value [[:r k r]]) said (assoc :served said)))
          (catch InterruptedException e (throw e))
          (catch Throwable t
            (let [d (describe t)]
              (when-not (#{1205 1213} (first d))
                (try (.close ^java.sql.Connection @conn) (catch Throwable _))
                (try (reset! conn (timeout 5000 (throw+ {:type :timeout}) (connect test node)))
                     (catch InterruptedException e (throw e))
                     (catch Throwable _)))
              (assoc op :type :fail, :error d)))))))
  (teardown! [_ _])
  (close! [_ _] (c/close! @conn)))

(defn workload [opts]
  (let [t     (append/test {:key-count 3, :min-txn-length 1, :max-txn-length 1
                            :max-writes-per-key 200
                            :consistency-models [:strict-serializable]})
        ; The keys in use now, for the slow readers: those last written.
        keys  (atom [0])
        mix   (gen/map (fn [op] (let [[[f k]] (:value op)]
                                  (when (= :append f) (swap! keys #(vec (take-last 3 (distinct (conj (vec (remove #{k} %)) k))))))
                                  op))
                       (:generator t))
        slow  (fn [] {:f :txn, :value [[:r (rand-nth @keys) nil]]})]
    {:client  (LinearClient. nil nil (atom 0) (atom {}))
     :checker (reify checker/Checker
                (check [_ test history opts]
                  (checker/check (:checker t) test history opts)))
     :whole-generator (gen/reserve slow-readers (gen/stagger 0.3 slow)
                                   (gen/stagger (/ (:rate opts)) mix))}))
