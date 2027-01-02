(ns jepsen.nadb.settled
  "Elle's `:unknown` where the answer is known. For each group of transactions
  that depend on each other Elle first checks completely whether a cycle exists
  that a level forbids (elle.txn/cycle-exists-cases, no time limit; at READ
  COMMITTED that finds every G0 and G1c and makes the answer false). Then it
  searches for examples, also of kinds that the level allows, for one second,
  and says :unknown when the time is over. More time does not help: in a group
  of 249 a minute took over 4 GB."
  (:require [elle.consistency-model :as cm]))

(defn settle
  "READ COMMITTED only: true if nothing but the search for an example was cut
  off, for a kind this level allows, and it was not ruled out."
  [level r]
  (let [cut (get-in r [:anomalies :cycle-search-timeout])
        no  (cm/anomalies-prohibited-by [:read-committed])]
    (if (and (= :read-committed level)
             (= :unknown (:valid? r))
             (= [:cycle-search-timeout] (vec (:anomaly-types r)))
             (seq cut)
             (not-any? no (keep :anomaly-spec-type cut))
             (not-any? #{:read-committed :read-uncommitted} (concat (:not r) (:also-not r))))
      (assoc r :valid? true, :elle-said :unknown)
      r)))
