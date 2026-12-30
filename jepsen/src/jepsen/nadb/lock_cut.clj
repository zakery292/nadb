(ns jepsen.nadb.lock-cut
  "bin/lock-cut.sh: how long a row stays locked for the others when the node
  through which the locking transaction came is cut off, killed or paused."
  (:require [clojure.string]
            [clojure.java.shell :refer [sh]]
            [jepsen.mysql.client :as c]
            [jepsen.nadb.db :as db]
            [jepsen.nadb.remote :as remote]
            [next.jdbc :as j]))

(defn rule [node op from]
  (sh "sudo" "-n" "ip" "netns" "exec" (remote/netns node) "iptables" op "INPUT" "-s" from "-j" "DROP" "-w"))
(defn node! [what node]
  (sh "sudo" "-n" "ip" "netns" "exec" (remote/netns node) "sudo" "-n" "-u" remote/user db/script what (db/dir node)))

(defn -main [how a b secs]
  (let [secs (parse-long secs)
        t0   (System/currentTimeMillis)
        now  #(- (System/currentTimeMillis) t0)
        say  (fn [& xs] (print (str (now) " ms: " (clojure.string/join " " xs) "\n")) (flush))
        open #(c/open {} % {:db nil})
        try! (fn [conn sql] (try (j/execute! conn [sql]) "done" (catch Throwable t (.getMessage t))))
        [x y f z g h] [(open a) (open a) (open b) (open a) (open b) (open a)]
        busy (System/getenv "BUSY")]
    (doseq [q ["create database d" "create table d.t (id int primary key, n int)" "insert into d.t values (1,0),(2,0),(3,0)"]]
      (j/execute! x [q]))
    ; First one-way only, until the Peacekeeper has given the node up once.
    (when (= how "worse")
      (sh "sudo" "-n" "ip" "netns" "exec" (remote/netns a) "iptables" "-I" "INPUT" "-p" "tcp" "-s" b "--dport" "7100" "-j" "DROP" "-w")
      (Thread/sleep 8000)
      ; Their old links are gone: a statement each to find out, one to see.
      (doseq [c [f g], _ [1 2]] (say "a write on a new link:" (try! c "update d.t set n = 0 where id = 2")))
      (say a "has not heard" b "for 8 s; its clients go on"))
    (try! g "select get_lock('l', 0)")
    (.setAutoCommit f false)
    (say "a transaction through" b "locks row 1:" (try! f "update d.t set n = n + 1 where id = 1"))
    ; BUSY=wait: its next statement waits at the Peacekeeper for a row that
    ; another one holds; BUSY=loop: it sends statement after statement.
    (def under-way
      (case busy
        "wait" (do (.setAutoCommit h false) (say "another holds row 3:" (try! h "update d.t set n = 5 where id = 3"))
                   (future (let [r (try! f "update d.t set n = n + 1 where id = 3")] (say "its statement under way:" r))))
        "loop" (future (loop [n 0] (let [r (try! f "update d.t set n = n + 1 where id = 1")]
                                     (if (= r "done") (recur (inc n)) (say "its statement under way, after" n "done:" r)))))
        nil))
    ; IDLE=ms: that long nothing goes over the link before it dies. 0: the last
    ; answer may not be acknowledged yet, and TCP keepalive then does nothing.
    (Thread/sleep (long (parse-long (or (System/getenv "IDLE") "0"))))
    (case how
      ("cut" "worse") (do (rule a "-A" b) (rule b "-A" a))
      "kill"  (node! "kill" b)
      "pause" (node! "pause" b)
      "none"  nil)
    (say how "done")
    (let [ask (fn [conn id] (future (let [s (now) r (try! conn (str "update d.t set n = n + 10 where id = " id))]
                                      (say "row" id "through the Peacekeeper: waited" (- (now) s) "ms:" r))))
          r2 (ask y 2) r1 (ask x 1)
          r3 (future (let [s (now) r (try (first (vals (j/execute-one! z ["select get_lock('l', 45)"]))) (catch Throwable t (.getMessage t)))]
                       (say "the named lock of that node's client: got" r "after" (- (now) s) "ms")))]
      (Thread/sleep (long (* 1000 secs)))
      (case how
        ("cut" "worse") (do (rule a "-D" b) (rule b "-D" a))
        "pause" (node! "resume" b)
        nil)
      (say "healed")
      (when-not (realized? r1) (say "row 1 is still waited for"))
      (deref r1 (max 1 (- 55000 (now))) nil) (deref r3 1000 nil)
      (when under-way (when (= ::no (deref under-way 20000 ::no)) (say "its statement is still under way")))
      (say "the transaction itself, COMMIT:" (try (.commit f) "done" (catch Throwable t (.getMessage t))))
      (say "rows:" (try (j/execute! (open a) ["select * from d.t"]) (catch Throwable t (.getMessage t))))
      (shutdown-agents)
      (System/exit 0))))
