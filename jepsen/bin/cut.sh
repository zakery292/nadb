#!/bin/bash
# Cuts one link of a healthy cluster and writes all the while, without Jepsen:
#   bin/cut.sh A B [seconds]     A, B: 0, 1 (data nodes), 2 (witness), or
#                                L, F (the Peacekeeper, the other data node)
# Prints when writes were confirmed and what the nodes say meanwhile.
# LOAD=1: `nadb bench` writes as well, 8 at a time (default: one put at a time).
set -u
. "$(dirname "$0")/cluster.sh"
cluster_up
who() { case $1 in L) echo $L ;; F) echo $((1 - L)) ;; *) echo $1 ;; esac; }
a=$(who "$1") b=$(who "$2") secs=${3:-12}
echo "Peacekeeper: node $L; the link $a-$b is cut for $secs s"
out=$(mktemp); t0=$(date +%s%3N); at() { echo "$(( $(date +%s%3N) - t0 ))"; }
( n=0; while :; do n=$((n+1)); s=$(at); r=$(ctl put "k$n" "v$n" 2>&1 | tr -d '\n'); echo "$s $(at) $r" >> "$out"; done ) &
[ -z "${LOAD:-}" ] || { T=60 ctl bench --n 1000000 --conc 8 >/dev/null 2>&1 & }
sleep 4; rule $((a+11)) -A $((b+11)); rule $((b+11)) -A $((a+11)); echo "cut    at $(at) ms"
sleep $((secs / 2)); echo "status at $(at) ms:"; T=5 ctl status | head -12
sleep $((secs - secs / 2)); rule $((a+11)) -D $((b+11)); rule $((b+11)) -D $((a+11)); echo "healed at $(at) ms"
sleep 8
awk '/"ok": *true/{if (p && $2-p > 700) printf "no confirmed write from %d to %d ms: %.1f s\n", p, $2, ($2-p)/1000; p=$2; n++} !/"ok": *true/{e[substr($0, index($0,$3), 160)]++} END{print n " confirmed, the last at " p " ms"; for (x in e) print e[x] "x " x}' "$out"
for i in 11 12 13; do echo "-- node $((i-11))"; grep -E "term|queue|lost|peer" nodes/10.77.7.$i/node.log | tail -6 | cut -c1-200; done
rm -f "$out"
