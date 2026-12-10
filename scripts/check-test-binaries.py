#!/usr/bin/env python3
"""Fail on an integration-test binary other than `tests/it/main.rs` (AGENTS.md rule 30).

Every test target links its crate and the crate's whole dependency tree again, on every CI leg, so
a crate keeps its integration tests in one binary, `tests/it/main.rs`. This reads
`cargo metadata --no-deps` and fails on any other test target: `tests/*.rs`, `tests/<dir>/main.rs`
and `[[test]]` entries alike. The error names the crate, the file and the fix.

The crates that broke the rule when this check came in are listed in `EXCEPTIONS`; moving their
tests is a PR of its own (rule 32). An entry that no longer matches a target fails too, so the list
only shrinks. A new exception needs its reason.

    python3 scripts/check-test-binaries.py            # cargo metadata of the current workspace
    python3 scripts/check-test-binaries.py meta.json  # a saved `cargo metadata --no-deps` output
"""

import json
from pathlib import PurePosixPath
import subprocess
import sys

ALLOWED = "tests/it/main.rs"

PRE_EXISTING = "pre-existing when the check came in; fold into tests/it/ in its own PR"
# Fork only: the targets that broke rule 30 on 2026-12-11, (package, target path in the package).
EXCEPTIONS = {
    (package, path): PRE_EXISTING
    for package, paths in {
        "craft-aaf": ["tests/bento_api.rs"],
        "craft-audio": ["tests/ui/main.rs"],
        "craft-cfb": ["tests/writer_scale.rs"],
        "craft-control": ["tests/agents.rs"],
        "craft-csv": ["tests/sylk.rs"],
        "craft-design-lint": ["tests/workspace.rs"],
        "craft-develop": ["tests/inpaint_parity.rs"],
        "craft-develop-model": ["tests/merge_and_reset.rs"],
        "craft-docx": ["tests/mail_merge.rs", "tests/screentips.rs"],
        "craft-drawingml": ["tests/preset_table.rs"],
        "craft-flow": ["tests/round_trip.rs"],
        "craft-font-manager": ["tests/remote.rs"],
        "craft-geom": ["tests/prop_geom.rs"],
        "craft-gzip": ["tests/writer.rs"],
        "craft-html": ["tests/doc.rs"],
        "craft-i18n": ["tests/catalog.rs"],
        "craft-jsonrpc": ["tests/server.rs"],
        "craft-jxl": ["tests/roundtrip.rs"],
        "craft-latex": ["tests/hostile.rs"],
        "craft-math": [
            "tests/linear_empty_limits.rs",
            "tests/linear_multichar_base.rs",
            "tests/linear_script_base.rs",
            "tests/number_bases.rs",
            "tests/stacked_scripts.rs",
        ],
        "craft-media-testkit": ["tests/hostile.rs"],
        "craft-mime": ["tests/hostile.rs"],
        "craft-ods": ["tests/read.rs"],
        "craft-opc": ["tests/package.rs"],
        "craft-pcraft-bundle": ["tests/directory_cleanup.rs"],
        "craft-pe": ["tests/pe_optional_header_framing.rs"],
        "craft-plotter": ["tests/golden.rs"],
        "craft-press-print": ["tests/press_print.rs"],
        "craft-pst": ["tests/test_support.rs"],
        "craft-raw": ["tests/orf_corpus.rs"],
        "craft-rtf": ["tests/read_write.rs"],
        "craft-shx": ["tests/compiler.rs"],
        "craft-sqlite": ["tests/wire.rs"],
        "craft-suite-account": ["tests/review_repro.rs"],
        "craft-svg": ["tests/roundtrip.rs"],
        "craft-testkit": [
            "tests/log_foreign.rs",
            "tests/log_global.rs",
            "tests/log_thread.rs",
            "tests/mcp.rs",
            "tests/mcp_child.rs",
        ],
        "craft-texture": ["tests/decode.rs"],
        "craft-trace": ["tests/enhanced_preset_name.rs", "tests/quality/main.rs", "tests/shared_boundaries.rs"],
        "craft-usd": ["tests/scene.rs"],
        "craft-webp": ["tests/animation_public.rs"],
    }.items()
    for path in paths
}
# Targets already on xc/base when the check merged but missing from the list above: they reached xc/base
# through a sync of upstream main after the check's PR CI ran (its base was fdf5d84cc).
EXCEPTIONS[("craft-update", "tests/release_build.rs")] = (
    "pre-existing on xc/base (upstream f336fa63f, synced after the check's CI base); fold into tests/it/ in its own PR"
)


def test_targets(metadata):
    """(package, target name, path relative to the package) of every test target."""
    for package in metadata["packages"]:
        root = PurePosixPath(package["manifest_path"].replace("\\", "/")).parent
        for target in package["targets"]:
            if "test" in target["kind"]:
                path = PurePosixPath(target["src_path"].replace("\\", "/"))
                try:
                    relative = path.relative_to(root).as_posix()
                except ValueError:
                    relative = path.as_posix()
                yield package["name"], target["name"], relative


def problems(metadata, exceptions=EXCEPTIONS):
    """One message per stray test target and per exception that matches no target."""
    found = []
    seen = set()
    for package, name, path in test_targets(metadata):
        if path == ALLOWED:
            continue
        seen.add((package, path))
        if (package, path) in exceptions:
            continue
        module = PurePosixPath(path)
        stem = module.parent.name if module.name == "main.rs" else module.stem
        found.append(
            f"{package}: test target `{name}` ({path}) is a separate test binary; move it to "
            f"`tests/it/{stem}.rs` and add `mod {stem};` to `tests/it/main.rs`"
        )
    for package, path in sorted(set(exceptions) - seen):
        found.append(
            f"{package}: {path} is listed in EXCEPTIONS (scripts/check-test-binaries.py) but is no "
            "test target any more; remove the entry"
        )
    return found


def main(argv):
    if len(argv) > 1:
        print("usage: check-test-binaries.py [cargo-metadata.json]", file=sys.stderr)
        return 2
    if argv:
        with open(argv[0], encoding="utf-8") as file:
            metadata = json.load(file)
    else:
        out = subprocess.run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
        metadata = json.loads(out)
    found = problems(metadata)
    for line in found:
        print(f"error: {line}", file=sys.stderr)
    if found:
        print(f"{len(found)} problem(s); AGENTS.md rule 30 wants one binary per crate, tests/it/main.rs", file=sys.stderr)
        return 1
    print("test binaries: every crate has at most tests/it/main.rs, or an EXCEPTIONS entry")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
