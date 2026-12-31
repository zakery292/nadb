#!/usr/bin/env bash
# Local bare-repository check for two result publishers racing on one branch.
set -euo pipefail
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
git init -q --bare "$root/remote.git"
git init -q -b results "$root/seed"
printf 'old public\n' > "$root/seed/public-suite.svg"
git -C "$root/seed" add public-suite.svg
git -C "$root/seed" -c user.name=test -c user.email=test@example.invalid commit -q -m seed
git -C "$root/seed" push -q "$root/remote.git" results

mkdir "$root/public" "$root/sequelize"
printf 'new public\n' > "$root/public/public-suite.svg"
printf 'sequelize badge\n' > "$root/sequelize/sequelize.svg"
printf '{}\n' > "$root/sequelize/sequelize-counts.json"
printf 'failures\n' > "$root/sequelize/sequelize-report.md"
RESULTS_REMOTE="$root/remote.git" scripts/publish-results.sh "$root/public" public-suite.svg > "$root/public.log" 2>&1 &
public_pid=$!
RESULTS_REMOTE="$root/remote.git" scripts/publish-results.sh "$root/sequelize" sequelize.svg sequelize-counts.json sequelize-report.md > "$root/sequelize.log" 2>&1 &
sequelize_pid=$!
wait "$public_pid" || { cat "$root/public.log"; exit 1; }
wait "$sequelize_pid" || { cat "$root/sequelize.log"; exit 1; }
test "$(git --git-dir="$root/remote.git" show results:public-suite.svg)" = 'new public'
test "$(git --git-dir="$root/remote.git" show results:sequelize.svg)" = 'sequelize badge'
test "$(git --git-dir="$root/remote.git" show results:sequelize-counts.json)" = '{}'
test "$(git --git-dir="$root/remote.git" show results:sequelize-report.md)" = 'failures'
git init -q --bare "$root/first.git"
RESULTS_REMOTE="$root/first.git" scripts/publish-results.sh "$root/public" public-suite.svg
test "$(git --git-dir="$root/first.git" show results:public-suite.svg)" = 'new public'
echo 'both publishers kept both result sets; first publish created the branch'
