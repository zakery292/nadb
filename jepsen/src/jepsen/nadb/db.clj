(ns jepsen.nadb.db
  "Starts, kills and pauses nadb nodes, and a single MySQL to compare with."
  (:require [clojure.java.shell :refer [sh]]
            [clojure.string :as str]
            [clojure.tools.logging :refer [info warn]]
            [jepsen [control :as c]
                    [core :as jepsen]
                    [db :as db]
                    [util :as util]]
            [jepsen.mysql.client :as mc]
            [next.jdbc :as j]))

(def home (System/getProperty "user.dir"))
(def script (str home "/bin/node.sh"))
(def binary (str home "/bin/nadb"))
(defn dir [node] (str home "/nodes/" node))

(defn data-nodes
  "The nodes that hold data and answer MySQL connections."
  [test]
  (if (= :2d1w (:shape test)) (vec (take 2 (:nodes test))) (vec (:nodes test))))

(defn cluster
  "What NADB_CLUSTER says: id=D|W@address:peer port:client port."
  [test]
  (let [data (set (data-nodes test))]
    (->> (:nodes test)
         (map-indexed (fn [i n] (str i "=" (if (data n) "D" "W") "@" n ":7100:7200")))
         (str/join ","))))

(def key-file (str home "/cluster.key"))
(defn access
  "Environment that gives nodes and commands the throwaway cluster key;
  nothing with --no-key."
  [test]
  (if (:no-key test) {} {"NADB_KEY_FILE" key-file}))

(defn status-of [test cluster secs]
  (:out (sh "timeout" (str secs) binary "status" :env (merge {"NADB_CLUSTER" cluster "HOME" home} (access test)))))

(defn status [test] (status-of test (cluster test) 5))

(defn node-status
  "What one node says of itself, nil if it does not within a second. Each is
  asked alone: `nadb status` for all takes 12 s when one is frozen."
  [test node]
  (let [i (.indexOf ^java.util.List (vec (:nodes test)) node)
        ; (Named as a data node, whatever it is: a cluster needs one.)
        l (->> (status-of test (str i "=D@" node ":7100:7200") 1) str/split-lines
               (keep #(re-find #"^\s*(\d+)\s+(data|witness)\s+(\S+)\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)" %)) first)]
    (when l
      (let [[_ _ kind role & ns] l]
        (merge {:kind (keyword kind), :role (keyword role)}
               (zipmap [:term :buffer :on-disk :commit :applied] (map parse-long ns)))))))

(defn statuses "node -> node-status, asked at the same time" [test]
  (into {} (map (fn [[n f]] [n @f])) (mapv (fn [n] [n (future (node-status test n))]) (:nodes test))))

(defn leading
  "The node that leads: it says so, and no node knows of a later term."
  [sts]
  (let [top (reduce max 0 (keep :term (vals sts)))]
    (some (fn [[n s]] (when (and (= :peacekeeper (:role s)) (= top (:term s))) (assoc s :node n))) sts)))

(defn peacekeeper [test] (leading (statuses test)))

(defn await-conn
  "A connection to node, tried for `secs`; every failure's text is logged once."
  [test node secs]
  (let [end (+ (System/currentTimeMillis) (* 1000 secs))]
    (loop [said nil]
      (let [r (try (mc/open test node {:db nil}) (catch Throwable t t))]
        (cond (instance? java.sql.Connection r) r
              (< end (System/currentTimeMillis)) (throw r)
              :else (let [m (.getMessage ^Throwable r)]
                      (when (not= m said) (info node "not yet:" m))
                      (Thread/sleep 500)
                      (recur m)))))))

(defn create-database! [test node]
  (with-open [conn (await-conn test node 60)]
    (j/execute-one! conn [(str "create database if not exists " mc/db)])))

;; Versions that ask for it start a new cluster only if told so; to older ones it
;; is an unknown option. Whether this one knows it stands in the program itself.
(def new-cluster?
  (delay (zero? (:exit (sh "grep" "-aqF" "--" "--new-cluster" binary)))))

(defn fallen
  "What bin/node.sh wrote down of processes that ended without being killed."
  [test]
  (into {} (for [n (:nodes test), d ["/nodes/" "/nodes-kept/"]
                 :let [f (java.io.File. (str home d n "/fell.txt"))] :when (.exists f)]
             [n (slurp f)])))

(defn did [s] (keyword (str/replace (str/trim s) #"\s+" "-")))

(defn serve!
  "Starts a node. `more`: options of this start only."
  [test node & more]
  (let [id   (.indexOf ^java.util.List (vec (:nodes test)) node)
        args (cond-> (into [] cat [["env" (str "NADB_CLUSTER=" (cluster test))]
                                   (map (fn [[k v]] (str k "=" v)) (access test))
                                   [binary "serve" "--id" (str id) "--dir" (str (dir node) "/data")
                                    "--cache-mb" "128"
                                    "--durability" (name (:durability test))]
                                   more])
               (:no-key test) (conj "--insecure-lan")
               (some #{node} (data-nodes test)) (into ["--mysql" "0.0.0.0:3306"]))]
    (did (c/exec script :start (dir node) args))))

(defn nadb [opts]
  (reify
    db/DB
    (setup! [this test node]
      ; (Only here: a node that comes back later never says that it is new.)
      (apply serve! test node (when @new-cluster? ["--new-cluster"]))
      (jepsen/synchronize test)
      (when (= node (jepsen/primary test))
        (when-not (:no-key test)
          (info "account:" (c/exec :echo mc/password c/| (str home "/bin/account.sh") (dir node))))
        (create-database! test node)
        (info "cluster is up\n" (status test)))
      (jepsen/synchronize test))
    (teardown! [this test node]
      (db/kill! this test node)
      ; The data stays until the run has been judged (jepsen.nadb.cli/summarized).
      (c/exec script :keep (dir node)))

    db/Kill
    (start! [_ test node] (serve! test node))
    ; What the node was is asked right before, and stands in the history.
    (kill! [_ test node]
      (let [s (node-status test node)]
        (merge {:did (did (c/exec script :kill (dir node)))} s)))

    db/Pause
    (pause! [_ test node]
      (let [s (node-status test node)]
        (merge {:did (did (c/exec script :pause (dir node)))} s)))
    (resume! [_ _ node] (c/exec script :resume (dir node)))

    db/Primary
    ; One only: in a partition two may think they lead, and killing both at
    ; once is another fault (both data nodes) than the one asked for. Nobody,
    ; and so no fault, if none is found within 3 s: never a guess.
    (primaries [_ test]
      (loop [tries 6]
        (if-let [p (peacekeeper test)]
          [(:node p)]
          (if (zero? tries) [] (do (Thread/sleep 500) (recur (dec tries)))))))
    (setup-primary! [_ _ _])

    db/LogFiles
    (log-files [_ _ node] {(str (dir node) "/node.log") "node.log"})))

(defn mysql [opts]
  (let [base (str home "/mysql8")
        opts* (fn [node] [(str "--basedir=" base) (str "--datadir=" (dir node) "/data")
                          (str "--socket=" (dir node) "/s") (str "--log-error=" (dir node) "/node.log")
                          "--mysqlx=OFF" "--skip-log-bin" "--innodb-redo-log-capacity=64M"
                          "--innodb-buffer-pool-size=256M"])
        cmd  (fn [node & more]
               ; --no-defaults has to come first.
               (concat ["env" (str "LD_LIBRARY_PATH=" base "/lib/aio") (str base "/bin/mysqld") "--no-defaults"]
                       (opts* node) more))]
    (reify
      db/DB
      (setup! [this test node]
        (c/exec :mkdir :-p (dir node))
        (c/exec :bash :-c (str "echo \"create user 'jepsen'@'%' identified by 'jepsenpw'; "
                               "grant all on *.* to 'jepsen'@'%';\" > " (dir node) "/init.sql"))
        (c/exec (cmd node "--initialize-insecure"))
        (c/exec script :start (dir node)
                (cmd node (str "--bind-address=" node) "--port=3306"
                     (str "--init-file=" (dir node) "/init.sql")))
        (create-database! test node))
      (teardown! [this test node]
        (c/exec script :kill (dir node))
        (c/exec script :wipe (dir node)))
      db/LogFiles
      (log-files [_ _ node] {(str (dir node) "/node.log") "node.log"}))))
