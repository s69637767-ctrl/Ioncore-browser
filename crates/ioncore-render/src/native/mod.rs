//! Native external-memory boundary. Constructors are unsafe because only a
//! trusted, patched CEF producer can establish buffer retention, GPU identity
//! and initial layout/state. A raw handle from OnAcceleratedPaint is insufficient.

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "linux")]
pub use linux::DmaBufFrame as NativeFrame;
#[cfg(target_os = "windows")]
pub use windows::DxgiFrame as NativeFrame;

#[cfg(target_os = "linux")]
use linux::PendingCopy as NativeCopy;
#[cfg(target_os = "windows")]
use windows::PendingCopy as NativeCopy;

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc::{self, RecvTimeoutError, SyncSender},
};

use crate::{RenderError, gpu::Gpu};

/// One queue spans device generations. Slots include both active imports and
/// cancelled work retained by the reaper, so an unsignalled producer fence
/// cannot cause unbounded allocation or prevent the submission worker exiting.
pub(crate) struct CopyReaper {
    sender: SyncSender<RetiredCopy>,
    slots: Arc<AtomicUsize>,
}

const MAX_COPIES: usize = 3;

impl CopyReaper {
    #[cfg(all(
        target_os = "linux",
        any(test, all(target_arch = "x86_64", feature = "cef-osr-probe"))
    ))]
    pub(crate) fn outstanding(&self) -> usize {
        self.slots.load(Ordering::Acquire)
    }
    pub(crate) fn new() -> Result<Self, RenderError> {
        let (sender, receiver) = mpsc::sync_channel::<RetiredCopy>(MAX_COPIES);
        std::thread::Builder::new()
            .name("ioncore-native-reaper".into())
            .spawn(move || {
                let mut retired: Vec<RetiredCopy> = Vec::with_capacity(MAX_COPIES);
                let mut disconnected = false;
                loop {
                    if !disconnected {
                        match receiver.recv_timeout(std::time::Duration::from_millis(4)) {
                            Ok(copy) => retired.push(copy),
                            Err(RecvTimeoutError::Disconnected) => disconnected = true,
                            Err(RecvTimeoutError::Timeout) => {}
                        }
                    } else if retired.is_empty() {
                        break;
                    } else {
                        // No UI or submission worker waits for GPU. Poll each
                        // retained fence, including frames behind a stalled one.
                        std::thread::park_timeout(std::time::Duration::from_millis(4));
                    }
                    let mut index = 0;
                    while index < retired.len() {
                        if retired[index].copy.retire() {
                            retired.swap_remove(index);
                        } else {
                            index += 1;
                        }
                    }
                }
            })?;
        Ok(Self {
            sender,
            slots: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub(crate) fn import(
        &self,
        frame: NativeFrame,
        gpu: &Gpu,
    ) -> Result<Option<PendingCopy>, RenderError> {
        if self
            .slots
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_COPIES).then(|| count + 1)
            })
            .is_err()
        {
            return Ok(None);
        }
        let slot = CopySlot(Arc::clone(&self.slots));
        let key = frame.key();
        let copy = frame.import(gpu)?;
        Ok(Some(PendingCopy {
            retired: Some(RetiredCopy { copy, _slot: slot }),
            key,
            sender: self.sender.clone(),
        }))
    }
}

struct CopySlot(Arc<AtomicUsize>);
impl Drop for CopySlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct RetiredCopy {
    copy: NativeCopy,
    _slot: CopySlot,
}

pub(crate) struct PendingCopy {
    retired: Option<RetiredCopy>,
    key: crate::lease::FrameKey,
    sender: SyncSender<RetiredCopy>,
}

impl PendingCopy {
    pub(crate) fn key(&self) -> crate::lease::FrameKey {
        self.key
    }
    pub(crate) fn poll(&mut self) -> Result<Option<wgpu::Texture>, RenderError> {
        let Some(retired) = &mut self.retired else {
            return Ok(None);
        };
        let texture = retired.copy.poll()?;
        if texture.is_some() {
            self.retired = None;
        }
        Ok(texture)
    }
}

impl Drop for PendingCopy {
    fn drop(&mut self) {
        if let Some(retired) = self.retired.take()
            && let Err(error) = self.sender.try_send(retired)
        {
            // At most MAX_COPIES slots exist, and channel capacity equals that
            // bound. Full cannot occur. On a reaper panic keep GPU resources
            // alive and capacity reserved until process exit; never destroy
            // unproven in-flight resources on this error path.
            tracing::error!("native cleanup unavailable; resources quarantined until process exit");
            let (mpsc::TrySendError::Full(retired) | mpsc::TrySendError::Disconnected(retired)) =
                error;
            std::mem::forget(retired);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Bgra8,
    Rgba8,
}

impl PixelFormat {
    pub fn texture_format(self) -> wgpu::TextureFormat {
        match self {
            Self::Bgra8 => wgpu::TextureFormat::Bgra8UnormSrgb,
            Self::Rgba8 => wgpu::TextureFormat::Rgba8UnormSrgb,
        }
    }
}

/// Allocate and initialize a browser-owned destination entirely on the GPU.
/// A real render-pass clear informs wgpu's initialization tracking; explicit
/// COPY_DST transition informs its layout tracker before native GPU commands.
pub(crate) fn copy_destination(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    extent: crate::recovery::Extent,
    format: PixelFormat,
) -> wgpu::Texture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("owned zero-CPU-copy page"),
        size: wgpu::Extent3d {
            width: extent.width,
            height: extent.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: format.texture_format(),
        usage: wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("initialize native copy destination"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }
    encoder.transition_resources(
        std::iter::empty(),
        [wgpu::TextureTransition {
            texture: &texture,
            selector: None,
            state: wgpu::TextureUses::COPY_DST,
        }]
        .into_iter(),
    );
    queue.submit([encoder.finish()]);
    texture
}
