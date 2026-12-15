#!/usr/bin/env bash
# Run the CEF OSR lease probe under the Khronos validation layer.
set -euo pipefail
root=${IONCORE_NATIVE:-/home/kila/ioncore-native}
out="$root/chromium/src/out/Release_GN_x64"
logs=$(mktemp -d "$root/validation/cef-osr-XXXXXXXX")
export IONCORE_PROBE_LOG_DIR="$logs"
echo "CEF OSR validation logs: $logs"
unset VK_LAYER_ENABLES VK_LAYER_DISABLES VK_LAYER_MESSAGE_ID_FILTER
export VK_LAYER_PATH="$root/validation/usr/share/vulkan/explicit_layer.d"
export LD_LIBRARY_PATH="$root/validation/usr/lib:$out${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation
export VK_LAYER_LOG_FILENAME=stdout
export VK_LAYER_VALIDATE_CORE=true
export VK_LAYER_CHECK_SHADERS=true
export VK_LAYER_VALIDATE_SYNC=true
export VK_LAYER_REPORT_FLAGS=error,warn,info
export VK_LAYER_DEBUG_ACTION=VK_DBG_LAYER_ACTION_LOG_MSG
export VK_LOADER_DEBUG=error

timeout --kill-after=10s 150s "$out/cef_lease_probe" "$@" 2>&1 | tee "$logs/host.log"
python3 "$(dirname "$0")/validate.py" "$logs"
