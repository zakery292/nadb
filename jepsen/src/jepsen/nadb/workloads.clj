(ns jepsen.nadb.workloads
  "Workloads jepsen-io/mysql has not: a set (is any confirmed insert gone?),
  a bank, and write/read registers for Elle."
  (:require [jepsen [checker :as checker]
                    [client :as client]
                    [core :as jepsen]
                    [generator :as gen]
                    [util :as util :refer [timeout]]]
            [jepsen.tests [bank :as bank]]
            [jepsen.tests.cycle.wr :as wr]
            [jepsen.mysql.client :as c]
            [jepsen.nadb.level :as level]
            [clj-commons.slingshot :refer [try+ throw+]]
            [next.jdbc :as j]
            [next.jdbc.result-set :as rs]))

(def lower {:builder-fn rs/as-unqualified-lower-maps})

(defmacro within
  "Runs body with known refusals as :fail; after 10 s the outcome is unknown."
  [op & body]
  `(c/with-errors ~op (timeout 10000 (throw+ {:type :timeout}) ~@body)))

(defmacro on-primary [test node & body]
  `(when (= (jepsen/primary ~test) ~node) (locking ~test ~@body)))

;; Set: one row per insert, autocommit.

(defrecord SetClient [node conn]
  client/Client
  (open! [this test node] (assoc this :node node :conn (c/open test node)))
  (setup! [_ test]
    (on-primary test node
      (j/execute! conn ["create table if not exists elements (id int not null primary key)"])))
  (invoke! [_ test op]
    (within op
      (case (:f op)
        :add  (do (j/execute! conn ["insert into elements (id) values (?)" (:value op)])
                  (assoc op :type :ok))
        :read (let [rows (j/execute! conn [(level/asked "id" "from elements order by id")] lower)
                    said (level/of-rows rows)]
                (cond-> (assoc op :type :ok, :value (mapv :id rows)) said (assoc :served said))))))
  (teardown! [_ _])
  (close! [_ _] (c/close! conn)))

(defn set-workload [opts]
  (let [reads (repeat {:f :read})]
    {:client          (SetClient. nil nil)
     :generator       (gen/mix [(gen/delay 0 (map (fn [i] {:f :add, :value i}) (range)))])
     :side-generator  (gen/stagger 3 reads)
     :final-generator (gen/each-thread (gen/until-ok {:f :read}))
     :checker         (checker/set-full)}))

;; Bank: money moves between rows; every read shows the same sum.

;; `bank` reads the balance and then takes the money: at repeatable-read (and
;; below) two transfers may both find enough, in MySQL as in nadb, and the
;; balance goes below zero. bank-lock and bank-cond withdraw as an application
;; has to there; for them a balance below zero is an error at every level.

(defn safe-transfer!
  "bank-lock: SELECT ... FOR UPDATE first. bank-cond: UPDATE ... WHERE balance
  >= ?, and the affected rows say whether the money was there."
  [t test {{:keys [from to amount]} :value :as op}]
  (let [n     #(:next.jdbc/update-count (first (j/execute! t %)))
        there (case (:workload test)
                :bank-lock (let [b (:balance (first (j/execute! t ["select balance from accounts where id = ? for update" from] lower)))]
                             (when (>= b amount)
                               (assert (= 1 (n ["update accounts set balance = balance - ? where id = ?" amount from])))
                               true))
                :bank-cond (= 1 (n ["update accounts set balance = balance - ? where id = ? and balance >= ?" amount from amount])))]
    (if there
      (do (assert (= 1 (n ["update accounts set balance = balance + ? where id = ?" amount to])))
          (assoc op :type :ok))
      (do (.rollback ^java.sql.Connection t) (assoc op :type :fail, :error :too-poor)))))

(defrecord BankClient [node conn]
  client/Client
  (open! [this test node] (assoc this :node node :conn (c/open test node)))
  (setup! [_ test]
    (on-primary test node
      (j/execute! conn ["create table if not exists accounts (id int not null primary key, balance bigint not null)"])
      (doseq [a (:accounts test)]
        (j/execute! conn ["insert ignore into accounts (id, balance) values (?, ?)"
                          a (if (= a (first (:accounts test))) (:total-amount test) 0)]))))
  (invoke! [_ test {:keys [f value] :as op}]
    (within op
      (j/with-transaction [t conn {:isolation (:isolation test)}]
        (case f
          :read (assoc op :type :ok
                       :value (into {} (map (juxt :id :balance))
                                    (if (or (= :read-committed (:isolation test)) (< (rand) 0.5))
                                      (j/execute! t ["select id, balance from accounts"] lower)
                                      ; Row by row: one moment for the whole
                                      ; transaction, not for one statement.
                                      (mapcat #(j/execute! t ["select id, balance from accounts where id = ?" %] lower)
                                              (shuffle (:accounts test))))))
          :transfer
          (if (not= :bank (:workload test))
            (safe-transfer! t test op)
          (let [{:keys [from to amount]} value
                bal #(:balance (first (j/execute! t ["select balance from accounts where id = ?" %] lower)))
                b1 (bal from) b2 (bal to)]
            (if (< b1 amount)
              (do (.rollback ^java.sql.Connection t) (assoc op :type :fail, :error :too-poor))
              (do (if (= :serializable (:isolation test))
                    ; Written back as read: a lost update would show.
                    (do (j/execute! t ["update accounts set balance = ? where id = ?" (- b1 amount) from])
                        (j/execute! t ["update accounts set balance = ? where id = ?" (+ b2 amount) to]))
                    (do (j/execute! t ["update accounts set balance = balance - ? where id = ?" amount from])
                        (j/execute! t ["update accounts set balance = balance + ? where id = ?" amount to])))
                  (assoc op :type :ok)))))))))
  (teardown! [_ _])
  (close! [_ _] (c/close! conn)))

(defn below-zero
  "Counts the reads that saw a balance below zero, whatever the level; an error
  only where `error?` says so."
  [error?]
  (reify checker/Checker
    (check [_ _ history _]
      (let [reads (->> history (filter #(and (= :ok (:type %)) (= :read (:f %)))) (map (comp vals :value)))
            neg   (filter (partial some neg?) reads)]
        {:valid?     (or (not error?) (empty? neg))
         :reads      (count reads)
         :below-zero (count neg)
         :lowest     (when (seq reads) (reduce min (mapcat identity reads)))}))))

(defn bank-workload [opts]
  (let [error? (or (not= :bank (:workload opts)) (= :serializable (:isolation opts)))
        neg    {:negative-balances? (not error?)}]
    (merge (dissoc (bank/test neg) :checker :generator)
           {:client          (BankClient. nil nil)
            :generator       (bank/generator)
            :final-generator (gen/each-thread (gen/until-ok {:f :read}))
            :checker         (checker/compose {:sum     (bank/checker neg)
                                               :balance (below-zero error?)})})))

;; Registers: blind writes and reads, every value written once.

(defrecord WrClient [node conn]
  client/Client
  (open! [this test node] (assoc this :node node :conn (c/open test node)))
  (setup! [_ test]
    (on-primary test node
      (j/execute! conn ["create table if not exists registers (id int not null primary key, val int)"])))
  (invoke! [_ test op]
    (within op
      (j/with-transaction [t conn {:isolation (:isolation test)}]
        (assoc op :type :ok
               :value (mapv (fn [[f k v]]
                              [f k (case f
                                     :r (:val (first (j/execute! t ["select val from registers where id = ?" k] lower)))
                                     :w (do (j/execute! t ["insert into registers (id, val) values (?, ?) on duplicate key update val = ?" k v v])
                                            v))])
                            (:value op))))))
  (teardown! [_ _])
  (close! [_ _] (c/close! conn)))

(defn wr-workload [opts]
  (let [t (wr/test (assoc (select-keys opts [:key-count :max-txn-length :max-writes-per-key])
                          :min-txn-length 1
                          :wfr-keys? true
                          :consistency-models [(:expected-consistency-model opts)]))]
    {:client (WrClient. nil nil), :generator (:generator t), :checker (:checker t)}))
