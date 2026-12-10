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

## GPU tests do not skip on the gate

The GPU tests of craft-scopes, craft-gpu-yuv and craft-gpu-wgpu skip with a message when the host
has no graphics adapter. With `CRAFT_GPU_REQUIRED=1` the missing adapter fails them instead. The
Linux gate sets it, since it installs Mesa's Vulkan driver (lavapipe), so a runner image that lost
the driver cannot pass with no GPU test run. craft-ui's renderers already fail without an adapter.
