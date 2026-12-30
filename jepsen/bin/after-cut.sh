#!/bin/bash
# Is a new Peacekeeper elected at once when the old one is cut off soon after
# the link between the two others was cut and healed?
#   [HOW=atomic] bin/after-cut.sh ROUNDS [CUT=6.4 seconds of the first cut, 0: none] [REST=4]
set -u
. "$(dirname "$0")/cluster.sh"
cluster_up
CUT=${CUT:-6.4} REST=${REST:-4}
out=$(mktemp); t0=$(date +%s%3N); at() { echo "$(( $(date +%s%3N) - t0 ))"; }
( n=0; while :; do n=$((n+1)); s=$(at); r=$(T=1 ctl put "k$n" "v$n" 2>&1 | tr -d '\n'); echo "$s $(at) $r" >> "$out"; [[ $r = *'"ok"'* ]] || sleep 0.05; done ) &
both() { rule $(($2+11)) $1 $(($3+11)); rule $(($3+11)) $1 $(($2+11)); }
# HOW=atomic: one iptables transaction; data, witness: that link goes first and
# the other some 50 ms later. With "data" the old Peacekeeper may still confirm
# a write with the witness alone, which the other data node then lacks: no one
# may be elected until the old one is back.
isolate() {
  case ${HOW:-atomic} in
    atomic) printf '*filter\n-A INPUT -s 10.77.7.%s -j DROP\n-A INPUT -s 10.77.7.13 -j DROP\n-A OUTPUT -d 10.77.7.%s -j DROP\n-A OUTPUT -d 10.77.7.13 -j DROP\nCOMMIT\n' $((F+11)) $((F+11)) | sudo -n ip netns exec jn-$((L+11)) iptables-restore -n -w ;;
    data) both -A $L $F; both -A $L 2 ;;
    witness) both -A $L 2; both -A $L $F ;;
  esac; }
sleep 3
for i in $(seq "$1"); do
  L=$(ctl status | grep -oE '^ *[0-9]+ +data +peacekeeper' | tr -dc 0-9); F=$((1 - L))
  if [ "$CUT" != 0 ]; then both -A $F 2; sleep "$CUT"; both -D $F 2; sleep "$REST"; fi
  c=$(at); isolate; sleep 3
  # The log positions of the three (buffer, on disk, committed) while it is alone.
  st=$(T=6 ctl status | awk -v l=$L '$2=="data"||$2=="witness" {printf "%s=%s/%s/%s%s ", ($1==l ? "old" : $2), $5, $6, $7, ($3=="peacekeeper" && $1!=l ? "(leads)" : "")}')
  sleep 3
  h=$(at); for n in 11 12 13; do sudo -n ip netns exec jn-$n iptables -F -w; done; sleep 7
  awk -v st="$st" -v c=$c -v h=$h -v i=$i -v l=$L '/"ok": *true/ && $1>c+150 && !f {f=$2} END{printf "round %s: node %s alone from %d to %d ms: first write begun and confirmed after %d ms%s%s\n", i, l, c, h, f-c, (f>h ? "  ONLY AFTER HEALING" : ""), "; log (buffer/disk/commit) while alone: " st}' "$out"
done
for i in 11 12 13; do echo "-- node $((i-11))"; grep -E "^nadb: (term|nothing|a message)" nodes/10.77.7.$i/node.log | cut -c1-160 | tail -14; done
rm -f "$out"
