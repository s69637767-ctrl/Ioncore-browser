#!/usr/bin/env python3
"""Prepare pinned upstream sources; this does not build or enable CEF interop.

Keep the large checkout and bootstrapped tools on persistent storage outside the
Ioncore repository. Interrupted fetch/sync operations can be run again. Existing
checkouts at another revision or with local changes are never reset or replaced.
"""

import argparse
import fcntl
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys


REPOSITORY = Path(__file__).resolve().parents[1]


def run(arguments, cwd, env=None):
    print(f"[{cwd}] {subprocess.list2cmdline([str(arg) for arg in arguments])}", flush=True)
    subprocess.run(arguments, cwd=cwd, env=env, check=True)


def git_output(directory, *arguments):
    return subprocess.run(
        ["git", *arguments], cwd=directory, capture_output=True, text=True, check=True
    ).stdout.strip()


def checkout(directory, source, fetch_ref=None, dependency_root=False):
    if not directory.exists():
        directory.mkdir(parents=True)
        run(["git", "init", "--quiet"], directory)
        run(["git", "remote", "add", "origin", source["url"]], directory)
    if not (directory / ".git").is_dir():
        raise RuntimeError(f"Refusing non-checkout directory: {directory}")
    for name in ("index.lock", "shallow.lock", "HEAD.lock"):
        if (directory / ".git" / name).exists():
            raise RuntimeError(f"Git operation pending in {directory}; leave {name} intact")
    if git_output(directory, "remote", "get-url", "origin") != source["url"]:
        raise RuntimeError(f"Unexpected origin in {directory}")
    head = subprocess.run(
        ["git", "rev-parse", "--verify", "HEAD"], cwd=directory, capture_output=True, text=True
    )
    if head.returncode == 0:
        if head.stdout.strip() != source["revision"]:
            raise RuntimeError(f"Refusing to change an existing revision in {directory}")
        status = ["status", "--porcelain"]
        if dependency_root:
            # gclient adds nested dependency checkouts; tracked Chromium files
            # must remain clean while those child repositories are preserved.
            status.append("--untracked-files=no")
        if git_output(directory, *status):
            raise RuntimeError(f"Local changes require review in {directory}")
        return
    if any(entry.name != ".git" for entry in directory.iterdir()):
        raise RuntimeError(f"Unborn checkout contains files in {directory}")
    run(
        ["git", "-c", "pack.threads=1", "fetch", "--depth=1", "--no-tags", "origin",
         fetch_ref or source["revision"]], directory,
    )
    if git_output(directory, "rev-parse", "FETCH_HEAD^{commit}") != source["revision"]:
        raise RuntimeError(f"Fetched revision does not match lock in {directory}")
    run(["git", "-c", "advice.detachedHead=false", "checkout", "--detach", source["revision"]], directory)


def write_configuration(path, content):
    if path.exists():
        if path.read_text() != content:
            raise RuntimeError(f"Existing configuration requires review: {path}")
    else:
        path.write_text(content)


def prepare(root, sync):
    lock = json.loads((REPOSITORY / "native/cef-source-lock.json").read_text())
    for component in ("cef", "chromium", "depot_tools"):
        if not re.fullmatch(r"[0-9a-f]{40}", lock[component]["revision"]):
            raise RuntimeError(f"Invalid revision for {component}")
    if root == REPOSITORY or REPOSITORY in root.parents:
        raise RuntimeError("CEF sources must be outside the Ioncore repository")
    root.mkdir(parents=True, exist_ok=True)
    if not (root / "chromium/src/.git").exists() and shutil.disk_usage(root).free < 100 * 1024**3:
        raise RuntimeError("Source preparation requires at least 100 GiB of free space")
    depot = root / "depot_tools"
    checkout(depot, lock["depot_tools"])
    bootstrap = depot / lock["python_bootstrap"]
    run([str(depot / "cipd"), "ensure", "-log-level", "warning", "-ensure-file",
         "bootstrap/manifest.txt", "-root", str(bootstrap)], depot)
    python = bootstrap / "python3/bin/python3"
    run([str(python), "bootstrap/bootstrap.py", "--bootstrap-name", bootstrap.name], depot)
    env = os.environ.copy()
    env["PATH"] = os.pathsep.join((str(python.parent), str(depot), env.get("PATH", "")))
    env["DEPOT_TOOLS_UPDATE"] = "0"
    # Depot tools and vpython caches are build inputs, not runtime dependencies.
    # Persist them next to sources instead of relying on temporary storage.
    env["CIPD_CACHE_DIR"] = str(root / "cipd-cache")
    env["VPYTHON_VIRTUALENV_ROOT"] = str(root / "vpython-cache")
    checkout(root / "cef", lock["cef"])
    compatibility = (root / "cef/CHROMIUM_BUILD_COMPATIBILITY.txt").read_text()
    if f"refs/tags/{lock['chromium']['tag']}" not in compatibility:
        raise RuntimeError("CEF's Chromium compatibility differs from the source lock")
    chromium = root / "chromium"
    chromium.mkdir(exist_ok=True)
    solution = {
        "managed": False, "name": "src",
        "url": f"{lock['chromium']['url']}@{lock['chromium']['tag']}",
        "custom_vars": {"checkout_pgo_profiles": False, "source_tarball": False,
                        "siso_version": "latest"},
        "custom_deps": {}, "deps_file": "DEPS", "safesync_url": "",
    }
    configuration = chromium / ".gclient"
    if configuration.exists():
        # Read this small known-format file without executing Python from an
        # existing workspace. Whitespace and quote style are immaterial.
        import ast
        existing = configuration.read_text().strip()
        if not existing.startswith("solutions =") or ast.literal_eval(existing.split("=", 1)[1]) != [solution]:
            raise RuntimeError(f"Existing configuration requires review: {configuration}")
    else:
        write_configuration(configuration, f"solutions = {[solution]!r}\n")
    checkout(chromium / "src", lock["chromium"], f"refs/tags/{lock['chromium']['tag']}", dependency_root=True)
    if sync:
        run([str(depot / "gclient"), "sync", "--no-history", "--nohooks", "--jobs=2",
             "--revision", f"src@{lock['chromium']['revision']}"], chromium, env)
    print("Upstream sources prepared. No Ioncore producer patch or CEF build has been applied.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path, help="Persistent build directory outside the repository")
    parser.add_argument("--sync", action="store_true", help="Also download Chromium's pinned dependencies (no build/hooks)")
    arguments = parser.parse_args()
    if sys.platform != "linux":
        parser.error("This bootstrap currently supports Linux only")
    try:
        root = arguments.root.expanduser().resolve()
        if root == REPOSITORY or REPOSITORY in root.parents:
            raise RuntimeError("CEF sources must be outside the Ioncore repository")
        root.mkdir(parents=True, exist_ok=True)
        with (root / ".ioncore-prepare.lock").open("a") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as error:
                raise RuntimeError(f"Source preparation already running in {root}") from error
            prepare(root, arguments.sync)
    except (OSError, RuntimeError, ValueError, subprocess.CalledProcessError) as error:
        print(f"CEF source preparation failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
