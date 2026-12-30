#!/usr/bin/env bash
# sqllogictest, the public SQL test suite of the SQLite project (5.7 million queries for MySQL with their answers; those meant for other databases only are left out), on a server.
#   scripts/public-suite.sh PORT [PART/OF]
# PORT: 127.0.0.1, root without a password: a throwaway server only. SUITE_EVERY=20: every 20th file, a few minutes.
# SUITE_DIR: where the suite is kept (1.1 GB; default ~/.cache/nadb-public-suite). See compat/public-suite.js.
set -eu
[ $# -ge 1 ] || { sed -n '2,5p' "$0" | cut -c3-; exit 2; }
cd "$(dirname "$0")/.."
commit=c93ac416f05635ff5cc490009add936d9753d01d
dir=${SUITE_DIR:-$HOME/.cache/nadb-public-suite}
if [ "$(git -C "$dir" rev-parse -q --verify HEAD 2>/dev/null)" != $commit ]; then
  mkdir -p "$dir"; git -C "$dir" init -q
  git -C "$dir" fetch -q --depth 1 https://github.com/gregrahn/sqllogictest.git $commit || { echo "NOT MEASURED: the suite could not be fetched" >&2; exit 2; }
  git -C "$dir" -c gc.auto=0 checkout -q --force FETCH_HEAD
fi
exec node compat/public-suite.js "$1" "$dir/test" "${2:-0/1}"
