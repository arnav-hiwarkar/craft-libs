#!/usr/bin/env bash
# vendor-svt-av1.sh --check must accept the committed tree and refuse a changed, extra or missing file.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
script="$root/scripts/vendor-svt-av1.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

"$script" --check "$root/vendor/svt-av1" >/dev/null

expect_refused() {
  local what=$1
  if "$script" --check "$work/t" >/dev/null 2>&1; then
    echo "FAIL: --check accepted a tree with $what" >&2
    exit 1
  fi
  echo "ok: refused $what"
}

fresh() { rm -rf "$work/t"; cp -R "$root/vendor/svt-av1" "$work/t"; }

fresh; printf ' ' >> "$work/t/Source/API/EbSvtAv1Enc.h"; expect_refused "a changed file"
fresh; echo x > "$work/t/Source/Lib/extra.c"; expect_refused "an extra file"
fresh; rm "$work/t/LICENSE.md"; expect_refused "a missing file"
fresh; python3 -I - "$work/t/SOURCE.json" <<'PY'
import json, sys
p = sys.argv[1]; d = json.load(open(p)); d["files"]["LICENSE.md"] = "0" * 64
json.dump(d, open(p, "w"), indent=1)
PY
expect_refused "a SOURCE.json hash that does not match"
