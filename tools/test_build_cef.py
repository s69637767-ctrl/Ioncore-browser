"""Regression checks for the CEF launcher's enforced memory limits."""

import contextlib
import fcntl
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import build_cef


class BuildLimitsTest(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.source = self.root / "chromium/src"
        self.output = self.source / "out/test"
        for file in (self.output / "build.ninja", self.source / "buildtools/linux64/gn",
                     self.source / "third_party/ninja/ninja"):
            file.parent.mkdir(parents=True, exist_ok=True)
            file.touch()
        self.revisions = json.loads((build_cef.REPOSITORY / "native/cef-source-lock.json").read_text())
        self.effective = dict(build_cef.REQUIRED_ARGS)

    def tool_output(self, command, cwd, **kwargs):
        if command[0] == "git":
            component = "chromium" if cwd == self.source else cwd.name
            return self.revisions[component]["revision"] + "\n"
        return json.dumps([
            {"name": name, "current": {"value": value}, "default": {"value": "unused"}}
            for name, value in self.effective.items()
        ])

    def launch(self):
        with patch.object(subprocess, "check_output", side_effect=self.tool_output), \
             patch.object(subprocess, "run") as ninja, contextlib.redirect_stdout(io.StringIO()):
            build_cef.build(self.root, self.output, ["cefclient"])
            return ninja.call_args

    def test_ninja_has_fixed_limits_and_no_inherited_jobserver(self):
        with patch.dict(os.environ, {"MAKEFLAGS": "-j32", "NINJAFLAGS": "-j32"}):
            call = self.launch()
        self.assertEqual(call.args[0][-3:], ["-j1", "-l1", "cefclient"])
        self.assertNotIn("MAKEFLAGS", call.kwargs["env"])
        self.assertNotIn("NINJAFLAGS", call.kwargs["env"])

    def test_unsafe_or_missing_gn_arguments_block_ninja(self):
        for name, unsafe in (("concurrent_links", "4"), ("use_sysroot", "false"),
                             ("use_thin_lto", "true"), ("use_siso", "true"),
                             ("concurrent_links", None), ("use_sysroot", None)):
            with self.subTest(name=name, unsafe=unsafe):
                self.effective = dict(build_cef.REQUIRED_ARGS)
                if unsafe is None:
                    del self.effective[name]
                else:
                    self.effective[name] = unsafe
                with patch.object(subprocess, "check_output", side_effect=self.tool_output), \
                     patch.object(subprocess, "run") as ninja:
                    with self.assertRaisesRegex(RuntimeError, "regenerate GN"):
                        build_cef.build(self.root, self.output, ["cefclient"])
                    ninja.assert_not_called()

    def test_source_lock_blocks_build(self):
        with (self.root / ".ioncore-prepare.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with patch("sys.argv", ["build_cef.py", "--root", str(self.root), "cefclient"]), \
                 patch.object(build_cef, "build") as build, contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(build_cef.main(), 1)
                build.assert_not_called()

    def test_targets_cannot_override_job_limit(self):
        for option in ("-j32", "--jobs=32"):
            with self.subTest(option=option), \
                 patch("sys.argv", ["build_cef.py", "--root", str(self.root), "--", option]), \
                 patch.object(build_cef, "build") as build, contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as error:
                    build_cef.main()
                self.assertEqual(error.exception.code, 2)
                build.assert_not_called()


if __name__ == "__main__":
    unittest.main()
