#!/bin/bash
# The one command: every list of tests, one after the other, against one binary,
# and the archive of it all (about two and a half hours):
#   setsid nohup bin/all.sh v1.2.3 > all.log 2>&1 < /dev/null &          a release
#   setsid nohup bin/all.sh COMMIT > all.log 2>&1 < /dev/null &          built here first
#                                       (bin/commit.sh; NADB_REPO: not from GitHub)
#   setsid nohup bin/all.sh bin/nadb.NAME > all.log 2>&1 < /dev/null &   a build of
#                                                      one's own, in bin/builds.tsv
# LISTS=smoke before it: a few minutes instead, to see that it works; LISTS=trial:
# every workload once, 15 minutes.
# Fetches what is missing (bin/setup.sh). Earlier runs move to store-before-*/.
cd "$(dirname "$0")/.."
[ -n "${1:-}" ] || { sed -n '2,12p' "$0"; exit 2; }
[ -z "$(git status --short .)" ] || { echo "commit first: the manifests name a commit"; git status --short .; exit 1; }
bin/setup.sh || exit 1
if [[ $1 = v[0-9]* ]]; then bin/release.sh "$@"; elif [[ $1 =~ ^[0-9a-f]{7,40}$ ]]; then bin/commit.sh "$1"; else bin/use.sh "$1"; fi || exit 1
[ "$(ip netns list | grep -c '^jn-')" -gt 0 ] || bin/up.sh
[ ! -e store ] || mv store "store-before-$(date -u +%Y%m%dT%H%M%S)"
mkdir store
for l in ${LISTS:-healthy baseline lying bank linear aimed faults-single faults-mixed deadlink by-design}; do
  echo "$(date -u +%FT%TZ) $l"; bin/matrix.sh tests/$l.txt
done
[ -n "${LISTS:-}" ] || { echo "$(date -u +%FT%TZ) scripts"; bin/scripts.sh; }
echo "$(date -u +%FT%TZ) archive"; bin/archive.sh ${NOTES:+"$NOTES"} || exit 1
echo "$(date -u +%FT%TZ) ALL-DONE"
