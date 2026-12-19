use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crate::{
    RenderError,
    compositor::{Compositor, DynamicBuffer, UiAssets, UiScreen, encode_vertices},
    gpu::{self, Fault, Gpu},
    lease::FrameGate,
    native::{CopyReaper, NativeFrame, PendingCopy},
    png,
    recovery::{Action, Extent, Recovery},
};

#[derive(Debug)]
pub enum Command {
    Resize(Extent),
    Redraw,
    Frame(NativeFrame),
    /// Software BGRA frame from CEF OnPaint (CPU paint fallback).
    CpuFrame {
        width: u32,
        height: u32,
        data: std::sync::Arc<[u8]>,
    },
    /// Register a trusted capture session against the advertised device epoch.
    BeginFrameSession {
        session: u64,
        device_epoch: u64,
    },
    /// Stop displaying this session and retire its copies asynchronously.
    /// A disconnect alone never authorizes reclaiming a quarantined lease.
    EndFrameSession {
        session: u64,
        device_epoch: u64,
    },
    /// Replace the shell chrome font atlas; uploaded on the next present.
    UiAssets(Arc<UiAssets>),
    /// Replace the shell chrome frame; `None` shows only the page surface.
    Ui(Option<Arc<UiScreen>>),
    /// Debug diagnostic: exercise real swapchain reconfiguration through the
    /// same policy entry point used by acquisition errors. No driver reset.
    #[cfg(debug_assertions)]
    DiagnoseSurfaceLoss {
        outdated: bool,
    },
    /// Capture the next presented OSR page frame into |path| as PNG.
    CapturePage {
        path: std::path::PathBuf,
    },
}

#[derive(Debug)]
pub enum Event {
    Initialized,
    ImportEpoch {
        device_epoch: u64,
    },
    Recovered {
        generation: u64,
    },
    Presented {
        extent: Extent,
        generation: u64,
    },
    Failed(String),
    Stopped,
    /// Page PNG capture finished; `Ok(path)` on success.
    CaptureDone(Result<String, String>),
}

/// UI endpoint: bounded sends and atomic shutdown, without GPU waits. Resize
/// callers must retry the latest extent after Full; redraws may be coalesced.
pub struct RenderHandle {
    sender: SyncSender<Command>,
    signals: Arc<WorkerSignals>,
}

#[derive(Default)]
struct WorkerSignals {
    stop: AtomicBool,
    import_epoch: AtomicU64,
}

impl RenderHandle {
    /// Zero means import is unavailable. This state remains observable even
    /// when the event queue is full. Register a fresh capture session on change.
    pub fn import_epoch(&self) -> u64 {
        self.signals.import_epoch.load(Ordering::Acquire)
    }
    pub fn try_send(&self, command: Command) -> Result<(), TrySendError<Command>> {
        self.sender.try_send(command)
    }
    /// Cloneable bounded command sender for native callbacks that must not
    /// borrow the event-loop handle.
    pub fn sender(&self) -> SyncSender<Command> {
        self.sender.clone()
    }
    pub fn shutdown(&self) {
        self.signals.stop.store(true, Ordering::Release);
    }
}

impl Drop for RenderHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// `thread` is returned separately so a process supervisor can join it off the
/// UI thread. Dropping the handle requests shutdown even when the queue is full.
pub struct RenderWorker {
    pub handle: RenderHandle,
    pub events: Receiver<Event>,
    pub thread: JoinHandle<()>,
}

impl RenderWorker {
    /// Creating the surface and loading the graphics driver also happen on
    /// the worker. The owned Arc keeps the native window alive through teardown.
    pub fn for_window(window: Arc<winit::window::Window>) -> Result<Self, RenderError> {
        let size = window.inner_size();
        let extent = Extent {
            width: size.width,
            height: size.height,
        };
        Self::start(
            move || {
                let instance = gpu::native_instance();
                let surface = instance.create_surface(Arc::clone(&window))?;
                Ok((instance, surface, Some(window)))
            },
            extent,
        )
    }

    /// `surface` must be created from an owned, live native window target, so
    /// its `'static` lifetime is genuine. Window lifetime is managed by wgpu.
    pub fn spawn(
        instance: wgpu::Instance,
        surface: wgpu::Surface<'static>,
        extent: Extent,
    ) -> Result<Self, RenderError> {
        Self::start(move || Ok((instance, surface, None)), extent)
    }

    fn start(
        create: impl FnOnce() -> Result<
            (
                wgpu::Instance,
                wgpu::Surface<'static>,
                Option<Arc<winit::window::Window>>,
            ),
            RenderError,
        > + Send
        + 'static,
        extent: Extent,
    ) -> Result<Self, RenderError> {
        let (sender, receiver) = mpsc::sync_channel(8);
        let (events, event_receiver) = mpsc::sync_channel(8);
        let signals = Arc::new(WorkerSignals::default());
        let worker_signals = Arc::clone(&signals);
        let thread = std::thread::Builder::new()
            .name("ioncore-gpu".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = events.try_send(Event::Failed(error.to_string()));
                        return;
                    }
                };
                // block_on occurs exclusively on this dedicated worker, never on
                // the OS/CEF event loop or network runtime.
                let result = match create() {
                    Ok((instance, surface, window)) => runtime.block_on(run(
                        instance,
                        surface,
                        window,
                        extent,
                        receiver,
                        &events,
                        &worker_signals,
                    )),
                    Err(error) => Err(error),
                };
                worker_signals.import_epoch.store(0, Ordering::Release);
                if let Err(error) = result {
                    tracing::error!(%error, "render worker stopped");
                    let _ = events.try_send(Event::Failed(error.to_string()));
                }
                let _ = events.try_send(Event::Stopped);
            })?;
        Ok(Self {
            handle: RenderHandle { sender, signals },
            events: event_receiver,
            thread,
        })
    }
}

async fn configure(
    surface: &wgpu::Surface<'_>,
    gpu: &Gpu,
    extent: Extent,
) -> Result<Compositor, RenderError> {
    let capabilities = surface.get_capabilities(&gpu.adapter);
    let format = capabilities
        .formats
        .iter()
        .copied()
        .find(wgpu::TextureFormat::is_srgb)
        .or_else(|| capabilities.formats.first().copied())
        .ok_or(RenderError::IncompatibleSurface)?;
    let alpha_mode = capabilities
        .alpha_modes
        .first()
        .copied()
        .ok_or(RenderError::IncompatibleSurface)?;
    if !capabilities
        .present_modes
        .contains(&wgpu::PresentMode::Fifo)
        || !capabilities
            .usages
            .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        || extent.width > gpu.device.limits().max_texture_dimension_2d
        || extent.height > gpu.device.limits().max_texture_dimension_2d
    {
        return Err(RenderError::IncompatibleSurface);
    }
    let pipeline = Compositor::new(&gpu.device, format).await?;
    let validation = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
    surface.configure(
        &gpu.device,
        &wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: extent.width,
            height: extent.height,
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        },
    );
    if let Some(error) = validation.pop().await {
        return Err(RenderError::Validation(error.to_string()));
    }
    Ok(pipeline)
}

async fn run(
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    window: Option<Arc<winit::window::Window>>,
    extent: Extent,
    commands: Receiver<Command>,
    events: &SyncSender<Event>,
    signals: &WorkerSignals,
) -> Result<(), RenderError> {
    let mut gpu = Gpu::request(&instance, Some(&surface)).await?;
    let mut recovery = Recovery::new(extent);
    let mut compositor: Option<Compositor> = None;
    let mut pending: Vec<PendingCopy> = Vec::with_capacity(3);
    let reaper = CopyReaper::new()?;
    let mut gate = FrameGate::new();
    signals.import_epoch.store(gate.epoch(), Ordering::Release);
    let mut source: Option<wgpu::Texture> = None;
    let mut ui_assets: Option<Arc<UiAssets>> = None;
    let mut ui_scene: Option<Arc<UiScreen>> = None;
    let mut atlas: Option<wgpu::BindGroup> = None;
    let mut solid_buffer: Option<DynamicBuffer> = None;
    let mut text_buffer: Option<DynamicBuffer> = None;
    let mut redraw = true;
    let mut capture: Option<std::path::PathBuf> = None;
    let _ = events.try_send(Event::Initialized);
    let _ = events.try_send(Event::ImportEpoch {
        device_epoch: gate.epoch(),
    });

    while !signals.stop.load(Ordering::Acquire) {
        match commands.recv_timeout(Duration::from_millis(16)) {
            Ok(Command::Resize(extent)) => {
                recovery.resize(extent);
                redraw = true;
            }
            Ok(Command::Redraw) => redraw = true,
            Ok(Command::Frame(frame)) => {
                accept_frame(frame, &gpu, &reaper, &mut gate, &mut pending)
            }
            Ok(Command::CpuFrame {
                width,
                height,
                data,
            }) => {
                upload_cpu_frame(&gpu, width, height, &data, &mut source);
                redraw = true;
            }
            Ok(Command::CapturePage { path }) => {
                capture = Some(path);
                redraw = true;
            }
            Ok(Command::BeginFrameSession {
                session,
                device_epoch,
            }) => {
                let previous = gate.session();
                if gate.register(session, device_epoch) && previous != Some(session) {
                    source = None;
                    pending.clear();
                    redraw = true;
                }
            }
            Ok(Command::EndFrameSession {
                session,
                device_epoch,
            }) => {
                if gate.disconnect(session, device_epoch) {
                    source = None;
                    pending.clear();
                    redraw = true;
                }
            }
            Ok(Command::UiAssets(assets)) => {
                ui_assets = Some(assets);
                atlas = None;
                redraw = true;
            }
            Ok(Command::Ui(scene)) => {
                ui_scene = scene;
                redraw = true;
            }
            #[cfg(debug_assertions)]
            Ok(Command::DiagnoseSurfaceLoss { outdated }) => {
                recovery.surface_error(&if outdated {
                    wgpu::SurfaceError::Outdated
                } else {
                    wgpu::SurfaceError::Lost
                });
                redraw = true;
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        // Drain at most the bounded queue; a producer cannot monopolize this
        // worker by continuously refilling an unbounded drain loop.
        for _ in 0..8 {
            match commands.try_recv() {
                Ok(Command::Resize(extent)) => {
                    recovery.resize(extent);
                    redraw = true;
                }
                Ok(Command::Redraw) => redraw = true,
                Ok(Command::Frame(frame)) => {
                    accept_frame(frame, &gpu, &reaper, &mut gate, &mut pending)
                }
                Ok(Command::CpuFrame {
                    width,
                    height,
                    data,
                }) => {
                    upload_cpu_frame(&gpu, width, height, &data, &mut source);
                    redraw = true;
                }
                Ok(Command::CapturePage { path }) => {
                    capture = Some(path);
                    redraw = true;
                }
                Ok(Command::BeginFrameSession {
                    session,
                    device_epoch,
                }) => {
                    let previous = gate.session();
                    if gate.register(session, device_epoch) && previous != Some(session) {
                        source = None;
                        pending.clear();
                        redraw = true;
                    }
                }
                Ok(Command::EndFrameSession {
                    session,
                    device_epoch,
                }) => {
                    if gate.disconnect(session, device_epoch) {
                        source = None;
                        pending.clear();
                        redraw = true;
                    }
                }
                Ok(Command::UiAssets(assets)) => {
                    ui_assets = Some(assets);
                    atlas = None;
                    redraw = true;
                }
                Ok(Command::Ui(scene)) => {
                    ui_scene = scene;
                    redraw = true;
                }
                #[cfg(debug_assertions)]
                Ok(Command::DiagnoseSurfaceLoss { outdated }) => {
                    recovery.surface_error(&if outdated {
                        wgpu::SurfaceError::Outdated
                    } else {
                        wgpu::SurfaceError::Lost
                    });
                    redraw = true;
                }
                Err(_) => break,
            }
        }
        let _ = gpu.device.poll(wgpu::PollType::Poll);
        // Completion/release does not depend on a configured surface. A hidden
        // or zero-extent window must not pin a finished Chromium capture slot.
        {
            let mut index = 0;
            while index < pending.len() {
                let key = pending[index].key();
                match pending[index].poll() {
                    Ok(Some(texture)) => {
                        if gate.display(key) {
                            source = Some(texture);
                        }
                        pending.remove(index);
                        redraw = true;
                    }
                    Ok(None) => index += 1,
                    Err(error) => {
                        tracing::error!(%error, "native copy failed; frame quarantined");
                        pending.remove(index);
                    }
                }
            }
        }
        match gpu.fault() {
            Some(Fault::OutOfMemory) => {
                return Err(RenderError::Validation("GPU allocation exhausted".into()));
            }
            Some(Fault::Invalid) => {
                return Err(RenderError::Validation(
                    "uncaptured GPU validation/internal error".into(),
                ));
            }
            Some(Fault::DeviceLost) => {
                recovery.device_lost();
                compositor = None;
                atlas = None;
                solid_buffer = None;
                text_buffer = None;
                source = None;
                pending.clear();
                gate.invalidate();
                signals.import_epoch.store(0, Ordering::Release);
            }
            None => {}
        }
        match recovery.action(Instant::now()) {
            Action::Stop => return Err(RenderError::RecoveryExhausted),
            Action::RecreateDevice => {
                compositor = None;
                atlas = None;
                solid_buffer = None;
                text_buffer = None;
                source = None;
                pending.clear();
                gate.invalidate();
                signals.import_epoch.store(0, Ordering::Release);
                match Gpu::request(&instance, Some(&surface)).await {
                    Ok(replacement) => {
                        gpu = replacement;
                        let epoch = gate
                            .replace_device()
                            .ok_or_else(|| RenderError::Native("device epoch exhausted".into()))?;
                        signals.import_epoch.store(epoch, Ordering::Release);
                        let _ = events.try_send(Event::ImportEpoch {
                            device_epoch: epoch,
                        });
                        // Do not reset the failure budget until a frame is
                        // presented by the replacement device.
                        match configure(&surface, &gpu, recovery.extent()).await {
                            Ok(pipeline) => {
                                compositor = Some(pipeline);
                                recovery.recovered();
                                redraw = true;
                            }
                            Err(error) => {
                                tracing::warn!(%error, "GPU reconfiguration failed");
                                recovery.retry(Instant::now());
                                continue;
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "GPU recreation failed");
                        recovery.retry(Instant::now());
                        continue;
                    }
                }
                let _ = events.try_send(Event::Recovered {
                    generation: recovery.generation(),
                });
            }
            Action::Reconfigure => {
                compositor = None;
                atlas = None;
                match configure(&surface, &gpu, recovery.extent()).await {
                    Ok(pipeline) => {
                        compositor = Some(pipeline);
                        recovery.recovered();
                        redraw = true;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "surface recovery failed");
                        recovery.retry(Instant::now());
                        continue;
                    }
                }
                let _ = events.try_send(Event::Recovered {
                    generation: recovery.generation(),
                });
            }
            Action::Skip => {}
        }
        if !recovery.can_present(Instant::now()) || !redraw {
            continue;
        }
        let frame = match surface.get_current_texture() {
            Ok(frame) => frame,
            Err(error) => {
                recovery.surface_error(&error);
                if error != wgpu::SurfaceError::Timeout {
                    recovery.retry(Instant::now());
                }
                continue;
            }
        };
        if let Some(compositor) = compositor.as_ref() {
            let view = frame.texture.create_view(&Default::default());
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("ioncore frame"),
                });
            let binding = source.as_ref().map(|texture| {
                compositor.bind_source(&gpu.device, &texture.create_view(&Default::default()))
            });
            let mut solid_count = 0u32;
            let mut text_count = 0u32;
            let page = if let Some(scene) = ui_scene.as_deref() {
                if !scene.solids.is_empty() {
                    let bytes = encode_vertices(&scene.solids);
                    DynamicBuffer::upload(
                        &mut solid_buffer,
                        &gpu.device,
                        &gpu.queue,
                        "ui solids",
                        &bytes,
                    );
                    solid_count = scene.solids.len() as u32;
                }
                if !scene.texts.is_empty() && ui_assets.is_some() {
                    let bytes = encode_vertices(&scene.texts);
                    DynamicBuffer::upload(
                        &mut text_buffer,
                        &gpu.device,
                        &gpu.queue,
                        "ui text",
                        &bytes,
                    );
                    text_count = scene.texts.len() as u32;
                }
                scene.page
            } else {
                [-1.0, -1.0, 1.0, 1.0]
            };
            if let Some(assets) = ui_assets.as_ref()
                && atlas.is_none()
            {
                atlas = Some(compositor.bind_atlas(&gpu.device, &gpu.queue, assets));
            }
            compositor.write_page_rect(&gpu.queue, page);
            let solids = match (&solid_buffer, solid_count > 0) {
                (Some(buffer), true) => Some((buffer.buffer(), solid_count)),
                _ => None,
            };
            let texts = match (&text_buffer, &atlas, text_count > 0) {
                (Some(buffer), Some(atlas), true) => Some((buffer.buffer(), text_count, atlas)),
                _ => None,
            };
            compositor.encode_scene(&mut encoder, &view, binding.as_ref(), solids, texts);
            let mut capture_copy: Option<(wgpu::Buffer, wgpu::Extent3d)> = None;
            if let (Some(_), Some(texture)) = (capture.as_ref(), source.as_ref()) {
                let size = texture.size();
                if size.width > 0 && size.height > 0 {
                    let bytes_per_row = (size.width * 4).div_ceil(256) * 256;
                    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                        size: u64::from(bytes_per_row) * u64::from(size.height),
                        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                        label: Some("page capture"),
                    });
                    encoder.copy_texture_to_buffer(
                        texture.as_image_copy(),
                        wgpu::TexelCopyBufferInfo {
                            buffer: &buffer,
                            layout: wgpu::TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(bytes_per_row),
                                rows_per_image: Some(size.height),
                            },
                        },
                        size,
                    );
                    capture_copy = Some((buffer, size));
                }
            }
            gpu.queue.submit([encoder.finish()]);
            if let Some((buffer, size)) = capture_copy {
                let path = capture.take().unwrap_or_default();
                let result = readback_capture(&gpu, &buffer, size)
                    .and_then(|bgra| {
                        png::encode_rgb8(size.width, size.height, &png::bgra_to_rgb8(&bgra))
                    })
                    .and_then(|bytes| {
                        std::fs::write(&path, bytes)
                            .map_err(|error| format!("write {}: {error}", path.display()))
                    })
                    .map(|_| path.display().to_string());
                let _ = events.try_send(Event::CaptureDone(result));
            }
            let suboptimal = frame.suboptimal;
            if let Some(window) = window.as_ref() {
                window.pre_present_notify();
            }
            frame.present();
            recovery.presented();
            let _ = events.try_send(Event::Presented {
                extent: recovery.extent(),
                generation: recovery.generation(),
            });
            redraw = false;
            if suboptimal {
                recovery.surface_error(&wgpu::SurfaceError::Outdated);
            }
        }
    }
    Ok(())
}

/// Uploads a software BGRA frame as the displayed page texture.
fn upload_cpu_frame(
    gpu: &Gpu,
    width: u32,
    height: u32,
    data: &[u8],
    source: &mut Option<wgpu::Texture>,
) {
    let expected = usize::try_from(u64::from(width) * u64::from(height))
        .ok()
        .and_then(|pixels| pixels.checked_mul(4));
    let Some(expected) = expected else { return };
    if data.len() < expected {
        return;
    }
    // wgpu requires 256-byte alignment for the copy pitch.
    let row_bytes = usize::try_from(width).map_or(0, |width| width * 4);
    let aligned_pitch = row_bytes.div_ceil(256) * 256;
    let height_usize = usize::try_from(height).unwrap_or(0);
    let upload: std::borrow::Cow<'_, [u8]> = if aligned_pitch == row_bytes {
        std::borrow::Cow::Borrowed(data)
    } else {
        let mut padded = vec![0u8; aligned_pitch * height_usize];
        for row in 0..height_usize {
            let from = row * row_bytes;
            let to = row * aligned_pitch;
            padded[to..to + row_bytes].copy_from_slice(&data[from..from + row_bytes]);
        }
        std::borrow::Cow::Owned(padded)
    };
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        label: Some("cpu paint frame"),
    });
    gpu.queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &upload,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(u32::try_from(aligned_pitch).unwrap_or(0)),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    *source = Some(texture);
}

fn accept_frame(
    frame: NativeFrame,
    gpu: &Gpu,
    reaper: &CopyReaper,
    gate: &mut FrameGate,
    pending: &mut Vec<PendingCopy>,
) {
    if pending.len() >= 3 || !gate.accept(frame.key()) {
        return;
    } // Unsubmitted lease drops as Unused.
    match reaper.import(frame, gpu) {
        Ok(Some(copy)) => pending.push(copy),
        Ok(None) => {}
        Err(error) => tracing::error!(%error, "native frame import rejected"),
    }
}

/// Headless initialization for real-driver diagnostics, on a non-UI thread.
/// This checks wgpu device/pipeline creation, not CEF texture import.
pub async fn probe() -> Result<wgpu::AdapterInfo, RenderError> {
    let instance = gpu::native_instance();
    let gpu = Gpu::request(&instance, None).await?;
    let _pipeline = Compositor::new(&gpu.device, wgpu::TextureFormat::Bgra8UnormSrgb).await?;
    Ok(gpu.adapter.get_info())
}

/// Maps the capture buffer and returns tightly packed BGRA8 pixels.
fn readback_capture(
    gpu: &Gpu,
    buffer: &wgpu::Buffer,
    size: wgpu::Extent3d,
) -> Result<Vec<u8>, String> {
    let bytes_per_row = (size.width * 4).div_ceil(256) * 256;
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |result| {
        if let Err(error) = result {
            tracing::warn!(%error, "capture map failed");
        }
    });
    if let Err(error) = gpu.device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: Some(Duration::from_secs(5)),
    }) {
        return Err(format!("capture poll failed: {error}"));
    }
    let view = slice.get_mapped_range();
    let mut out = Vec::with_capacity(size.width as usize * size.height as usize * 4);
    for row in 0..size.height as usize {
        let start = row * bytes_per_row as usize;
        out.extend_from_slice(&view[start..start + size.width as usize * 4]);
    }
    drop(view);
    buffer.unmap();
    Ok(out)
}
