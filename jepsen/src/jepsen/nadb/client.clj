(ns jepsen.nadb.client
  "What the clients of jepsen-io/mysql need around them here."
  (:require [clojure.string :as str]
            [jepsen [client :as client]]
            [jepsen.nadb [db :as db]
                         [final :as final]
                         [level :as level]])
  (:import (java.sql SQLException)))

(defn root [^Throwable t] (if-let [c (.getCause t)] (recur c) t))

(defn describe
  "Error code and text of the SQLException inside a throwable, if there is one."
  [^Throwable t]
  (loop [x t]
    (cond (nil? x) [(.getSimpleName (class t)) (str (.getMessage t))]
          (instance? SQLException x)
          [(.getErrorCode ^SQLException x) (.getSQLState ^SQLException x)
           ; ids of connections and the like would make every text another one
           (-> (str (.getMessage ^Throwable x))
               (str/replace #"\(conn=\d+\) " "")
               (str/replace #"'[\d-]+'" "'N'"))]
          :else (recur (or (:handling (ex-data x)) (.getCause ^Throwable x))))))

(defn outcome
  "nadb's promise: after 1205 and 1213 surely nothing was done. (Should that
  be untrue, the checkers find a failed write that was read.) A 1205 whose
  text says otherwise breaks it: unknown, and marked. All else is unknown."
  [[code _ text :as d]]
  (cond (= 1213 code) {:type :fail, :error d}
        (not= 1205 code) {:type :info, :error d}
        (re-find #"(?i)may or may not|not known" (str text)) {:type :info, :error (into [:UNSURE-1205] d)}
        :else {:type :fail, :error d}))

(defn only-appends? [op]
  (and (sequential? (:value op)) (every? #(and (vector? %) (= :append (first %))) (:value op))))

(defn conn-of [inner]
  (let [c (:conn inner)] (if (instance? clojure.lang.IDeref c) @c c)))

(defrecord Around [inner node counter]
  client/Client
  ; The witness takes no MySQL connections: its share goes to the data nodes.
  (open! [this test node]
    (let [data (db/data-nodes test)
          node (if (some #{node} data) node (rand-nth data))]
      (assoc this :node node :inner (client/open! inner test node))))
  (setup! [_ test] (client/setup! inner test))
  (invoke! [_ test op]
    (let [n (:drop-acked test)]
      (cond
        (= :final (:f op)) (final/invoke! test op)
        (and n
               (or (= :add (:f op)) (only-appends? op))
               (zero? (mod (swap! counter inc) n)))
        ; --drop-acked N: this client lies. The checker has to find out.
        (assoc op :type :ok)
        :else
        (try
          (let [r (client/invoke! inner test op)]
            (if (= :ok (:type r))
              (assoc r :served (assoc (level/served (:served r) (conn-of inner)) :through node))
              r))
          ; Whatever jepsen-io/mysql does not know as a certain refusal
          ; may have been carried out: never :fail.
          (catch Throwable t
            (when (instance? InterruptedException t) (throw t))
            (merge op (outcome (describe t))))))))
  (teardown! [_ test] (client/teardown! inner test))
  (close! [_ test] (client/close! inner test)))

(defn around [inner] (Around. inner nil (atom 0)))
