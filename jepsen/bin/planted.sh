#!/bin/bash
# Can the runs fail? The lines of tests/planted.txt, REPEAT times each (5), against
# nadb with each planted fault (bin/plant.sh builds them first), and all lines
# against the same nadb without one:
#   setsid nohup bin/planted.sh [NAME...] > planted.log 2>&1 < /dev/null &
# ONLY=TEXT before it: only the lines with that text, results beside the others in
# store-planted/NAME+TEXT/.
# Results in store-planted/NAME/, "notices N of 5": bin/planted-table.py
cd "$(dirname "$0")/.."
[ -z "$(git status --short .)" ] || { echo "commit first: the manifests name a commit"; git status --short .; exit 1; }
[ $# -gt 0 ] || set -- $(cd planted && ls *.patch | sed 's/\.patch$//') none
# What is shown here has to be about the lists of the release, word for word.
grep '|' tests/planted.txt | grep -v '^#' | sed 's/^[^|]*| *//' | while read -r l; do
  grep -qxFe "$l" $(sed -n 's/^for l in ${LISTS:-\(.*\)}; do$/\1/p' bin/all.sh | sed 's#[^ ]*#tests/&.txt#g') || { echo "not in the lists of bin/all.sh: $l"; exit 1; }
done || exit 1
[ "$(ip netns list | grep -c '^jn-')" -gt 0 ] || bin/up.sh
[ ! -e store ] || mv store "store-before-$(date -u +%Y%m%dT%H%M%S)"
mkdir -p store-planted
for n in "$@"; do
  bin/use.sh "bin/nadb.planted-$n" || exit 1
  echo "$(date -u +%FT%TZ) $n"; mkdir store
  for _ in $(seq "${REPEAT:-5}"); do
    awk -F'|' -v n="$n" '!/^#/ && NF==2 && (n=="none" || (" " $1 " ") ~ (" " n " ")) {sub(/^ */, "", $2); print $2}' tests/planted.txt | grep -Fe "${ONLY:-}"
  done > store/planted-lines.txt
  bin/matrix.sh store/planted-lines.txt
  n=$n${ONLY:++$ONLY}
  [ ! -e "store-planted/$n" ] || mv "store-planted/$n" "store-planted/$n-before-$(date -u +%Y%m%dT%H%M%S)"
  mv store "store-planted/$n"
done
echo "$(date -u +%FT%TZ) ALL-DONE"
