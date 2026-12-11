#!/usr/bin/env bash
# Fork only (B113): fails when a workflow step uses an action at a ref the actions lockfile has no
# entry for. `gh actions-lock` rewrites a workflow's ref to the lockfile's, so committing a lockfile
# regenerated from an older base (an `@xc/base` entry) beside a workflow pinned by commit leaves the
# two out of step, which `gh actions-lock --verify` does not report. Reusable workflows
# (`.../.github/workflows/<file>@<ref>`) are not in the lockfile, so they are not checked.
set -euo pipefail
lock=.github/workflows/actions.lock
missing=0
while read -r ref; do
  key=$(printf '%s' "$ref" | sed -E 's#^([^/]+/[^/@]+)(/[^@]*)?@#\1@#')
  grep -qF "'$key':" "$lock" || { echo "::error file=$lock::no lock entry for $key (a workflow uses $ref)"; missing=1; }
done < <(grep -hoE '^\s*(- )?uses:\s*[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+(/[^@ ]*)?@[^ #]+' .github/workflows/*.yml | sed -E 's/.*uses:\s*//' | grep -v '/.github/workflows/' | sort -u)
exit "$missing"
