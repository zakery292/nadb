#!/bin/bash
# Runs the test runner inside jn-ctl, limited together with the nodes it starts:
#   bin/run.sh test -w append -i serializable --nemesis kill --time-limit 60
# Limits: JN_CPU (default 250%), JN_MEM (default 4G). `bin/run.sh build` first.
set -eu
. "$(dirname "$0")/env.sh"
cd "$JN"
if [ "${1:-}" = build ]; then nice -n 10 bin/lein classpath > .cp; echo built; exit; fi
free=$(df --output=avail -BG "$JN" | tail -1 | tr -dc 0-9)
[ "$free" -ge 4 ] || { echo "only $free GB free: delete old runs in store/"; exit 3; }
case " $* " in *" test "*) case " $* " in *" --concurrency "*) ;; *) set -- "$@" --concurrency 12 ;; esac ;; esac
exec sudo -n systemd-run --quiet --scope --collect --slice=jepsen-nadb.slice \
  -p CPUQuota=${JN_CPU:-250%} -p MemoryMax=${JN_MEM:-4G} -p MemorySwapMax=0 \
  ip netns exec jn-ctl setpriv --reuid="$(id -u)" --regid="$(id -g)" --init-groups \
  env HOME="$HOME" PATH="$JN/bin/shim:$PATH" nice -n 10 \
  "$JAVA_HOME/bin/java" -Xmx${JN_HEAP:-1800m} -XX:+UseSerialGC -Djava.awt.headless=true \
  -cp "$(cat .cp)" clojure.main -m jepsen.nadb.cli "$@"
