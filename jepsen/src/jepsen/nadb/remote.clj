(ns jepsen.nadb.remote
  "Runs commands on a 'node' that is a network namespace of this machine,
  instead of over SSH. A node is named by its address, 10.77.7.N, and lives in
  the namespace jn-N (bin/up.sh). Any other name is refused, so that no command
  (iptables among them) can ever run in the machine's own network."
  (:require [clojure.java.shell :refer [sh]]
            [clojure.string :as str]
            [clj-commons.slingshot :refer [throw+]]
            [jepsen.control.core :as core]))

(defn netns [host]
  (if-let [[_ n] (re-matches #"10\.77\.7\.(1[1-9])" (str host))]
    (str "jn-" n)
    (throw+ {:type ::not-a-node, :host host})))

(def user (System/getProperty "user.name"))

(defn run [host cmd in]
  (let [r (sh "sudo" "-n" "ip" "netns" "exec" (netns host)
              "sudo" "-n" "-u" user "bash" "-c" cmd
              :in (or in ""))]
    (assoc r :host host)))

(defn ok! [r] (if (zero? (:exit r)) r (throw+ (assoc r :type ::copy-failed))))

(defrecord Netns [host]
  core/Remote
  (connect [this conn-spec] (netns (:host conn-spec)) (assoc this :host (:host conn-spec)))
  (disconnect! [this] this)
  (execute! [_ _ctx action]
    (merge action (run host (:cmd action) (:in action))))
  ; One file system for all: a copy is a copy.
  (upload! [_ _ from to _]
    (doseq [f (flatten [from])] (ok! (sh "cp" "-r" (str f) (str to)))))
  (download! [_ _ from to _]
    (doseq [f (flatten [from])] (ok! (sh "cp" "-r" (str f) (str to))))))

(def remote (Netns. nil))
