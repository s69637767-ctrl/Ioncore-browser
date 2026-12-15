# CEF OSR lease probe

Hardware acceptance host for the experimental producer-lease ABI
(`lease_token`, readiness fence, `release_lease`, and per-frame teardown proof)
on Linux/Vulkan.

This standalone test host uses the experimental CEF API. The Linux headers
include the extra fields by default. Viz uses leases only when the client
selects that API, passes `--ioncore-osr-leases` and enables shared textures.
The probe runs a local `data:` page on X11 with the sandbox disabled. It
uses ANGLE Vulkan, native Viz Vulkan and a separate GPU process. The network
service runs in the browser process with hostname resolution blocked. The
probe disables the persistent JS code cache. These settings apply only to
the test host.

## Pieces

- `crates/ioncore-render/src/cef.rs` — C ABI mirror, FD duplication, lease pool,
  three-way release outcome (`ABANDONED`/`GPU_COMPLETE`/`UNUSED`), and the
  per-frame teardown proof callback.
- `crates/ioncore-render/src/cef/probe.rs` and `probe/worker.rs` — the GPU
  worker imports DMA-BUFs through the native copy path. A signalled fence
  permits `CEF_LEASE_GPU_COMPLETE`. The CEF UI thread dispatches all callbacks
  without waiting for the GPU.
- `native/cef_probe/cef_probe.cc` — CEF host: windowless browser with shared
  textures, holds two frames from one generation, abandons both, confirms them
  one at a time after the worker recreates its Vulkan device, and samples
  resources during recovery.

## Prerequisites

- Matching `libcef`, `libcef_dll_wrapper` and `libGLESv2` built with the
  [three patches](../patches/README.md) in
  `<root>/chromium/src/out/Release_GN_x64`.
- `resources.pak`, `icudtl.dat`, `locales/en-US.pak`, `v8_context_snapshot.bin`
  present next to `libcef.so` (normal CEF output layout).
- Khronos validation layer at `<root>/validation/usr` and an X11 display on
  the NVIDIA GeForce GTX 1650. `IONCORE_NATIVE` selects the native root and
  defaults to `/home/kila/ioncore-native`.

## Build and run

```sh
native/cef_probe/build.sh
native/cef_probe/run.sh
```

`build.sh` rebuilds the Rust cdylib with `--features cef-osr-probe` and
compiles the C++ host with Chromium's sysroot and libc++ headers. The final
link uses the host glibc for the Rust library and loads Chromium's allocator
shim first. The temporary header and object directory is removed on exit.

`run.sh` writes a fresh directory under `<root>/validation/cef-osr-*` and
checks both browser Vulkan instances and the GPU process log for Khronos Core
Checks and Synchronization. Check the exit status of `run.sh` because the
validator runs after the C++ host exits. Recheck a saved run with
`python3 native/cef_probe/validate.py <run-directory>`.

## Pass criteria

After the first accelerated paint the host allows ten seconds for Chromium
profile startup. It releases these initial frames as `UNUSED` without
blocking the UI. The host prints one counter line and exits 0 only when

- at least three frames completed before the simulated consumer loss;
- two frames from one generation are retained, then both become quarantined;
- new paints report the Viz quarantine count going from 2 to 1 to 0 as each
  teardown proof is sent after the consumer Vulkan device is recreated;
- after eight warm-up frames, at least 60 *new* frames complete with resource
  samples on every frame;
- every accelerated paint carried the full lease contract;
- no plain `OnPaint` (software) fallback was observed.

The browser process records a baseline and 60 samples after recovery. Its
final FD count must be at most the baseline, and no RSS sample may exceed the
baseline by more than 16 MiB. The startup and shutdown counts are diagnostic.
These measurements cover a short interval in the host process only.

## Standalone Vulkan fixtures

```sh
cargo test -p ioncore-render --locked --features cef-osr-probe cef::probe::tests -- --ignored --test-threads=1 --nocapture
```

These tests use real Vulkan devices, DMA-BUFs and sync files. They supply the
producer counters themselves. Only the CEF host observes Viz's own counters.

## Known follow-ups (not covered by this probe)

- Wayland's Vulkan implementation imports with `VK_QUEUE_FAMILY_FOREIGN_EXT`
  without enabling `VK_EXT_queue_family_foreign`; the probe runs on X11.
- Viz obtains the render node on its native Vulkan initialization path.
  Importing a device queue from ANGLE or the compositor thread can leave
  `drm_device_id_` unset, which prevents lease delivery.
