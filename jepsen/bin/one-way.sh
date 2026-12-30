#!/bin/bash
# One direction of the nodes' links is cut, clients go on (one_way.clj):
#   bin/one-way.sh L F 25    the Peacekeeper no longer hears the other data node
#   bin/one-way.sh F L 25    the other way round
set -u
. "$(dirname "$0")/cluster.sh"
cluster_up
who() { case $1 in L) echo 10.77.7.$((L + 11)) ;; F) echo 10.77.7.$((12 - L)) ;; esac; }
echo "Peacekeeper: node $L"
java_ctl jepsen.nadb.one-way "$(who "$1")" "$(who "$2")" "$3"
for i in 11 12 13; do echo "-- node $((i - 11))"; grep -E "^nadb: (term|nothing|a message)" nodes/10.77.7.$i/node.log | cut -c1-200 | tail -12; done
