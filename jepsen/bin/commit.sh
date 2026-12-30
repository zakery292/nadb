#!/bin/bash
# Builds nadb at a commit and makes it the binary under test:
#   bin/commit.sh COMMIT          from GitHub, or from NADB_REPO: a checkout, a bundle
# The build is ours, not the release's: the manifests say :our-own-word.
set -eu
cd "$(dirname "$0")/.."; H=$PWD
want=$1 repo=${NADB_REPO:-https://github.com/zakery292/nadb}
[[ $want =~ ^[0-9a-f]{7,40}$ ]] || { echo "not a commit: $want" >&2; exit 1; }
[ -d "$HOME/.cargo/bin" ] && PATH=$HOME/.cargo/bin:$PATH
w=$H/plant/commit; rm -rf "$w"; mkdir -p "$w"
git clone -q --no-checkout "$repo" "$w/src"
c=$(git -C "$w/src" rev-parse --verify -q "$want^{commit}") || { echo "$want is not in $repo" >&2; exit 1; }
b=bin/nadb.${c:0:12}
if [ ! -x "$b" ] || ! grep -q "^$(sha256sum "$b" | cut -c1-64)" bin/built.tsv 2>/dev/null; then
  git -C "$w/src" checkout -q "$c"
  (cd "$w/src" && CARGO_TARGET_DIR=$w/target CARGO_PROFILE_RELEASE_DEBUG=0 nice -n 15 cargo build --release --locked -q -j "${JOBS:-2}" -p nadb)
  cp --remove-destination "$w/target/release/nadb" "$b"
  printf '%s\t%s\t%s\n' "$(sha256sum "$b" | cut -c1-64)" "$c" "bin/commit.sh: cargo build --release --locked, no debug info, $(cd "$w/src" && rustc --version)" >> bin/built.tsv
fi
rm -rf "$w"
bin/use.sh "$b"
