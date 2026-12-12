#!/usr/bin/env python3
"""Run hardware import tests and reject errors recorded by Vulkan validation.

Requires an installed/discoverable VK_LAYER_KHRONOS_validation. For a local SDK,
set VK_LAYER_PATH and LD_LIBRARY_PATH before invoking this script. Logs persist
in a fresh subdirectory of --output; a passing Rust test alone is insufficient.
"""

import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


REPOSITORY = Path(__file__).resolve().parents[1]
TESTS = (
    "cancelled_imports_reclaim_leases_after_native_fences",
    "dma_buf_gpu_copy_preserves_pixels_and_holds_lease",
    "cancelled_external_imports_reclaim_leases_after_native_fences",
    "external_dma_buf_copy_preserves_pixels_and_holds_lease",
)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path, help="Persistent log directory")
    parser.add_argument("--cargo", default="cargo", help="Cargo executable")
    arguments = parser.parse_args()
    if sys.platform != "linux":
        parser.error("DMA-BUF validation requires Linux")
    try:
        output = arguments.output.expanduser().resolve()
        output.mkdir(parents=True, exist_ok=True)
        run_directory = Path(tempfile.mkdtemp(prefix="import-", dir=output))
        env = os.environ.copy()
        # Do not mix old enables/disables with the current layer settings.
        env.pop("VK_LAYER_ENABLES", None)
        env.pop("VK_LAYER_DISABLES", None)
        env.pop("VK_LAYER_MESSAGE_ID_FILTER", None)
        env.update({
            "VK_INSTANCE_LAYERS": "VK_LAYER_KHRONOS_validation",
            "VK_LAYER_VALIDATE_CORE": "true",
            "VK_LAYER_CHECK_SHADERS": "true",
            "VK_LAYER_VALIDATE_SYNC": "true",
            "VK_LAYER_REPORT_FLAGS": "error,warn,info",
            "VK_LAYER_DEBUG_ACTION": "VK_DBG_LAYER_ACTION_LOG_MSG",
        })
        print(f"Validation artifacts: {run_directory}", flush=True)
        # The layer opens its log per instance. Run each fixture in a separate
        # process/file so that the second instance cannot erase the first log.
        for test in TESTS:
            validation_log = run_directory / f"{test}.validation.log"
            tests_log = run_directory / f"{test}.tests.log"
            env["VK_LAYER_LOG_FILENAME"] = str(validation_log)
            command = [arguments.cargo, "test", "-p", "ioncore-render", "--locked",
                       f"native::linux::tests::{test}", "--", "--exact", "--ignored",
                       "--test-threads=1", "--nocapture"]
            with tests_log.open("w") as test_log:
                with subprocess.Popen(command, cwd=REPOSITORY, env=env, stdout=subprocess.PIPE,
                                      stderr=subprocess.STDOUT, text=True) as process:
                    for line in process.stdout:
                        print(line, end="", flush=True)
                        test_log.write(line)
                    result = process.wait()
            tests = tests_log.read_text()
            validation = validation_log.read_text() if validation_log.exists() else ""
            if result:
                print(f"Hardware test failed (exit {result})", file=sys.stderr)
                return 1
            # The layer emits this when its file logger is installed. Missing
            # layers or ignored logging settings must never count as clean.
            if "Logging validation error to " + str(validation_log) not in tests:
                print("No evidence that the validation file logger was active", file=sys.stderr)
                return 1
            if "- Core Checks" not in validation or "- Synchronization" not in validation:
                print("Layer did not confirm core and synchronization validation", file=sys.stderr)
                return 1
            if re.search(r"Validation (?:Error|Warning):|SYNC-HAZARD|VUID-", validation):
                print(validation, file=sys.stderr)
                print("Vulkan validation rejected the run", file=sys.stderr)
                return 1
            if "1 passed; 0 failed" not in tests:
                print(f"Expected hardware acceptance test to run: {test}", file=sys.stderr)
                return 1
        print(f"All {len(TESTS)} hardware import tests passed with no Vulkan validation errors or warnings.")
        return 0
    except (OSError, ValueError) as error:
        print(f"Hardware validation failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
