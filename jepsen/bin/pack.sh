#!/bin/bash
# Compresses the large files of finished runs (xz); deletes nothing else.
cd "$(dirname "$0")/.."
find "${1:-store}" -path '*/2*' -type f -size +64k ! -name "*.xz" \( -name 'history.*' -o -name timeline.html -o -name test.jepsen -o -name jepsen.log \) \
  -not -path '*/current/*' -not -path '*/latest/*' -print0 | nice -n 15 xargs -0 -r xz -T1 -3
