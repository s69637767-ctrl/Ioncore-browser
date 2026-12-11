//! Run with `cargo run -p ioncore-render --example gpu_probe`.
//! A headless diagnostic; this process has no native UI event loop.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?;
    let info = runtime.block_on(ioncore_render::worker::probe())?;
    println!(
        "GPU: {} ({:?}, {:?})",
        info.name, info.backend, info.device_type
    );
    println!("wgpu device and compositor shader initialized; CEF import is unavailable.");
    #[cfg(target_os = "linux")]
    runtime.block_on(async {
        let instance = ioncore_render::gpu::native_instance();
        let gpu = ioncore_render::gpu::Gpu::request(&instance, None).await?;
        // SAFETY: diagnostic read of a live device guard; no destruction or
        // native queue access occurs while borrowing the HAL device.
        if let Some(hal) = unsafe { gpu.device.as_hal::<wgpu_hal::api::Vulkan>() } {
            for extension in hal.enabled_device_extensions() {
                if extension
                    .to_bytes()
                    .windows(8)
                    .any(|part| part == b"external")
                    || extension.to_bytes().windows(3).any(|part| part == b"drm")
                    || extension
                        .to_bytes()
                        .windows(7)
                        .any(|part| part == b"foreign")
                {
                    println!("native import extension: {}", extension.to_string_lossy());
                }
            }
        }
        Ok::<(), ioncore_render::RenderError>(())
    })?;
    Ok(())
}
