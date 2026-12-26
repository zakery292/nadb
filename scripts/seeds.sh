#!/bin/bash
# usage: seeds.sh FROM TO [extra args]; one seed at a time, 15 s wall cap each
from=$1; to=$2; shift 2
for s in $(seq $from $to); do
  out=$(timeout 15 "$(dirname "$0")"/../target/release/nadb-sim --seed $s "$@" 2>&1); rc=$?
  if [ $rc -eq 124 ]; then echo "seed $s WALL-TIMEOUT"; continue; fi
  echo "$out" | grep -q ": OK" || echo "$out" | grep -E "FAILED|  t=|PANIC|EVENT|LIVE|LOST|node" | head -3 | sed "s/^/seed $s: /"
done
echo done $from-$to
