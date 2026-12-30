#!/bin/bash
# Makes a binary the one under test: bin/use.sh bin/nadb.NAME
# It has to be in bin/releases.tsv (bin/release.sh checked it against GitHub) or
# bin/built.tsv, bin/builds.tsv (our own word only): sha256, commit, how it was built; tabs.
set -eu
cd "$(dirname "$0")/.."
s=$(sha256sum "$1" | cut -c1-64)
cat bin/releases.tsv bin/built.tsv bin/builds.tsv 2>/dev/null | grep -m1 "^$s" || { echo "$1 ($s) is not in bin/releases.tsv, bin/built.tsv or bin/builds.tsv" >&2; exit 1; }
cp --remove-destination "$1" bin/nadb; chmod 755 bin/nadb
# The key of the test clusters, made once.
[ -s cluster.key ] || (umask 077; bin/nadb key new cluster.key) >/dev/null
