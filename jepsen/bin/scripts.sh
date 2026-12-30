#!/bin/bash
# The cases without Jepsen, one after the other; output and the nodes' logs of
# each in store/scripts/.
cd "$(dirname "$0")/.."; mkdir -p store/scripts
one() { # NAME VAR=... -- command
  local n=$1 o; shift
  while pgrep -x cargo >/dev/null; do sleep 5; done
  o=store/scripts/$n; mkdir -p "$o"
  { echo "# $*"; echo "# nadb sha256 $(sha256sum bin/nadb | cut -c1-64), harness $(git rev-parse HEAD), $(date -u +%FT%TZ), load $(cut -d" " -f1-3 /proc/loadavg)"; } > "$o/output.txt"
  env "$@" >> "$o/output.txt" 2>&1; echo "# exit $? $(date -u +%FT%TZ)" >> "$o/output.txt"
  pgrep -x cargo >/dev/null && echo "# DISTURBED" >> "$o/output.txt"
  for i in 11 12 13; do cp nodes/10.77.7.$i/node.log "$o/node-$((i-11)).log"; done
}
lc() { local n=$1; shift; one "lock-$n" "$@"; }
lc cut-idle       IDLE=3000 HOW=cut   bin/lock-cut.sh L F 40
lc cut-at-once    IDLE=0    HOW=cut   bin/lock-cut.sh L F 40
lc cut-waiting    IDLE=500  HOW=cut   BUSY=wait bin/lock-cut.sh L F 40
lc pause          IDLE=3000 HOW=pause bin/lock-cut.sh L F 40
lc kill           IDLE=3000 HOW=kill  bin/lock-cut.sh L F 15
lc worse-1        IDLE=500  HOW=worse bin/lock-cut.sh L F 40
lc worse-2        IDLE=500  HOW=worse bin/lock-cut.sh L F 40
lc worse-waiting  IDLE=500  HOW=worse BUSY=wait bin/lock-cut.sh L F 40
lc worse-loop     IDLE=500  HOW=worse BUSY=loop bin/lock-cut.sh L F 40
one one-way-peacekeeper-deaf X= bin/one-way.sh L F 25
one one-way-other-deaf       X= bin/one-way.sh F L 25
one isolated-atomic        HOW=atomic  CUT=0 bin/after-cut.sh 5
one isolated-witness-first HOW=witness CUT=0 bin/after-cut.sh 5
one isolated-data-first    HOW=data    CUT=0 bin/after-cut.sh 5
