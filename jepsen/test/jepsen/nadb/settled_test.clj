(ns jepsen.nadb.settled-test
  (:require [clojure.test :refer [deftest is]]
            [elle.list-append :as la]
            [jepsen.history :as h]
            [jepsen.nadb.settled :refer [settle]]))

(defn cut [kind & more]
  (merge {:valid? :unknown, :anomaly-types '(:cycle-search-timeout), :not #{:cursor-stability :read-atomic}, :also-not #{:serializable}
          :anomalies {:cycle-search-timeout [{:type :cycle-search-timeout, :anomaly-spec-type kind, :scc-size 249}]}}
         (apply hash-map more)))

(deftest only-what-is-known
  (is (true? (:valid? (settle :read-committed (cut :G-single-item)))))
  (is (= :unknown (:elle-said (settle :read-committed (cut :G-single-item)))))
  (doseq [[level r] [[:read-committed (cut :G1c)]
                     [:read-committed (cut :G0)]
                     [:read-committed (cut :G-single-item :not #{:read-committed})]
                     [:read-committed (cut :G-single-item :also-not #{:read-committed})]
                     [:read-committed (cut :G-single-item :anomaly-types '(:cycle-search-timeout :empty-transaction-graph))]
                     [:read-committed {:valid? :unknown, :anomaly-types '(:empty-transaction-graph)}]
                     [:read-committed (cut :G-single-item :valid? false)]
                     [:serializable (cut :G-single-item)]
                     [:repeatable-read (cut :G2-item)]
                     [nil (cut :G-single-item)]]]
    (is (= r (settle level r)))))

(deftest a-forbidden-cycle-is-false-however-short-the-search
  ;; Each reads what the other appended. 0 ms: no search at all.
  (let [op (fn [i type p v] {:index i, :time i, :type type, :process p, :f :txn, :value v})
        r  (la/check {:consistency-models [:read-committed], :cycle-search-timeout 0}
                     (h/history [(op 0 :invoke 0 [[:append 1 1] [:r 2 nil]]) (op 1 :invoke 1 [[:append 2 1] [:r 1 nil]])
                                 (op 2 :ok 0 [[:append 1 1] [:r 2 [1]]]) (op 3 :ok 1 [[:append 2 1] [:r 1 [1]]])]))]
    (is (false? (:valid? (settle :read-committed r))))))
