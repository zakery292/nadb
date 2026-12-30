(ns jepsen.nadb.manifest
  "What was run against what: manifest.edn in every run's folder. Written when
  the run starts and again, with the end, when it has been checked."
  (:require [clojure.java.io :as io]
            [clojure.java.shell :refer [sh]]
            [clojure.pprint :refer [pprint]]
            [clojure.string :as str]
            [jepsen [os :as os] [store :as store]]
            [jepsen.nadb.db :as db])
  (:import (java.time Instant)))

(defn out [& cmd] (let [r (apply sh cmd)] (when (zero? (:exit r)) (str/trim (:out r)))))
(defn sha256 [file] (some-> (out "sha256sum" file) (str/split #"\s") first))

(defn builds
  "sha256, commit, how it was built, one line per binary: bin/releases.tsv
  (bin/release.sh checked them against GitHub), then bin/built.tsv (bin/commit.sh)
  and bin/builds.tsv (our word)."
  []
  (into {} (for [[file by] [["bin/builds.tsv" :our-own-word] ["bin/built.tsv" :our-own-word] ["bin/releases.tsv" :checked-against-github]]
                 :let [f (io/file db/home file)] :when (.exists f)
                 l (str/split-lines (slurp f)) :when (re-find #"^[0-9a-f]{64}\t" l)
                 :let [[sha commit how] (str/split l #"\t")]]
             [sha {:commit commit, :built how, :provenance by}])))

(defn subject [test]
  (if (= :mysql (:db-kind test))
    (let [b (str db/home "/mysql8")]
      {:mysql (out "env" (str "LD_LIBRARY_PATH=" b "/lib/aio") (str b "/bin/mysqld") "--no-defaults" "--version")
       :sha256 (sha256 (str b "/bin/mysqld"))})
    (let [sha (sha256 db/binary)]
      {:nadb (merge {:sha256 sha, :version (out db/binary "--version"), :commit :UNKNOWN} (get (builds) sha))})))

(defn manifest [test]
  {:run        (:name test)
   :subject    (subject test)
   :harness    {:commit (out "git" "-C" db/home "rev-parse" "HEAD")
                ; Results and lists written meanwhile do not count.
                :changed (vec (remove str/blank? (str/split-lines (or (out "git" "-C" db/home "status" "--short" "--" "src" "vendor" "project.clj" "bin" "tests") ""))))
                :jepsen "0.3.11", :jepsen-io-mysql "d198489"}
   :arguments  (:arguments test)
   :options    (into (sorted-map)
                     (select-keys test [:shape :durability :workload :isolation :expected-consistency-model
                                        :faults :nemesis-interval :kill-targets :pause-targets :partitions
                                        :rate :concurrency :time-limit :key-count :max-txn-length
                                        :max-writes-per-key :drop-acked :old-reads :wrong-level :nodes]))
   :cluster-key (if (= :mysql (:db-kind test)) :none (if (:no-key test) :no :yes))
   :seed       :none ; Jepsen draws from the system's randomness; the history is the record.
   :java       (System/getProperty "java.version")
   :start      (str (:start-instant test))})

(defn write! [test m]
  (let [f (store/path! test "manifest.edn")]
    (spit f (with-out-str (pprint m)))))

(def started (atom nil))

(defn os
  "Not an operating system: the first moment at which the run has its folder."
  []
  (reify os/OS
    (setup! [_ test node]
      (when (= node (first (:nodes test)))
        (write! test (reset! started (manifest (assoc test :start-instant (Instant/now)))))))
    (teardown! [_ _ _])))

(defn ended! [test more]
  (write! test (merge @started {:end (str (Instant/now))} more)))
