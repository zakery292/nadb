#!/bin/bash
# Power cuts and disk errors, for long (docs/00, T4).
#   scripts/power.sh FROM TO          these seeds of every power test
#   scripts/power.sh servers FROM TO  the same under real servers: three on
#                                     localhost from port $PORT (default 7400),
#                                     files in $NADB_DATA (default /dev/shm/nadb-power-servers)
# A failing seed: NADB_POWER_SEEDS=N..N+1 cargo test --release -p nadb power_cut_log -- --nocapture
cd "$(dirname "$0")/.." && source ~/.cargo/env 2>/dev/null
J="-j ${JOBS:-2}"
if [ "${1:-}" = servers ]; then
  cargo build --release $J -q -p nadb-power && cargo build --release $J -q -p nadb --features power --target-dir target/power || exit 1
  exec target/release/nadb-power target/power/release/nadb "${NADB_DATA:-/dev/shm/nadb-power-servers}" "${PORT:-7400}" "$2" "$3"
fi
export NADB_POWER_SEEDS="$1..$2"
bad=0
for t in "nadb-store power_cut" "nadb-store disk_errors" "nadb power_cut" "nadb disk_errors"; do
  cargo test --release $J -q -p $t -- --nocapture 2>&1 | grep -E ': seed [0-9]+:|^test result: F|^error'
  [ "${PIPESTATUS[0]}" = 0 ] || { echo "$t: failed"; bad=1; }
done
[ $bad = 0 ] && echo "seeds $1..$2: nothing found"
exit $bad
