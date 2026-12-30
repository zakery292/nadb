#!/bin/bash
# Stops what runs inside our namespaces (nothing else) and removes them.
set -u
for ns in $(ip netns list | awk '/^jn-/{print $1}'); do
  p=$(sudo -n ip netns pids "$ns"); [ -z "$p" ] || sudo -n kill -9 $p
done
sleep 0.5
for ns in $(ip netns list | awk '/^jn-/{print $1}'); do sudo -n ip netns del "$ns"; done
echo "left: $(ip netns list | grep -c '^jn-')"
