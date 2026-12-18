//! Native rendering boundary. CPU pixel uploads are deliberately not provided.
//!
//! The worker owns device initialization, swapchain acquisition and presentation.
//! UI callers only use `try_send`; they must never join the worker on the UI
//! thread. CEF import remains unavailable until producer frame leases exist.

#[cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    any(test, feature = "cef-osr-probe", feature = "cef-shell")
))]
mod cef;
#[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "cef-shell"))]
pub use cef::{PaintInfo, ShellConsumer};
pub mod compositor;
pub mod gpu;
pub mod lease;
pub mod native;
pub mod png;
pub mod recovery;
pub mod worker;

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("native texture interoperability: {0}")]
    Native(String),
    #[error("native surface creation failed: {0}")]
    Surface(#[from] wgpu::CreateSurfaceError),
    #[error("no supported hardware adapter: {0}")]
    Adapter(#[from] wgpu::RequestAdapterError),
    #[error("device initialization failed: {0}")]
    Device(#[from] wgpu::RequestDeviceError),
    #[error("software GPU adapters are disabled")]
    SoftwareAdapter,
    #[error("surface has no compatible render format or presentation mode")]
    IncompatibleSurface,
    #[error("GPU validation failed: {0}")]
    Validation(String),
    #[error("render worker failed: {0}")]
    Worker(#[from] std::io::Error),
    #[error("GPU device is no longer usable")]
    DeviceLost,
    #[error("GPU recovery retry budget exhausted")]
    RecoveryExhausted,
    #[error(
        "CEF frame lease protocol is unavailable; importing callback handles asynchronously is unsafe"
    )]
    CefLeaseUnavailable,
}

/// This gate must succeed before creating content browsers. A dup of a CEF FD
/// or HANDLE cannot make upstream callback buffers safe for asynchronous use.
pub fn require_cef_frame_leases() -> Result<(), RenderError> {
    Err(RenderError::CefLeaseUnavailable)
}
