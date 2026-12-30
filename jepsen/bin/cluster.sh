# Sourced: a cluster of two data nodes and a witness with a throwaway key and
# the account jepsen, without Jepsen. Sets L, the Peacekeeper's number.
cd "$(dirname "${BASH_SOURCE[0]}")/.."; H=$PWD; . bin/env.sh
KEY=$H/cluster.key
[ -s "$KEY" ] || { (umask 077; bin/nadb key new "$KEY") >/dev/null; }
CL="0=D@10.77.7.11:7100:7200,1=D@10.77.7.12:7100:7200,2=W@10.77.7.13:7100:7200"
ns() { local n=$1; shift; sudo -n ip netns exec "jn-$n" sudo -n -u "$(id -un)" "$@"; }
ctl() { ns ctl env NADB_CLUSTER="$CL" NADB_KEY_FILE="$KEY" timeout "${T:-15}" bin/nadb "$@"; }
rule() { sudo -n ip netns exec "jn-$1" iptables "$2" INPUT -s "10.77.7.$3" -j DROP -w; }
trap 'for i in 11 12 13; do sudo -n ip netns exec jn-$i iptables -F -w; ns $i bin/node.sh kill $H/nodes/10.77.7.$i; done >/dev/null; kill $(jobs -p) 2>/dev/null' EXIT
cluster_up() {
  local i my new=
  # (Versions that ask for it are told that the cluster is new.)
  ! grep -aqF -- --new-cluster bin/nadb || new=--new-cluster
  for i in 11 12 13; do
    ns $i bin/node.sh kill $H/nodes/10.77.7.$i; ns $i bin/node.sh wipe $H/nodes/10.77.7.$i
    my=; [ $i = 13 ] || my="--mysql 0.0.0.0:3306"
    ns $i bin/node.sh start $H/nodes/10.77.7.$i env NADB_CLUSTER="$CL" NADB_KEY_FILE="$KEY" $H/bin/nadb serve --id $((i - 11)) --dir $H/nodes/10.77.7.$i/data --cache-mb 128 $my $new
  done >/dev/null
  echo jepsenpw | ns 11 bin/account.sh $H/nodes/10.77.7.11 | sed 's/^/account: /'
  L=; for _ in $(seq 60); do L=$(ctl status | grep -oE '^ *[0-9]+ +data +peacekeeper' | tr -dc 0-9); [ -n "$L" ] && break; sleep 0.5; done
}
java_ctl() { ns ctl env IDLE="${IDLE:-0}" BUSY="${BUSY:-}" PATH="$JN/bin/shim:$PATH" nice -n 10 "$JAVA_HOME/bin/java" -Xmx300m -cp "$(cat .cp)" clojure.main -m "$@" 2>&1 | grep -vE "DEBUG|WARN org.maria"; }
