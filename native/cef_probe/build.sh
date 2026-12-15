#!/usr/bin/env bash
# Build the CEF OSR lease probe: Rust consumer cdylib + CEF C++ host.
set -euo pipefail

root=${IONCORE_NATIVE:-/home/kila/ioncore-native}
src="$root/chromium/src"
out="$src/out/Release_GN_x64"
repo=$(cd "$(dirname "$0")/../.." && pwd)
cxx="$src/third_party/llvm-build/Release+Asserts/bin/clang++"
sysroot="$src/build/linux/debian_bullseye_amd64-sysroot"
libcxx_include="$out/gen/third_party/libc++/src/include"
libcxxabi_include="$src/third_party/libc++abi/src/include"

if [[ ! -s "$out/libcef.so" || ! -s "$out/obj/cef/libcef_dll_wrapper.a" ]]; then
  echo "Build libcef and libcef_dll_wrapper first" >&2
  exit 2
fi

cd "$repo"
export RUSTUP_HOME="$root/rustup"
export CARGO_HOME="$root/cargo"
export PATH="$root/rustup/toolchains/1.100.1-x86_64-unknown-linux-gnu/bin:$PATH"
cargo rustc -j1 --lib -p ioncore-render --release --locked --features cef-osr-probe \
  --target-dir "$repo/target" \
  --crate-type cdylib

# The client-visible header tree is normally staged by make_distrib. Recreate
# its only generated substitution: the Chromium net error list.
headers=$(mktemp -d "$root/cef-headers-XXXXXXXX")
trap 'rm -rf -- "$headers"' EXIT
cp -a "$src/cef/include" "$headers/include"
cp "$out/gen/cef/include/cef_config.h" "$out/gen/cef/include/cef_api_versions.h" \
  "$headers/include/"
cp "$src/net/base/net_error_list.h" "$headers/include/base/internal/cef_net_error_list.h"

"$cxx" -std=c++17 -O2 -fno-exceptions -fno-rtti -fPIC -Werror -Wformat \
  -nostdinc++ \
  --target=x86_64-unknown-linux-gnu --sysroot="$sysroot" \
  -DUSING_CEF_SHARED -D__STDC_CONSTANT_MACROS -D__STDC_FORMAT_MACROS \
  -D_FILE_OFFSET_BITS=64 -D_LARGEFILE_SOURCE -D_LARGEFILE64_SOURCE \
  -D_GNU_SOURCE -D_LIBCPP_HARDENING_MODE=_LIBCPP_HARDENING_MODE_EXTENSIVE \
  -D_LIBCPP_INSTRUMENTED_WITH_ASAN=0 -DNDEBUG -DDCHECK_ALWAYS_ON=1 \
  -I"$src/buildtools/third_party/libc++" \
  -isystem"$libcxx_include" -isystem"$libcxxabi_include" \
  -I"$headers" -c "$repo/native/cef_probe/cef_probe.cc" -o "$headers/cef_probe.o"

"$cxx" -fuse-ld=lld -nostdlib++ "$headers/cef_probe.o" \
  "$out/obj/cef/libcef_dll_wrapper.a" \
  -L"$out" -L"$repo/target/release" \
  -Wl,--no-as-needed -lbase_allocator_partition_allocator_src_partition_alloc_allocator_shim \
  -Wl,--as-needed -lioncore_render -lcef -lc++ -latomic \
  "$src/third_party/llvm-build/Release+Asserts/lib/clang/22/lib/x86_64-unknown-linux-gnu/libclang_rt.builtins.a" \
  -Wl,-rpath,"$out" -Wl,-rpath,"$repo/target/release" \
  -lpthread -ldl -lrt -lX11 \
  -o "$out/cef_lease_probe"

echo "built $out/cef_lease_probe"
