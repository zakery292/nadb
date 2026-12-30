(ns jepsen.nadb.gaps-test
  (:require [clojure.test :refer [deftest is]]
            [jepsen.checker :as checker]
            [jepsen.nadb.gaps :as g]))

(def cluster {:shape :2d1w :nodes ["a" "b" "w"] :time-limit 10})

(defn deed [t f value & [extra]]
  (let [op {:type :info :process :nemesis :f f :time (* t 1000000000)}]
    [(update op :time dec) (merge op {:value value} extra)]))

(defn result [& actions]
  (checker/check (g/checker) cluster
                 (vec (concat (apply concat actions)
                              [{:time 6000000000 :type :ok :process 1 :f :read}
                               {:time 7000000000 :type :ok :process 1 :f :add}])) {}))

(def kill-b (deed 1 :kill {"b" {:did :killed :commit 20 :on-disk 20}}))
(def pause-a (deed 2 :pause {"a" {:did :paused :commit 12 :buffer 22}}))
(def resume-a (deed 3 :resume {"a" "resumed"}))
(def start-b (deed 5 :start {"b" :started}))

(deftest wait-for-the-current-copy
  (let [r (result kill-b pause-a resume-a start-b)]
    (is (= {:seconds 4.0 :times [{:at 3.0 :by :resume :out-of-action ["b"] :first-write 4.0}]}
           (:healthy-majority-to-write r)))
    (is (= {:node "b" :commit 20 :majority-at 3.0 :at 5.0 :by :start :first-write 2.0}
           (first (:times (:able-to-write r)))))))

(deftest insufficient-evidence
  (doseq [kill [(deed 1 :kill {"b" {:did :killed :commit 20 :on-disk 19}})
                (deed 1 :kill {"b" {:did :killed}} {:peacekeeper {:node "b" :applied 20}})]]
    (let [r (:able-to-write (result kill pause-a resume-a start-b))]
      (is (nil? (:seconds r)))
      (is (= :no-current-copy-observed (:reason (first (:times r))))))))

(deftest the-copy-itself-needs-both-directions
  (let [s {:nodes ["a" "b" "w"] :data #{"a" "b"} :high 20
           :prefix {"a" 12 "b" 20 "w" 20} :down #{} :frozen #{}
           :deaf {"b" #{"a"} "w" #{"b"}}}]
    (is (g/healthy? s))
    (is (nil? (g/current-data s)))
    (is (= "b" (g/current-data (assoc s :deaf {}))))
    (is (nil? (g/current-data (assoc s :deaf {} :frozen #{"b"}))))))

(deftest a-second-loss-restarts-the-clock
  (let [cut (deed 4 :start-partition [:isolated {"b" #{"a" "w"}}])
        heal (deed 5 :stop-partition :network-healed)
        r (result (deed 1 :pause {"a" {:did :paused :commit 1}})
                  (deed 2 :pause {"b" {:did :paused :commit 2}})
                  (deed 3 :resume {"a" "resumed" "b" "resumed"}) cut heal)]
    (is (= 2.0 (:seconds (:able-to-write r))))
    (is (= 4.0 (:seconds (:healthy-majority-to-write r))))))

(deftest interruption-and-witness
  (let [p (deed 4 :pause {"a" {:did :paused :commit 12}} {:statuses {"w" {:commit 21}}})
        r (:able-to-write (result kill-b pause-a resume-a p start-b))]
    (is (= [:no-write-in-window :no-current-copy-observed] (mapv :reason (:times r))))
    (is (= 1 (:unknown r)))
    (is (nil? (:seconds r)))))
