#!/bin/bash
# Makes a published release of nadb the binary under test:
#   bin/release.sh v1.2.3            fetches it from GitHub
#   bin/release.sh v1.2.3 DIR        its files are in DIR already (program, SHA256SUMS)
# What has to be so, or it stops: the program's sha256 is the one in the release's
# SHA256SUMS; GitHub names the same for the file; the tag is a commit of the public
# repository; GitHub's own run of release.yml for that tag built that commit and
# succeeded; the program gives the tag's version. All of it goes into
# bin/releases.tsv and from there into the manifest of every run.
# (With --draft before the tag what GitHub shows only of published releases, its
# checksum, is not asked for, and the manifests say so.)
set -eu
cd "$(dirname "$0")/.."
draft=; [ "${1:-}" = --draft ] && { draft=1; shift; }
tag=$1 dir=${2:-}; v=${tag#v}
repo=${NADB_REPO:-https://github.com/zakery292/nadb} api=${NADB_API:-https://api.github.com/repos/zakery292/nadb}
no() { echo "NOT TAKEN: $*" >&2; exit 1; }
[[ $tag =~ ^v[0-9][0-9A-Za-z.+-]*$ ]] || no "not a tag of a release: $tag"
arch=$(uname -m); f=nadb-$v-linux-$arch
if [ -z "$dir" ]; then
  dir=dl/release-$tag; mkdir -p "$dir"
  for x in "$f" SHA256SUMS; do curl -fsSL --retry 3 -o "$dir/$x" "$repo/releases/download/$tag/$x" || no "$repo has no $x for $tag"; done
fi
[ -s "$dir/$f" ] && [ -s "$dir/SHA256SUMS" ] || no "$dir needs $f and SHA256SUMS"
sum=$(sha256sum "$dir/$f" | cut -c1-64)
want=$(awk -v f="$f" '{n=$2; sub(/^\*/, "", n)} n==f {print $1}' "$dir/SHA256SUMS")
[ "$sum" = "$want" ] || no "$f has sha256 $sum, SHA256SUMS says ${want:-nothing}"
commit=$(git ls-remote "$repo" "refs/tags/$tag" "refs/tags/$tag^{}" | awk '{c=$1} END{print c}')
[ -n "$commit" ] || no "$repo has no tag $tag"
said=
if [ -z "$draft" ]; then
  said=$(curl -fsSL "$api/releases/tags/$tag" | python3 -I -c '
import json, sys
print(next((a.get("digest") or "" for a in json.load(sys.stdin)["assets"] if a["name"] == sys.argv[1]), ""))' "$f") || no "GitHub does not show the release $tag"
  [ "$said" = "sha256:$sum" ] || no "GitHub names ${said:-no checksum} for $f"
fi
run=$(curl -fsSL "$api/actions/workflows/release.yml/runs?event=push&branch=$tag" | python3 -I -c '
import json, sys
for r in json.load(sys.stdin)["workflow_runs"]:
    if r["head_branch"] == sys.argv[1] and r["head_sha"] == sys.argv[2] and r["conclusion"] == "success":
        print(r["html_url"]); break' "$tag" "$commit") || no "GitHub does not show its runs"
[ -n "$run" ] || no "no successful run of release.yml for $tag at $commit"
chmod 755 "$dir/$f"
[ "$("$dir/$f" version)" = "nadb $v ($arch)" ] || no "it calls itself $("$dir/$f" version)"
how="GitHub release $tag, $f, built by $run; sha256 as in its SHA256SUMS$([ -n "$draft" ] && echo " (a draft: GitHub's own checksum not compared)" || echo " and as GitHub names it")"
touch bin/releases.tsv; grep -v "^$sum" bin/releases.tsv > bin/releases.new || true
printf '%s\t%s\t%s\n' "$sum" "$commit" "$how" >> bin/releases.new; mv bin/releases.new bin/releases.tsv
cp --remove-destination "$dir/$f" "bin/nadb.$tag"
bin/use.sh "bin/nadb.$tag"
