use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crate::{
    RenderError,
    compositor::Compositor,
    gpu::{self, Fault, Gpu},
    recovery::{Action, Extent, Recovery},
};

#[derive(Debug)]
pub enum Command {
    Resize(Extent),
    Redraw,
}

#[derive(Debug)]
pub enum Event {
    Initialized,
    Recovered { generation: u64 },
    Failed(String),
    Stopped,
}

/// UI endpoint: bounded sends and atomic shutdown, without GPU waits. Resize
/// callers must retry the latest extent after Full; redraws may be coalesced.
pub struct RenderHandle {
    sender: SyncSender<Command>,
    stop: Arc<AtomicBool>,
}

impl RenderHandle {
    pub fn try_send(&self, command: Command) -> Result<(), TrySendError<Command>> {
        self.sender.try_send(command)
    }
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Release);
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
    /// `surface` must be created from an owned, live native window target, so
    /// its `'static` lifetime is genuine. Window lifetime is managed by wgpu.
    pub fn spawn(
        instance: wgpu::Instance,
        surface: wgpu::Surface<'static>,
        extent: Extent,
    ) -> Result<Self, RenderError> {
        let (sender, receiver) = mpsc::sync_channel(8);
        let (events, event_receiver) = mpsc::sync_channel(8);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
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
                let result = runtime.block_on(run(
                    instance,
                    surface,
                    extent,
                    receiver,
                    &events,
                    &worker_stop,
                ));
                if let Err(error) = result {
                    tracing::error!(%error, "render worker stopped");
                    let _ = events.try_send(Event::Failed(error.to_string()));
                }
                let _ = events.try_send(Event::Stopped);
            })?;
        Ok(Self {
            handle: RenderHandle { sender, stop },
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
    extent: Extent,
    commands: Receiver<Command>,
    events: &SyncSender<Event>,
    stop: &AtomicBool,
) -> Result<(), RenderError> {
    let mut gpu = Gpu::request(&instance, Some(&surface)).await?;
    let mut recovery = Recovery::new(extent);
    let mut compositor = None;
    let mut redraw = true;
    let _ = events.try_send(Event::Initialized);

    while !stop.load(Ordering::Acquire) {
        match commands.recv_timeout(Duration::from_millis(16)) {
            Ok(Command::Resize(extent)) => {
                recovery.resize(extent);
                redraw = true;
            }
            Ok(Command::Redraw) => redraw = true,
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
                Err(_) => break,
            }
        }
        let _ = gpu.device.poll(wgpu::PollType::Poll);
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
            }
            None => {}
        }
        match recovery.action(Instant::now()) {
            Action::Stop => return Err(RenderError::RecoveryExhausted),
            Action::RecreateDevice => {
                compositor = None;
                match Gpu::request(&instance, Some(&surface)).await {
                    Ok(replacement) => {
                        gpu = replacement;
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
            // Content bindings are intentionally absent until native CEF frame
            // leases and their GPU synchronization have been implemented.
            compositor.encode(&mut encoder, &view, None);
            gpu.queue.submit([encoder.finish()]);
            let suboptimal = frame.suboptimal;
            frame.present();
            recovery.presented();
            redraw = false;
            if suboptimal {
                recovery.surface_error(&wgpu::SurfaceError::Outdated);
            }
        }
    }
    Ok(())
}

/// Headless initialization for real-driver diagnostics, on a non-UI thread.
/// This checks wgpu device/pipeline creation, not CEF texture import.
pub async fn probe() -> Result<wgpu::AdapterInfo, RenderError> {
    let instance = gpu::native_instance();
    let gpu = Gpu::request(&instance, None).await?;
    let _pipeline = Compositor::new(&gpu.device, wgpu::TextureFormat::Bgra8UnormSrgb).await?;
    Ok(gpu.adapter.get_info())
}
