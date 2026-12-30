(ns jepsen.nadb.one-way
  "bin/one-way.sh: only one direction of the links by which nodes talk to each
  other is cut; the links of clients (another port) go on. Clients of both data
  nodes work all the while: single inserts, and transactions that lock a counter,
  think, and write it back as read + 1. Were a lock given away and the old
  transaction confirmed all the same, the counter would lack a confirmed step."
  (:require [clojure.java.shell :refer [sh]]
            [clojure.string :as str]
            [jepsen.mysql.client :as c]
            [jepsen.nadb.client :as nc]
            [jepsen.nadb.remote :as remote]
            [next.jdbc :as j]))

(defn rule
  "node gets nothing any more of what `from` sends to its port for nodes."
  [node op from]
  (sh "sudo" "-n" "ip" "netns" "exec" (remote/netns node) "iptables" op "INPUT" "-p" "tcp"
      "-s" from "--dport" "7100" "-j" "DROP" "-w"))

(defn -main [deaf mute secs]
  (let [secs (parse-long secs)
        t0   (System/currentTimeMillis)
        now  #(- (System/currentTimeMillis) t0)
        say  (fn [& xs] (print (str (now) " ms: " (str/join " " xs) "\n")) (flush))
        nodes ["10.77.7.11" "10.77.7.12"]
        open #(c/open {} % {:db nil})
        log  (atom [])           ; [ms node what outcome error id began]
        ids  (atom 0)
        stop (atom false)
        x    (open (first nodes))
        client
        (fn [node what counter]
          (future
            (loop [conn nil]
              (when-not @stop
                (let [began (now) id (swap! ids inc)
                      conn  (or conn (try (open node) (catch Throwable t (swap! log conj [(now) node what :no-client (nc/describe t) nil began]) (Thread/sleep 300) nil)))
                      r (when conn
                          (try
                            (case what
                              :insert (do (Thread/sleep 20) (j/execute! conn ["insert into d.s values (?)" id]))
                              :txn (j/with-transaction [t conn]
                                     (let [n (:t/n (j/execute-one! t ["select n from d.t where id = ? for update" counter]))]
                                       (j/execute! t ["insert into d.s values (?)" id])
                                       ; now and then longer than a silent node is waited for
                                       (Thread/sleep (long (rand-nth [5 50 300 1000 7000])))
                                       (j/execute! t ["update d.t set n = ? where id = ?" (inc n) counter]))))
                            [:ok nil]
                            (catch Throwable t (let [o (nc/outcome (nc/describe t))]
                                                 [(if (= :fail (:type o)) :fail :unknown) (:error o)]))))]
                  (when r (swap! log conj [(now) node what (first r) (second r) id began counter]))
                  (if (or (nil? r) (= :unknown (first r)))
                    (do (when conn (try (.close ^java.sql.Connection conn) (catch Throwable _))) (recur nil))
                    (recur conn)))))))]
    (doseq [q ["create database d" "create table d.t (id int primary key, n int)" "create table d.s (id int primary key)"
               "insert into d.t values (0,0),(1,0),(2,0),(3,0),(4,0),(5,0)"]]
      (j/execute! x [q]))
    ; Counters 0-1 only through one node, 2-3 through the other, 4-5 both.
    (let [cs (doall (concat (for [n nodes, _ (range 2)] (client n :insert nil))
                            (for [[i n] (map-indexed vector nodes), c [(* 2 i) (inc (* 2 i)) 4 5]] (client n :txn c))))]
      (Thread/sleep 5000)
      (when (not= "none" deaf) (rule deaf "-A" mute))
      (say deaf "no longer hears" mute)
      (let [cut (now)]
        (Thread/sleep (long (* 1000 secs)))
        (when (not= "none" deaf) (rule deaf "-D" mute))
        (say "healed")
        (let [healed (now)]
          (Thread/sleep 10000)
          (reset! stop true)
          (doseq [c cs] (deref c 30000 nil))
          (let [l @log
                there (set (map :s/id (j/execute! (open (first nodes)) ["select id from d.s"])))
                ns*   (into {} (map (juxt :t/id :t/n)) (j/execute! (open (first nodes)) ["select id, n from d.t"]))
                of    (fn [o] (keep #(when (= o (nth % 3)) (nth % 5)) l))]
            (doseq [n nodes, w [:insert :txn]]
              (let [m  (filter #(and (= n (nth % 1)) (= w (nth % 2))) l)
                    ph (fn [a b] (frequencies (map #(nth % 3) (filter #(<= a (first %) b) m))))
                    ok (sort (map first (filter #(= :ok (nth % 3)) m)))
                    gaps (map - (rest ok) ok)]
                (say n (name w) "before" (ph 0 cut) "cut" (ph cut healed) "after" (ph healed 1e12)
                     "longest without a confirmed one" (if (seq gaps) (apply max gaps) "-") "ms; first after healing"
                     (if-let [f (first (filter #(> % healed) ok))] (- f healed) "-") "ms")))
            (doseq [[k v] (sort-by (comp - val) (frequencies (map (fn [e] [(nth e 1) (nth e 2) (nth e 3) (nth e 4)]) (remove #(= :ok (nth % 3)) l))))]
              (say " " v "x" k))
            (say "times of unknown outcomes:" (sort (map first (filter #(= :unknown (nth % 3)) l))))
            (say "confirmed but not there:" (count (remove there (of :ok))) " refused but there:" (count (filter there (of :fail))))
            (doseq [k (range 6)]
              (let [m (filter #(= k (nth % 7 nil)) l) ok (count (filter #(= :ok (nth % 3)) m)) un (count (filter #(= :unknown (nth % 3)) m))]
                (say "counter" k "is" (ns* k) "- confirmed" ok "unknown" un (if (<= ok (ns* k) (+ ok un)) "right" "WRONG"))))))))
    (System/exit 0)))
