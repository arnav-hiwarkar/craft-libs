#!/usr/bin/env bash
# Build the vendored SVT-AV1 static library for the host and install it with a stamp that
# craft-svt-av1-sys's build.rs checks before it links it (CRAFT_SVT_AV1_LIB_DIR=<out-dir>).
#
#   scripts/build-svt-av1.sh <target-triple> <out-dir>
#
# The cmake flags come from svt/crates/svt-av1-sys/cmake-flags.txt, the same file build.rs uses.
set -euo pipefail

target=${1:?usage: build-svt-av1.sh <target-triple> <out-dir>}
out=${2:?usage: build-svt-av1.sh <target-triple> <out-dir>}
root=$(cd "$(dirname "$0")/.." && pwd)
src="$root/vendor/svt-av1"
flags_file="$root/svt/crates/svt-av1-sys/cmake-flags.txt"

host=$(rustc -vV | sed -n 's/^host: //p')
[[ $target == "$host" ]] || { echo "build-svt-av1: only the host target ($host) is supported, not $target" >&2; exit 1; }
command -v cmake >/dev/null || { echo "build-svt-av1: install cmake >= 3.16" >&2; exit 1; }
if [[ $target == x86_64* ]]; then
  command -v nasm >/dev/null || { echo "build-svt-av1: install nasm >= 2.14 (x86_64)" >&2; exit 1; }
fi

sha256() { python3 -I -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$1"; }
source_hash=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["tree_sha256"])' "$src/SOURCE.json")

mapfile -t flags < <(grep -E '^-D' "$flags_file")
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
rm -rf "$out"
cmake -S "$src" -B "$build" "${flags[@]}" -DCMAKE_INSTALL_PREFIX="$out"
cmake --build "$build" --parallel "$(getconf _NPROCESSORS_ONLN)"
cmake --install "$build"

lib="$out/lib/libSvtAv1Enc.a"
[[ -f $lib ]] || { echo "build-svt-av1: $lib was not installed" >&2; exit 1; }
cat > "$out/craft-svt-av1.stamp" <<STAMP
craft-svt-av1-stamp 1
source $source_hash
target $target
flags $(sha256 "$flags_file")
lib $(sha256 "$lib")
STAMP
echo "build-svt-av1: installed $lib"
