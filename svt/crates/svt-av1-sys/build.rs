//! Builds the vendored SVT-AV1 encoder as a static library, or links one CI built earlier.
//!
//! `CRAFT_SVT_AV1_LIB_DIR` may name the install directory `scripts/build-svt-av1.sh` wrote. It is
//! used only when its `craft-svt-av1.stamp` matches this tree, target, cmake flags and the library's
//! own hash; any mismatch (or a corrupt archive) is reported as a warning and the library is
//! rebuilt from `vendor/svt-av1`. It is a cache, never a downloaded binary.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

const STAMP: &str = "craft-svt-av1.stamp";
const STAMP_VERSION: &str = "craft-svt-av1-stamp 1";

fn main() {
    println!("cargo:rerun-if-env-changed=CRAFT_SVT_AV1_LIB_DIR");
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        return;
    }
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let vendor = manifest.join("../../../vendor/svt-av1");
    let source_json = vendor.join("SOURCE.json");
    let flags_file = manifest.join("cmake-flags.txt");
    println!("cargo:rerun-if-changed={}", source_json.display());
    println!("cargo:rerun-if-changed={}", flags_file.display());

    let target = env::var("TARGET").expect("cargo sets TARGET");
    let flags = fs::read_to_string(&flags_file).expect("cmake-flags.txt is part of the crate");
    let source = fs::read_to_string(&source_json)
        .ok()
        .and_then(|json| tree_sha256(&json))
        .unwrap_or_else(|| panic!("{} is missing or has no tree_sha256", source_json.display()));
    let expected = [("source", source), ("target", target.clone()), ("flags", hex_sha256(flags.as_bytes()))];

    let cached = env::var_os("CRAFT_SVT_AV1_LIB_DIR").map(PathBuf::from).and_then(|dir| match check_stamp(&dir, &expected, &target) {
        Ok(()) => Some(dir),
        Err(why) => {
            println!("cargo:warning=CRAFT_SVT_AV1_LIB_DIR rejected ({why}); building SVT-AV1 from vendor/svt-av1");
            None
        }
    });
    let install = cached.unwrap_or_else(|| build(&vendor, &flags, &target));

    println!("cargo:rustc-link-search=native={}", install.join("lib").display());
    println!("cargo:rustc-link-lib=static=SvtAv1Enc");
    if target.contains("linux") || target.contains("freebsd") {
        println!("cargo:rustc-link-lib=pthread");
        println!("cargo:rustc-link-lib=m");
    }
    println!("cargo:include={}", install.join("include").display());
}

/// The library file name cmake installs for `target`.
fn lib_name(target: &str) -> &'static str {
    if target.contains("msvc") { "SvtAv1Enc.lib" } else { "libSvtAv1Enc.a" }
}

/// Reads `"tree_sha256": "<hex>"` from SOURCE.json without a JSON dependency.
fn tree_sha256(json: &str) -> Option<String> {
    let after = json.split_once("\"tree_sha256\"")?.1;
    let value = after.split_once('"')?.1.split_once('"')?.0;
    (value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())).then(|| value.to_owned())
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().fold(String::with_capacity(64), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    })
}

/// Accepts `dir` only if its stamp names this source, target and flags and the library matches
/// the hash the stamp records.
fn check_stamp(dir: &Path, expected: &[(&str, String)], target: &str) -> Result<(), String> {
    let stamp = dir.join(STAMP);
    let lib = dir.join("lib").join(lib_name(target));
    // A stamp or library replaced in place under the same directory must re-run this check.
    println!("cargo:rerun-if-changed={}", stamp.display());
    println!("cargo:rerun-if-changed={}", lib.display());
    let text = fs::read_to_string(&stamp).map_err(|e| format!("no readable {STAMP}: {e}"))?;
    let bytes = fs::read(&lib).map_err(|e| format!("cannot read {}: {e}", lib.display()))?;
    // scripts/build-svt-av1.sh writes exactly these lines in this order; anything else is refused.
    let mut want = format!("{STAMP_VERSION}\n");
    for (key, value) in expected {
        want.push_str(&format!("{key} {value}\n"));
    }
    want.push_str(&format!("lib {}\n", hex_sha256(&bytes)));
    if text == want {
        return Ok(());
    }
    let differs = want.lines().zip(text.lines().chain(std::iter::repeat(""))).find(|(w, t)| w != t);
    Err(match differs {
        Some((w, t)) => format!("stamp has `{t}`, this build needs `{w}`"),
        None => format!("{STAMP} has extra content"),
    })
}

fn require_tool(tool: &str) {
    if Command::new(tool).arg("--version").output().is_err() {
        panic!("craft-svt-av1-sys needs `{tool}` to build SVT-AV1: install cmake >= 3.16 and, for x86_64, nasm >= 2.14");
    }
}

fn build(vendor: &Path, flags: &str, target: &str) -> PathBuf {
    require_tool("cmake");
    if target.starts_with("x86_64") {
        require_tool("nasm");
    }
    let mut cfg = cmake::Config::new(vendor);
    cfg.profile("Release");
    for (key, value) in flags.lines().filter_map(|l| l.trim().strip_prefix("-D")?.split_once('=')) {
        cfg.define(key, value);
    }
    if target.contains("apple") {
        let arch = if target.starts_with("aarch64") { "arm64" } else { "x86_64" };
        cfg.define("CMAKE_OSX_ARCHITECTURES", arch);
    }
    cfg.build()
}
