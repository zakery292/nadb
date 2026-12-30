#!/bin/bash
# A transaction opened through the data node that does not lead has a row
# locked; then the link between the two data nodes is cut (or HOW=kill, pause:
# that node is killed, paused; HOW=none: nothing). How long does a client of the
# Peacekeeper wait for the row, and for another row?
# BUSY=wait, loop: the transaction has a statement under way at that moment.
#   [HOW=cut] bin/lock-cut.sh L F SECONDS
set -u
. "$(dirname "$0")/cluster.sh"
HOW=${HOW:-cut}
cluster_up
who() { case $1 in L) echo $L ;; F) echo $((1 - L)) ;; *) echo $1 ;; esac; }
a=$(who "$1") b=$(who "$2")
echo "Peacekeeper: node $L; HOW=$HOW, for $3 s, idle before: ${IDLE:-0} ms, BUSY=${BUSY:-}"
java_ctl jepsen.nadb.lock-cut "$HOW" "10.77.7.$((a+11))" "10.77.7.$((b+11))" "$3"
grep -hE "nothing heard|clos|acknowledg" nodes/*/node.log | grep -v "TLS" | cut -c1-220
