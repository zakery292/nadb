#!/bin/bash
# The MySQL servers nadb is measured against, as compat/mysql-versions.json pins them: throwaway, in memory, root
# without a password, 127.0.0.1 only.
#   scripts/mysql-refs.sh start [FIRST_PORT [target]] | stop [FIRST_PORT]     (target: that one alone)
# FIRST_PORT: 3306, 3307 and 3308 if left out. A server that is not exactly the pinned version ends it with 2.
set -euo pipefail
cd "$(dirname "$0")/.."
list() { node -e 'for (const v of require("./compat/mysql-versions.json")) if (!process.argv[2] || v.role === process.argv[2]) console.log(v.version, v.port - 3306 + Number(process.argv[1]), v.image)' "$1" $only; }
first=${2:-3306} only=${3:-}
case ${1:-} in
  start)
    list "$first" | while read -r version port image; do
      docker run -d --name "nadb-ref-$port" --network host --tmpfs /var/lib/mysql:size=3g -e MYSQL_ALLOW_EMPTY_PASSWORD=1 -e MYSQL_ROOT_HOST=% \
        "$image" --port "$port" --bind-address 127.0.0.1 --mysqlx=OFF --skip-log-bin --innodb-flush-log-at-trx-commit=0 --default-time-zone=+00:00 > /dev/null < /dev/null
    done
    list "$first" | while read -r version port image; do
      is=
      for _ in $(seq 120); do is=$(mysql -h127.0.0.1 -P"$port" -uroot -Ne 'SELECT VERSION()' 2> /dev/null < /dev/null) && break; sleep 1; done
      [ "$is" = "$version" ] || { echo "port $port: MySQL $version expected, found '$is'" >&2; exit 2; }
      echo "MySQL $version on 127.0.0.1:$port"
    done ;;
  stop) list "$first" | while read -r _ port _; do docker rm -fv "nadb-ref-$port" > /dev/null 2>&1 < /dev/null || true; done ;;
  *) sed -n '2,7p' "$0" | cut -c3-; exit 2 ;;
esac
