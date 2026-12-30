#!/bin/bash
# Builds the test network: one namespace per node and one for the test runner,
# joined by a bridge INSIDE the runner's namespace. The machine's own network
# (addresses, routes, iptables, sysctl) gets nothing.
#   10.77.7.1   jn-ctl  the runner (and the bridge)
#   10.77.7.11..15  jn-11..jn-15  nodes;  10.77.7.19  jn-19  the MySQL to compare with
set -eu
ip netns list | grep -q '^jn-ctl' && { echo "already up"; exit 0; }
N="sudo -n ip netns"
$N add jn-ctl
C="sudo -n ip -n jn-ctl"
$C link set lo up
$C link add br0 type bridge
$C addr add 10.77.7.1/24 dev br0
$C link set br0 up
for i in 11 12 13 14 15 19; do
  $N add jn-$i
  $C link add v$i type veth peer name eth0 netns jn-$i
  $C link set v$i master br0 up
  I="sudo -n ip -n jn-$i"
  $I link set lo up
  $I addr add 10.77.7.$i/24 dev eth0
  $I link set eth0 up
done
echo "up: $(ip netns list | grep -c '^jn-') namespaces"
