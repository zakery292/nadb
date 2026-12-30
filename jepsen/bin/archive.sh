#!/bin/bash
# One archive of all runs in store/: nadb-jepsen-DATE-COMMIT.tar.gz. Refuses if
# the runs are not all of one nadb binary and one commit of this harness.
#   bin/archive.sh [FILE with more notes for its README]
set -eu
cd "$(dirname "$0")/.."
exec python3 -I bin/archive.py "$PWD" "${1:-}"
