use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

use crate::RenderError;

const LOST: u8 = 1;
const INVALID: u8 = 2;
const OOM: u8 = 4;

/// Callbacks latch faults atomically instead of blocking or overflowing a UI
/// event queue. A latch belongs to one device generation only.
pub struct Gpu {
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    faults: Arc<AtomicU8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    DeviceLost,
    Invalid,
    OutOfMemory,
}

pub fn native_instance() -> wgpu::Instance {
    let backends = if cfg!(target_os = "windows") {
        wgpu::Backends::DX12
    } else {
        wgpu::Backends::VULKAN
    };
    wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends,
        ..Default::default()
    })
}

impl Gpu {
    /// Run on the GPU worker. Adapter enumeration and driver initialization
    /// can perform blocking native calls even though the API returns futures.
    pub async fn request(
        instance: &wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
    ) -> Result<Self, RenderError> {
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: surface,
            })
            .await?;
        if adapter.get_info().device_type == wgpu::DeviceType::Cpu {
            return Err(RenderError::SoftwareAdapter);
        }
        let descriptor = wgpu::DeviceDescriptor {
            label: Some("ioncore compositor device"),
            ..Default::default()
        };
        #[cfg(target_os = "linux")]
        let (device, queue) = crate::native::linux::open_device(&adapter, &descriptor)?;
        #[cfg(not(target_os = "linux"))]
        let (device, queue) = adapter.request_device(&descriptor).await?;
        let faults = Arc::new(AtomicU8::new(0));
        let lost = Arc::clone(&faults);
        device.set_device_lost_callback(move |reason, message| {
            tracing::error!(?reason, %message, "GPU device lost");
            lost.fetch_or(LOST, Ordering::Release);
        });
        let errors = Arc::clone(&faults);
        device.on_uncaptured_error(Arc::new(move |error| {
            let bit = if matches!(error, wgpu::Error::OutOfMemory { .. }) {
                OOM
            } else {
                INVALID
            };
            tracing::error!(%error, "GPU error");
            errors.fetch_or(bit, Ordering::Release);
        }));
        Ok(Self {
            adapter,
            device,
            queue,
            faults,
        })
    }

    pub fn fault(&self) -> Option<Fault> {
        let bits = self.faults.load(Ordering::Acquire);
        if bits & OOM != 0 {
            Some(Fault::OutOfMemory)
        } else if bits & INVALID != 0 {
            Some(Fault::Invalid)
        } else if bits & LOST != 0 {
            Some(Fault::DeviceLost)
        } else {
            None
        }
    }
}
