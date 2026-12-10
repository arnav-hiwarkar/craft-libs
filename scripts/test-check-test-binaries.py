#!/usr/bin/env python3
"""Tests for scripts/check-test-binaries.py, without cargo."""

import importlib.util
from pathlib import Path
import sys
import unittest

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("check_test_binaries", Path(__file__).with_name("check-test-binaries.py"))
checker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(checker)


def package(name, *tests, root="/w/crates/x"):
    targets = [{"kind": ["lib"], "name": name.replace("-", "_"), "src_path": f"{root}/src/lib.rs"}]
    targets += [{"kind": ["test"], "name": Path(t).parent.name if t.endswith("main.rs") else Path(t).stem, "src_path": f"{root}/{t}"} for t in tests]
    return {"name": name, "manifest_path": f"{root}/Cargo.toml", "targets": targets}


class ProblemsTests(unittest.TestCase):
    def test_the_it_binary_passes(self):
        meta = {"packages": [package("craft-a", "tests/it/main.rs")]}
        self.assertEqual(checker.problems(meta, exceptions={}), [])

    def test_a_stray_file_names_crate_file_and_fix(self):
        meta = {"packages": [package("craft-a", "tests/it/main.rs", "tests/probe.rs")]}
        [message] = checker.problems(meta, exceptions={})
        self.assertIn("craft-a", message)
        self.assertIn("tests/probe.rs", message)
        self.assertIn("tests/it/probe.rs", message)

    def test_a_directory_binary_other_than_it_fails(self):
        meta = {"packages": [package("craft-a", "tests/qa/main.rs")]}
        [message] = checker.problems(meta, exceptions={})
        self.assertIn("tests/it/qa.rs", message)

    def test_a_windows_path_is_read_as_posix(self):
        pkg = package("craft-a", "tests\\it\\main.rs", root="C:\\w\\crates\\a")
        self.assertEqual(checker.problems({"packages": [pkg]}, exceptions={}), [])

    def test_an_exception_passes_and_a_stale_one_fails(self):
        meta = {"packages": [package("craft-a", "tests/old.rs")]}
        self.assertEqual(checker.problems(meta, exceptions={("craft-a", "tests/old.rs"): "why"}), [])
        stale = {("craft-a", "tests/old.rs"): "why", ("craft-b", "tests/gone.rs"): "why"}
        [message] = checker.problems(meta, exceptions=stale)
        self.assertIn("craft-b", message)
        self.assertIn("remove the entry", message)

    def test_every_exception_has_a_reason(self):
        self.assertTrue(all(reason.strip() for reason in checker.EXCEPTIONS.values()))


if __name__ == "__main__":
    unittest.main()
