#!/usr/bin/env bash
set -euo pipefail
root=${IONCORE_NATIVE:-/home/kila/ioncore-native}
src="$root/chromium/src"
out="$src/out/Release_GN_x64"
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
if (( $# > 1 )) || [[ $# == 1 && $1 != --live ]]; then
  echo 'usage: run.sh [--live]' >&2
  exit 2
fi
export RUSTUP_HOME="$root/rustup" CARGO_HOME="$root/cargo"
export PATH="$RUSTUP_HOME/toolchains/1.100.1-x86_64-unknown-linux-gnu/bin:$PATH"
cargo rustc -j1 --lib -p ioncore-net --locked --features cef-doh \
  --target-dir "$repo/target" --crate-type cdylib
headers=$(mktemp -d "$root/cef-doh-build-XXXXXXXX")
trap 'rm -rf -- "$headers"' EXIT
cp -a "$src/cef/include" "$headers/include"
cp "$out/gen/cef/include/"{cef_config.h,cef_api_versions.h} "$headers/include/"
cp "$src/net/base/net_error_list.h" "$headers/include/base/internal/cef_net_error_list.h"
cxx="$src/third_party/llvm-build/Release+Asserts/bin/clang++"
"$cxx" -std=c++17 -O2 -fno-exceptions -fno-rtti -fPIC -Werror -Wformat \
  -nostdinc++ --sysroot="$src/build/linux/debian_bullseye_amd64-sysroot" \
  -DUSING_CEF_SHARED -D_FILE_OFFSET_BITS=64 -DNDEBUG -DDCHECK_ALWAYS_ON=1 \
  -D_LIBCPP_HARDENING_MODE=_LIBCPP_HARDENING_MODE_EXTENSIVE \
  -I"$src/buildtools/third_party/libc++" \
  -isystem"$out/gen/third_party/libc++/src/include" -isystem"$src/third_party/libc++abi/src/include" \
  -I"$headers" -I"$src" -c native/cef_doh_probe/probe.cc -o "$headers/probe.o"
"$cxx" -fuse-ld=lld -nostdlib++ "$headers/probe.o" "$out/obj/cef/libcef_dll_wrapper.a" \
  -L"$out" -L"$repo/target/debug" \
  -Wl,--no-as-needed -lbase_allocator_partition_allocator_src_partition_alloc_allocator_shim \
  -lsandbox_linux_sandbox_services \
  -Wl,--as-needed -lioncore_net -lnet -lcef -lc++ -latomic -lpthread -ldl -lrt -lX11 \
  -Wl,-rpath,"$out" -Wl,-rpath,"$repo/target/debug" -o "$out/cef_doh_probe"
mkdir -p "$root/validation"
IONCORE_DOH_PROBE_DIR=$(mktemp -d "$root/validation/cef-doh-XXXXXXXX")
export IONCORE_DOH_PROBE_DIR
echo "CEF DNS logs: $IONCORE_DOH_PROBE_DIR"
export LD_LIBRARY_PATH="$out${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
timeout --kill-after=5s 45s "$out/cef_doh_probe" "$@" 2>&1 | tee "$IONCORE_DOH_PROBE_DIR/host.log"
grep -qx 'cef_doh_probe: PASS' "$IONCORE_DOH_PROBE_DIR/host.log"
if grep -i 'dlsym' "$IONCORE_DOH_PROBE_DIR"/*.log; then
  exit 1
fi
