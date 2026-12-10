#!/usr/bin/env python3
"""Tests for scripts/red-check.py, without cargo: the Rust splitting and splicing, which tests
changed, where they run, the verdicts, and the plan over a scratch git repository."""

import contextlib
import importlib.util
import io
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import unittest

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("red_check", Path(__file__).with_name("red-check.py"))
rc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rc)

SRC = textwrap.dedent(
    """\
    //! A crate. `#[cfg(test)] mod fake {` in a doc comment is no module.
    pub fn f(x: u8) -> u8 {
        let s = "}{ #[cfg(test)]";
        let c = '}';
        x + 1
    }

    pub mod sha {
        pub fn hex() -> &'static str { r#"a"}"# }

        #[cfg(test)]
        mod tests {
            #[test]
            fn known() { assert_eq!(super::hex(), "a\\"}"); }
        }
    }

    #[cfg(test)]
    thread_local! { static HOOK: u8 = 0; }

    #[cfg(all(test, feature = "x"))]
    mod tests {
        use super::*;

        #[test]
        fn adds_one() { assert_eq!(f(1), 2); }

        #[tokio::test]
        async fn later() {}

        fn helper() {}
    }
    """
)


class BlankTests(unittest.TestCase):
    def test_strings_comments_and_chars_are_blanked_at_the_same_length(self):
        b = rc.blank(SRC)
        self.assertEqual(len(b), len(SRC))
        self.assertEqual(b.count("\n"), SRC.count("\n"))
        self.assertNotIn("fake", b)
        self.assertNotIn('"}{', b)
        self.assertEqual(b.count("{"), b.count("}"))

    def test_a_lifetime_is_not_a_char(self):
        src = "fn f<'a>(x: &'a str) -> char { 'x' }"
        self.assertEqual(rc.blank(src).count("'a"), 2)


class ItemTests(unittest.TestCase):
    def test_test_items_at_any_depth(self):
        found = [(i["path"], SRC[i["body"] : i["body"] + 14]) for i in rc.test_items(SRC)]
        self.assertEqual(found, [(("sha",), "mod tests {\n  "), ((), "thread_local! "), ((), "mod tests {\n  ")])

    def test_not_test_is_no_test_item(self):
        self.assertEqual(rc.test_items("#[cfg(not(test))]\nfn f() {}\n#[cfg(all(unix, not(test)))]\nfn g() {}\n"), [])

    def test_const_with_a_struct_literal_ends_at_its_semicolon(self):
        src = "const X: S = S { a: 1 };\n#[cfg(test)]\nmod tests {}\n"
        [item] = rc.test_items(src)
        self.assertTrue(src[item["body"] :].startswith("mod tests"))

    def test_non_test_code_ignores_test_items_and_whitespace(self):
        changed_test = SRC.replace("fn adds_one() { assert_eq!(f(1), 2); }", "fn adds_one() { assert_eq!(f(2), 3); }")
        self.assertEqual(rc.non_test_code(SRC), rc.non_test_code(changed_test.replace("    x + 1", "x  +  1")))
        self.assertNotEqual(rc.non_test_code(SRC), rc.non_test_code(SRC.replace("x + 1", "x + 2")))


class SpliceTests(unittest.TestCase):
    def test_head_tests_go_onto_base_code_in_their_own_module(self):
        base = SRC.replace("x + 1", "x + 2").replace("fn adds_one() { assert_eq!(f(1), 2); }", "")
        out, missing = rc.splice(base, SRC)
        self.assertEqual(missing, set())
        self.assertIn("x + 2", out)
        self.assertIn("fn adds_one()", out)
        self.assertEqual(out.count("fn known()"), 1)
        sha = out.index("pub mod sha")
        self.assertLess(sha, out.index("fn known()"))
        self.assertLess(out.index("fn known()"), out.index("thread_local!"))
        self.assertEqual(rc.splice(SRC, SRC)[0].count("#[cfg(test)]"), SRC.count("#[cfg(test)]"))

    def test_a_module_the_base_lacks_is_reported(self):
        base = "pub fn hex() {}\n"
        head = "pub mod sha {\n    pub fn hex() {}\n    #[cfg(test)]\n    mod tests { #[test] fn t() {} }\n}\n"
        out, missing = rc.splice(base, head)
        self.assertEqual(out, base)
        self.assertEqual(missing, {("sha",)})


class ChangedTestsTests(unittest.TestCase):
    def test_only_test_functions_inside_test_items_count_in_a_source_file(self):
        found = rc.test_fns(SRC, whole_file=False)
        self.assertEqual(set(found), {(("sha", "tests"), "known"), (("tests",), "adds_one"), (("tests",), "later")})

    def test_an_attribute_change_is_a_change_and_whitespace_is_not(self):
        before = rc.test_fns(SRC, False)
        after = rc.test_fns(SRC.replace("#[tokio::test]", "#[tokio::test]\n    #[ignore]"), False)
        self.assertNotEqual(before[(("tests",), "later")], after[(("tests",), "later")])
        spaced = rc.test_fns(SRC.replace("assert_eq!(f(1), 2);", "assert_eq!( f(1),  2 );"), False)
        self.assertEqual(before, spaced)

    def test_a_trial_is_a_test(self):
        src = "#[trial]\nfn a() {}\n#[craft_ui::testing::trial(ignore)]\nfn b() {}\n#[trial_helper]\nfn c() {}\n"
        self.assertEqual(set(rc.test_fns(src, whole_file=True)), {((), "a"), ((), "b")})

    def test_same_named_tests_in_two_modules_are_distinct(self):
        src = "mod a { #[test] fn t() {} }\nmod b { #[test] fn t() {} }\n"
        self.assertEqual(set(rc.test_fns(src, whole_file=True)), {(("a",), "t"), (("b",), "t")})


class TestFileTests(unittest.TestCase):
    def test_paths_under_tests_or_named_tests_rs(self):
        self.assertTrue(rc.is_test_path("crates/a/tests/it/x.rs"))
        self.assertTrue(rc.is_test_path("crates/a/src/b/tests.rs"))
        self.assertFalse(rc.is_test_path("crates/a/src/tests_x.rs"))

    def test_declared_test_module_files(self):
        files = {
            "c/src/lib.rs": "mod gpu;\n#[cfg(test)]\nmod lib_tests;\n// #[cfg(test)] mod commented;\n",
            "c/src/gpu.rs": '#[cfg(test)]\n#[path = "gpu_tests.rs"]\nmod tests;\n',
        }
        read = files.get
        self.assertEqual(rc.declared_test_module("c/src/lib_tests.rs", read), ("c/src/lib.rs", "lib_tests"))
        self.assertEqual(rc.declared_test_module("c/src/gpu_tests.rs", read), ("c/src/gpu.rs", "tests"))
        self.assertIsNone(rc.declared_test_module("c/src/commented.rs", read))
        self.assertIsNone(rc.declared_test_module("c/src/gpu.rs", read))


class BinaryTests(unittest.TestCase):
    TARGETS = [("lib", "craft_a", "src/lib.rs", True), ("test", "it", "tests/it/main.rs", True), ("test", "old", "tests/old.rs", True)]

    def test_files_map_to_their_binary_and_module(self):
        self.assertEqual(rc.binary_for("src/lib.rs", self.TARGETS), (["--lib"], ()))
        self.assertEqual(rc.binary_for("src/a/mod.rs", self.TARGETS), (["--lib"], ("a",)))
        self.assertEqual(rc.binary_for("src/a/b.rs", self.TARGETS), (["--lib"], ("a", "b")))
        self.assertEqual(rc.binary_for("tests/it/x/y.rs", self.TARGETS), (["--test", "it"], ("x", "y")))
        self.assertEqual(rc.binary_for("tests/old.rs", self.TARGETS), (["--test", "old"], ()))
        self.assertIsNone(rc.binary_for("src/main.rs", self.TARGETS))
        self.assertIsNone(rc.binary_for("benches/b.rs", self.TARGETS))


    def test_a_lib_that_mounts_tests_it_runs_them_as_lib_tests(self):
        targets = [("lib", "craft_d", "src/lib.rs", True)]
        lib = '#[cfg(all(test, feature = "screen-testing"))]\n#[path = "../tests/it/main.rs"]\npub(crate) mod integration;\n'
        mounted = rc.mounts(targets, {"src/lib.rs": lib}.get)
        self.assertEqual(mounted, [("tests/it/main.rs", ("integration",))])
        self.assertEqual(rc.binary_for("tests/it/measure.rs", targets, mounted), (["--lib"], ("integration", "measure")))


class VerdictTests(unittest.TestCase):
    def test_verdicts(self):
        self.assertEqual(rc.verdict({}, only_tests=True)[0], rc.SKIPPED)
        self.assertEqual(rc.verdict({}, only_tests=False)[0], rc.NOT_PROVEN)
        self.assertEqual(rc.verdict({"a": ("ok", "failed"), "b": ("ok", "ok")}, False)[0], rc.PROVEN)
        self.assertEqual(rc.verdict({"a": ("ok", "ok")}, False)[0], rc.NOT_PROVEN)
        self.assertEqual(rc.verdict({"a": ("ok", "ok"), "b": (None, None)}, False)[0], rc.INCONCLUSIVE)
        # Failing on both trees (flaky, or needs what the runner lacks) is not run, not proof.
        self.assertEqual(rc.verdict({"a": ("failed", "failed")}, False)[0], rc.INCONCLUSIVE)

    def test_libtest_output(self):
        out = "running 2 tests\ntest a::b ... ok\ntest a::c ... FAILED\ntest a::d ... ignored\n"
        self.assertEqual(rc.parse_results(out), {"a::b": "ok", "a::c": "failed", "a::d": None})

    def test_gate_fails_only_when_not_proven(self):
        for verdict, gate_code in [(rc.PROVEN, 0), (rc.SKIPPED, 0), (rc.NOT_PROVEN, 1), (rc.INCONCLUSIVE, 0), (rc.ERROR, 0)]:
            with self.subTest(verdict=verdict):
                original = rc.run
                rc.run = lambda args, v=verdict: (v, "why")
                try:
                    with contextlib.redirect_stdout(io.StringIO()):
                        self.assertEqual(rc.main(["--gate"]), gate_code)
                        self.assertEqual(rc.main([]), rc.EXIT[verdict])
                finally:
                    rc.run = original

    def test_unknown_arguments_are_an_error(self):
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(rc.main(["--dryrun"]), 3)


def git(cwd, *args):
    subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True)


class PlanTests(unittest.TestCase):
    """plan() over a two-commit scratch repository: a fix in lib.rs with its test inline."""

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.root = Path(self.dir.name)
        self.cwd = os.getcwd()
        git(self.root, "init", "-q")
        git(self.root, "config", "user.email", "t@example.invalid")
        git(self.root, "config", "user.name", "t")

    def tearDown(self):
        os.chdir(self.cwd)
        self.dir.cleanup()

    def commit(self, files):
        for path, text in files.items():
            (self.root / path).parent.mkdir(parents=True, exist_ok=True)
            (self.root / path).write_text(text)
        git(self.root, "add", "-A")
        git(self.root, "commit", "-qm", "c")
        return subprocess.run(["git", "rev-parse", "HEAD"], cwd=self.root, capture_output=True, text=True, check=True).stdout.strip()

    def plan(self, base):
        os.chdir(self.root)
        changed = [tuple(line.split("\t", 1)) for line in rc.git("diff", "--name-status", "--no-renames", base, "HEAD").splitlines()]
        pkgs = [("craft-a", "crates/a", [("lib", "craft_a", "src/lib.rs", True), ("test", "it", "tests/it/main.rs", True)])]
        return rc.plan(pkgs, rc.text_reader("HEAD"), rc.text_reader(base), changed)

    def test_a_fix_with_an_inline_test(self):
        base = self.commit({"crates/a/src/lib.rs": "pub fn f() -> u8 { 1 }\n", "crates/a/tests/it/main.rs": "mod x;\n", "crates/a/tests/it/x.rs": "#[test]\nfn t() {}\n"})
        self.commit(
            {
                "crates/a/src/lib.rs": "pub fn f() -> u8 { 2 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn two() { assert_eq!(super::f(), 2); }\n}\n",
                "crates/a/tests/it/x.rs": "#[test]\nfn t() {}\n\n#[test]\nfn u() {}\n",
                "crates/a/README.md": "docs\n",
            }
        )
        files, runs, tests, not_runnable, only_tests = self.plan(base)
        self.assertFalse(only_tests)
        self.assertEqual(not_runnable, [])
        self.assertEqual(runs, {("craft-a", ("--lib",)): ["tests::two"], ("craft-a", ("--test", "it")): ["x::u"]})
        spliced = files["crates/a/src/lib.rs"].decode()
        self.assertIn("{ 1 }", spliced)
        self.assertIn("fn two()", spliced)
        self.assertEqual(files["crates/a/tests/it/x.rs"], (self.root / "crates/a/tests/it/x.rs").read_bytes())
        self.assertEqual(len(tests), 2)

    def test_a_test_only_change_is_skipped(self):
        base = self.commit({"crates/a/src/lib.rs": "pub fn f() -> u8 { 1 }\n"})
        self.commit({"crates/a/src/lib.rs": "pub fn f() -> u8 { 1 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn one() {}\n}\n"})
        self.assertTrue(self.plan(base)[4])


if __name__ == "__main__":
    unittest.main()
