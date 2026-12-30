#!/bin/bash
# Builds nadb with one planted fault each, to see which workload notices:
#   bin/plant.sh SOURCE [NAME...]     SOURCE: a checkout of nadb; NAME: none (as it
#                                     is) and the files of planted/ without .patch
# Each becomes bin/nadb.planted-NAME, with a line in bin/builds.tsv. The checkout is
# copied to plant/, nothing in it changes. These programs lose data: never use
# them for anything else.
set -eu
cd "$(dirname "$0")/.."; H=$PWD
src=$(cd "$1" && pwd); shift
commit=$(cat "$src/.commit" 2>/dev/null || git -C "$src" rev-parse HEAD)
[ $# -gt 0 ] || set -- none $(cd planted && ls *.patch | sed 's/\.patch$//')
[ -d "$HOME/.cargo/bin" ] && PATH=$HOME/.cargo/bin:$PATH
for n in "$@"; do
  # (A new copy, with the time of now, each time: cargo goes by the files' times, and
  # one put back with its old time was not built again. So one fault stayed in the
  # next program once.)
  rm -rf plant/work; mkdir -p plant/work
  rsync -rlp --exclude target --exclude .git "$src/" plant/work/
  [ "$n" = none ] || patch -s -p1 -d plant/work < "planted/$n.patch"
  (cd plant/work && CARGO_TARGET_DIR=$H/plant/target CARGO_PROFILE_RELEASE_DEBUG=0 nice -n 15 cargo build --release --locked -q -j "${JOBS:-2}" -p nadb)
  cp --remove-destination plant/target/release/nadb "bin/nadb.planted-$n"
  s=$(sha256sum "bin/nadb.planted-$n" | cut -c1-64)
  grep -q "^$s" bin/builds.tsv || printf '%s\t%s\t%s\n' "$s" "$commit" "bin/plant.sh, planted fault: $n" >> bin/builds.tsv
  echo "$n $s"
done
