#!/bin/bash
# Runs several tests one after the other; each line of the file is the
# arguments of one. Results: store/summary.tsv, logs: store/matrix-*.log
#   bin/matrix.sh tests/healthy.txt
# While somebody runs a test suite (cargo) on this machine it waits; a run that
# one started beside is marked in the log and in store/disturbed.txt.
set -u
cd "$(dirname "$0")/.."; mkdir -p store
log=store/matrix-$(basename "$1" .txt).log; : > "$log"
while read -r line; do
  case $line in ''|'#'*) continue ;; esac
  while pgrep -x cargo >/dev/null; do sleep 5; done
  echo "### $line" >> "$log"
  echo "### $(date -u +%T) load of the host $(cut -d' ' -f1-3 /proc/loadavg)" >> "$log"
  rm -f store/.beside
  ( while :; do pgrep -x cargo >/dev/null && touch store/.beside; sleep 2; done ) & w=$!
  bin/run.sh test $line < /dev/null >> "$log" 2>&1; code=$?
  kill $w; wait $w 2>/dev/null
  echo "### exit $code" >> "$log"
  bin/pack.sh
  [ -e store/.beside ] && { echo "### DISTURBED" >> "$log"; echo "$(date -u +%T) $line" >> store/disturbed.txt; touch "$(readlink -f store/latest)/DISTURBED"; }
done < "$1"
echo "done $1" >> "$log"
[ "$(stat -c %s "$log")" -lt 5000000 ] || nice -n 15 xz -T1 -3 -f "$log"
