#!/bin/bash
# The account the clients log in with, made as a node's owner makes the first
# one: on the node itself. With a cluster key nobody else gets in before that.
#   account.sh DIR      (inside the node's namespace; password on stdin)
set -eu
H=$(cd "$(dirname "$0")/.." && pwd)
echo "mysql = 0.0.0.0:3306" > "$1/account.conf"
read -r p
for _ in $(seq 60); do
  out=$(echo "$p" | "$H/bin/nadb" account new --user jepsen --password-stdin --config "$1/account.conf" 2>&1) && { echo made; exit 0; }
  sleep 0.5
done
echo "$out"; exit 1
