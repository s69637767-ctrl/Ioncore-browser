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
    Ok(())
}
