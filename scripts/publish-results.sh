#!/usr/bin/env bash
# Update only the named files on results. Retry a rejected push from the new tip
# so two nightly publishers cannot erase each other's files.
set -euo pipefail

if [ "$#" -lt 2 ]; then
  echo 'usage: publish-results.sh SOURCE_DIR FILE...' >&2
  exit 2
fi
source_dir=$(realpath "$1")
shift
for file in "$@"; do
  case "$file" in
    */* | . | ..) echo "expected a filename: $file" >&2; exit 2 ;;
  esac
  test -f "$source_dir/$file" || { echo "missing result: $file" >&2; exit 2; }
done

remote=${RESULTS_REMOTE:-"${GITHUB_SERVER_URL:?}/${GITHUB_REPOSITORY:?}"}
scratch_root=$(mktemp -d)
trap 'rm -rf "$scratch_root"' EXIT
export GIT_TERMINAL_PROMPT=0

for attempt in $(seq 1 8); do
  scratch="$scratch_root/$attempt"
  git init -q "$scratch"
  git -C "$scratch" remote add origin "$remote"
  if git -C "$scratch" -c credential.helper= -c 'credential.helper=!gh auth git-credential' ls-remote --exit-code origin refs/heads/results >/dev/null; then
    git -C "$scratch" -c credential.helper= -c 'credential.helper=!gh auth git-credential' fetch -q origin refs/heads/results
    git -C "$scratch" checkout -q -B results FETCH_HEAD
  else
    code=$?
    if [ "$code" -ne 2 ]; then
      echo "could not read results branch (exit $code)" >&2
      exit 1
    fi
    git -C "$scratch" checkout -q --orphan results
  fi

  for file in "$@"; do cp "$source_dir/$file" "$scratch/$file"; done
  git -C "$scratch" add -- "$@"
  if git -C "$scratch" diff --cached --quiet; then exit 0; fi
  git -C "$scratch" -c user.name=github-actions \
      -c user.email='41898282+github-actions[bot]@users.noreply.github.com' \
      commit -q -m "Update test results for ${GITHUB_SHA:-local}"
  if git -C "$scratch" -c credential.helper= -c 'credential.helper=!gh auth git-credential' \
      push -q origin HEAD:refs/heads/results; then
    exit 0
  fi
  echo "results branch moved; retrying publish ($attempt/8)" >&2
  sleep 1
done
echo 'could not publish results after eight attempts' >&2
exit 1
