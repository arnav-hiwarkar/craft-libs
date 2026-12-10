# Test gates

Checks that keep the tests honest, beside the Workspace gate's own test run
(`.github/workflows/workspace.yml`, `scripts/ci-workspace-tests.sh`).

## One integration-test binary per crate

AGENTS.md rule 30: a crate's integration tests are one binary, `tests/it/main.rs`. Every other test
target links the crate and its dependency tree again on every leg.
`python3 scripts/check-test-binaries.py` reads `cargo metadata --no-deps` and fails on any other
test target (`tests/*.rs`, `tests/<dir>/main.rs`, a `[[test]]` entry), naming the crate, the file
and the fix. The crates that already had more binaries are listed in its `EXCEPTIONS`; moving their
tests is a PR of its own (rule 32), which also removes the entry. A stale entry fails, so the list
only shrinks.

## Red check: a fix's tests fail without the fix

AGENTS.md rule 29: a bug fix adds a test that fails without it.
`python3 scripts/red-check.py [--base REV] [--dry-run]` runs the branch's new and changed tests on
the base tree (the merge-base with REV, default `origin/main`) and reports:

| Verdict | Exit | Meaning |
|---|---|---|
| proven | 0 | a changed test passes on HEAD and fails on the base |
| skipped | 0 | the branch only touches tests and documentation |
| not proven | 1 | every changed test that ran passes on the base, or there is none |
| inconclusive | 2 | the tests don't build on the base, or some did not run on both trees |
| error | 3 | bad arguments, a git or cargo failure, uncommitted changes, HEAD's tests don't build |

Test code (files under `tests/`, `tests.rs`, modules declared `#[cfg(test)] mod x;`, and each
`#[cfg(test)]` item of other files) is taken from HEAD and spliced onto the base's code, each item
back into its own inline module. The script's header lists the details and what it does not cover.

In the gate it runs on a Linux leg of a pull request labelled `bug` or titled `fix(`, `fix:` or
`fix!:`, unless it has the `red-check-exempt` label. There only "not proven" fails; inconclusive and
error pass with a warning. A maintainer adds `red-check-exempt` to a fix whose test cannot fail on
the base (a race, a fix proven another way, or a few lines you can check by reading).

## GPU tests do not skip on the gate

The GPU tests of craft-scopes, craft-gpu-yuv and craft-gpu-wgpu skip with a message when the host
has no graphics adapter. With `CRAFT_GPU_REQUIRED=1` the missing adapter fails them instead. The
Linux gate sets it, since it installs Mesa's Vulkan driver (lavapipe), so a runner image that lost
the driver cannot pass with no GPU test run. craft-ui's renderers already fail without an adapter.
