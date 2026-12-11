#!/usr/bin/env bash
# Vendor a pruned copy of SVT-AV1 into vendor/svt-av1 and record its hashes in SOURCE.json.
#
#   scripts/vendor-svt-av1.sh                    fetch the pinned commit from GitHub and write the tree
#   scripts/vendor-svt-av1.sh --from <archive>   same, from a local .tar.gz of that commit (offline)
#   scripts/vendor-svt-av1.sh --check [<dir>]    recompute every hash of <dir> (default vendor/svt-av1)
#                                                and fail on any changed, extra or missing file
#
# The pruned tree is pinned by TREE_SHA256, not by the archive bytes: GitHub does not promise
# byte-stable archives. A tree that hashes differently is refused and nothing is written.
# `ffmpeg_plugin/` holds GPL-licensed patches: it is excluded while unpacking, so it is never
# written to disk or read (clean room, AGENTS.md).
set -euo pipefail

UPSTREAM=https://github.com/AOMediaCodec/SVT-AV1
TAG=v4.3.1
COMMIT=462771f87694e959cc1d3f9addde23d7015662e3
TREE_SHA256=${SVT_AV1_TREE_SHA256:-4b7f01418b6d96102a617cedd8efe0a86709c71f5853ad15647e8399566cead7}

# Everything the static encoder library build reads with BUILD_APPS, BUILD_TESTING and PGO off,
# plus the licence, patent and release notes. Build/, cmake/toolchains, Config/, Docs/, test/,
# Source/App, third_party/googletest and the CI files are never read by that build.
KEEP=(
  CHANGELOG.md
  CMakeLists.txt
  LICENSE-BSD2.md
  LICENSE.md
  PATENTS.md
  README.md
  Source/API
  Source/Lib
  third_party/aom
  third_party/aom_dsp
  third_party/fastfeat
  third_party/safestringlib
)

root=$(cd "$(dirname "$0")/.." && pwd)
dest="$root/vendor/svt-av1"

die() { echo "vendor-svt-av1: $*" >&2; exit 1; }

# Prints the SOURCE.json for the tree in $1 (one sha256 per file, sorted by path bytes).
manifest() {
  python3 -I - "$1" "$UPSTREAM" "$TAG" "$COMMIT" <<'PY'
import hashlib, json, os, sys
top, upstream, tag, commit = sys.argv[1:5]
files = {}
for d, dirs, names in os.walk(top):
    dirs.sort()
    for n in names:
        p = os.path.join(d, n)
        rel = os.path.relpath(p, top).replace(os.sep, "/")
        if rel == "SOURCE.json":
            continue
        if os.path.islink(p):
            sys.exit(f"vendor-svt-av1: symlink in tree: {rel}")
        with open(p, "rb") as f:
            files[rel] = hashlib.sha256(f.read()).hexdigest()
ordered = sorted(files, key=lambda r: r.encode())
listing = "".join(f"{files[r]}  {r}\n" for r in ordered)
print(json.dumps({
    "name": "SVT-AV1",
    "upstream": upstream,
    "tag": tag,
    "commit": commit,
    "license": "BSD-3-Clause-Clear",
    "tree_sha256": hashlib.sha256(listing.encode()).hexdigest(),
    "files": {r: files[r] for r in ordered},
}, indent=1))
PY
}

tree_hash() { python3 -I -c 'import json,sys; print(json.load(sys.stdin)["tree_sha256"])'; }

check() {
  local dir=$1
  [[ -f "$dir/SOURCE.json" ]] || die "no SOURCE.json in $dir"
  local fresh
  fresh=$(manifest "$dir")
  if ! diff <(python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); print(json.dumps(d,indent=1))' "$dir/SOURCE.json") <(echo "$fresh") >/dev/null; then
    diff <(python3 -I -c 'import json,sys; print("\n".join(f"{v}  {k}" for k,v in json.load(open(sys.argv[1]))["files"].items()))' "$dir/SOURCE.json") \
         <(echo "$fresh" | python3 -I -c 'import json,sys; print("\n".join(f"{v}  {k}" for k,v in json.load(sys.stdin)["files"].items()))') >&2 || true
    die "$dir does not match its SOURCE.json"
  fi
  [[ $(echo "$fresh" | tree_hash) == "$TREE_SHA256" ]] || die "$dir tree hash is not the pinned $TREE_SHA256"
  echo "vendor-svt-av1: $dir matches SOURCE.json and the pin"
}

if [[ ${1-} == --check ]]; then
  check "${2:-$dest}"
  exit 0
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [[ ${1-} == --from ]]; then
  archive=${2:?--from needs an archive path}
else
  [[ $# -eq 0 ]] || die "unknown argument: $1"
  resolved=$(git ls-remote "$UPSTREAM" "refs/tags/$TAG^{}" "refs/tags/$TAG" | awk 'NR==1{print $1}')
  [[ $resolved == "$COMMIT" ]] || die "$TAG resolves to ${resolved:-nothing}, not the pinned $COMMIT"
  archive="$work/svt.tar.gz"
  curl -fsSL -o "$archive" "$UPSTREAM/archive/$COMMIT.tar.gz"
fi

mkdir "$work/src"
tar -xzf "$archive" -C "$work/src" --strip-components=1 --exclude='*/ffmpeg_plugin' --exclude='*/ffmpeg_plugin/*'
mkdir "$work/out"
for p in "${KEEP[@]}"; do
  [[ -e "$work/src/$p" ]] || die "archive lacks $p"
  mkdir -p "$work/out/$(dirname "$p")"
  cp -R "$work/src/$p" "$work/out/$p"
done

json=$(manifest "$work/out")
got=$(echo "$json" | tree_hash)
if [[ $got != "$TREE_SHA256" ]]; then
  die "pruned tree hashes to $got, not the pinned $TREE_SHA256 (wrong source; to re-pin after reviewing a new version, set SVT_AV1_TREE_SHA256)"
fi
echo "$json" > "$work/out/SOURCE.json"
rm -rf "$dest"
mkdir -p "$(dirname "$dest")"
cp -R "$work/out" "$dest"
echo "vendor-svt-av1: wrote $dest ($TAG, tree $got)"
