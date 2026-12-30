(defproject jepsen.nadb "0.1.0-SNAPSHOT"
  :description "Jepsen tests for nadb, on top of jepsen-io/mysql"
  :license {:name "EPL-2.0 OR GPL-2.0-or-later WITH Classpath-exception-2.0"}
  ; vendor/mysql is https://github.com/jepsen-io/mysql at d198489, unchanged.
  :source-paths ["src" "vendor/mysql/src"]
  :resource-paths ["vendor/mysql/resources"]
  :dependencies [[org.clojure/clojure "1.12.4"]
                 [cheshire "5.3.1"
                  :exclusions [com.fasterxml.jackson.core/jackson-core
                               com.fasterxml.jackson.core/jackson-annotations
                               com.fasterxml.jackson.core/jackson-databind]]
                 [jepsen "0.3.11"
                  :exclusions [com.fasterxml.jackson.core/jackson-databind
                               com.fasterxml.jackson.core/jackson-annotations
                               com.fasterxml.jackson.core/jackson-core]]
                 [io.jepsen/antithesis "0.1.0"]
                 [http-kit "2.8.1"]
                 [com.github.seancorfield/next.jdbc "1.3.1070"]
                 [com.mysql/mysql-connector-j "9.5.0"]
                 [org.mariadb.jdbc/mariadb-java-client "3.5.6"]]
  :main jepsen.nadb.cli)
