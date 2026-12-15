import re
import sys
from pathlib import Path


def validate(directory):
    logs = {path.name: path.read_text(errors="replace") for path in directory.glob("*.log")}
    for name, text in logs.items():
        error = re.search(
            r"VUID-|SYNC-HAZARD|Validation (?:Error|Warning)|ERROR.*Vulkan|"
            r"Vulkan.*(?:failed|error)|Frame lease registry destroyed with|"
            r"CEF OSR readiness export failed|cef_lease_probe: FAIL",
            text, re.IGNORECASE,
        )
        if error:
            raise ValueError(f"{name}: {error.group()}")
    for role, minimum in (("browser", 2), ("gpu", 1)):
        files = [text for name, text in logs.items() if name.startswith(role + "-")]
        if len(files) != 1:
            raise ValueError(f"Expected one {role} process log, found {len(files)}")
        text = files[0]
        instances = text.split("CURRENT-VALIDATION-ENABLED")[1:]
        if len(instances) < minimum:
            raise ValueError(f"Missing Khronos validation for {role}")
        for instance in instances:
            flags = instance.partition("Objects:")[0]
            if "- Core Checks" not in flags or "- Synchronization" not in flags:
                raise ValueError(f"Incomplete validation for {role}")
        if role == "browser" and "cef_lease_probe: PASS" not in text:
            raise ValueError("Missing acceptance result")
    host = logs.get("host.log", "")
    if host.count("Vulkan adapter NVIDIA GeForce GTX 1650") != 2:
        raise ValueError("Expected two GTX 1650 consumer devices")
    if re.findall(r"Viz quarantine (\d+)", host) != ["2", "1", "0"]:
        raise ValueError("Missing per-frame quarantine acknowledgements")
    samples = re.findall(r"soak=(\d+) fds=(\d+) rss_kib=(\d+)", host)
    if [int(index) for index, _, _ in samples] != list(range(61)):
        raise ValueError("Incomplete resource samples")
    if int(samples[-1][1]) > int(samples[0][1]):
        raise ValueError("FD count grew during soak")
    if max(int(rss) for _, _, rss in samples) > int(samples[0][2]) + 16 * 1024:
        raise ValueError("RSS limit exceeded")


if __name__ == "__main__":
    try:
        validate(Path(sys.argv[1]))
    except (OSError, ValueError) as error:
        sys.exit(f"CEF OSR validation failed: {error}")
    print("CEF OSR probe passed Khronos core and synchronization validation.")
