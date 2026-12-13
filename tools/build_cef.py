#!/usr/bin/env python3
"""Build an already generated CEF tree with one Ninja job and one linker.

Run source sync, Chromium hooks and CEF GN generation first. This launcher
checks effective GN arguments, rather than trusting comments in args.gn, and
never edits an existing configuration. All targets must be explicit.
"""

import argparse
import fcntl
import json
import os
from pathlib import Path
import re
import subprocess
import sys


REPOSITORY = Path(__file__).resolve().parents[1]
REQUIRED_ARGS = {
    "concurrent_links": "1",
    "use_sysroot": "true",
    "use_thin_lto": "false",
    "use_siso": "false",
}


def build(root, output, targets):
    source = root / "chromium/src"
    if root == REPOSITORY or REPOSITORY in root.parents:
        raise RuntimeError("CEF build inputs must be outside the Ioncore repository")
    if source not in output.parents or not (output / "build.ninja").is_file():
        raise RuntimeError("Output must be a generated build directory under chromium/src")
    revisions = json.loads((REPOSITORY / "native/cef-source-lock.json").read_text())
    for name, directory in (("chromium", source), ("cef", source / "cef"),
                            ("depot_tools", root / "depot_tools")):
        head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=directory, text=True).strip()
        if head != revisions[name]["revision"]:
            raise RuntimeError(f"Unexpected {name} revision in {directory}")
    gn = source / "buildtools/linux64/gn"
    ninja = source / "third_party/ninja/ninja"
    if not gn.is_file() or not ninja.is_file():
        raise RuntimeError("Pinned GN/Ninja missing; finish gclient sync first")
    env = os.environ.copy()
    bootstrap = root / "depot_tools" / revisions["python_bootstrap"] / "python3/bin"
    env["PATH"] = os.pathsep.join((str(bootstrap), str(root / "depot_tools"), env.get("PATH", "")))
    env["DEPOT_TOOLS_UPDATE"] = "0"
    env["CIPD_CACHE_DIR"] = str(root / "cipd-cache")
    env["VPYTHON_VIRTUALENV_ROOT"] = str(root / "vpython-cache")
    # Avoid inherited jobserver/recursive build settings increasing concurrency.
    env.pop("MAKEFLAGS", None)
    env.pop("NINJAFLAGS", None)
    arguments = json.loads(subprocess.check_output(
        [str(gn), "args", str(output), "--list", "--json"], cwd=source, env=env, text=True,
    ))
    effective = {arg["name"]: arg.get("current", arg["default"])["value"] for arg in arguments}
    for name, expected in REQUIRED_ARGS.items():
        if effective.get(name) != expected:
            raise RuntimeError(f"Set {name}={expected} and regenerate GN (effective: {effective.get(name)!r})")
    command = [str(ninja), "-C", str(output), "-j1", "-l1", *targets]
    print(subprocess.list2cmdline(command), flush=True)
    subprocess.run(command, cwd=source, env=env, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path, help="Persistent CEF source root")
    parser.add_argument("--output", default="out/Release_GN_x64", type=Path,
                        help="Generated output, relative to chromium/src or absolute")
    parser.add_argument("targets", nargs="+", help="Explicit Ninja targets, e.g. cefclient")
    arguments = parser.parse_args()
    if sys.platform != "linux":
        parser.error("This launcher currently supports Linux only")
    if any(not re.fullmatch(r"[A-Za-z0-9_./:+-]+", target) or target.startswith("-")
           for target in arguments.targets):
        parser.error("Expected target names, not Ninja options")
    try:
        root = arguments.root.expanduser().resolve()
        output = (root / "chromium/src" / arguments.output).resolve()
        # Share the source-preparation lock: do not compile during sync/patching.
        with (root / ".ioncore-prepare.lock").open("a") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as error:
                raise RuntimeError(f"Source preparation or build already running in {root}") from error
            build(root, output, arguments.targets)
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        print(f"CEF build failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
