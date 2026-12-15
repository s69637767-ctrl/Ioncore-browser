use std::{
    sync::{Arc, mpsc::TrySendError},
    time::{Duration, Instant},
};

use ioncore::Profile;
use ioncore_render::{
    recovery::Extent,
    worker::{Command, Event, RenderWorker},
};
use winit::{
    application::ApplicationHandler,
    dpi::PhysicalSize,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::{Window, WindowId},
};

pub fn run(
    profile: &Profile,
    smoke: bool,
    force_x11: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if smoke && !cfg!(debug_assertions) {
        return Err("--surface-smoke requires a debug build for fault injection".into());
    }
    let mut builder = EventLoop::builder();
    #[cfg(target_os = "linux")]
    if force_x11 {
        use winit::platform::x11::EventLoopBuilderExtX11;
        builder.with_x11();
    }
    #[cfg(not(target_os = "linux"))]
    let _ = force_x11;
    let event_loop = builder.build()?;
    let mut app = App {
        profile,
        window: None,
        worker: None,
        pending_extent: None,
        error: None,
        smoke,
        smoke_step: 0,
        smoke_generation: 0,
        deadline: Instant::now() + Duration::from_secs(20),
        restore_at: None,
    };
    event_loop.run_app(&mut app)?;
    // The native event loop is finished; no event handlers or CEF callbacks
    // are blocked by teardown. A supervisor thread owns the GPU worker join.
    if let Some(worker) = app.worker.take() {
        worker.handle.shutdown();
        let reaper = std::thread::Builder::new()
            .name("ioncore-gpu-reaper".into())
            .spawn(move || {
                if worker.thread.join().is_err() {
                    tracing::error!("GPU worker panicked during teardown");
                }
            })?;
        // EventLoop::run_app already returned: there is no live UI to block.
        // Wait for the supervisor before process exit so driver resources are
        // released in order, rather than abandoning a detached cleanup thread.
        reaper.join().map_err(|_| "GPU supervisor panicked")?;
    }
    if let Some(error) = app.error {
        return Err(error.into());
    }
    Ok(())
}

struct App<'a> {
    profile: &'a Profile,
    window: Option<Arc<Window>>,
    worker: Option<RenderWorker>,
    pending_extent: Option<Extent>,
    error: Option<String>,
    smoke: bool,
    smoke_step: u8,
    smoke_generation: u64,
    deadline: Instant,
    restore_at: Option<Instant>,
}

impl App<'_> {
    fn fail(&mut self, event_loop: &ActiveEventLoop, message: String) {
        tracing::error!(%message, "native window failed");
        self.error = Some(message);
        if let Some(worker) = &self.worker {
            worker.handle.shutdown();
        }
        event_loop.exit();
    }

    fn presented(&mut self, event_loop: &ActiveEventLoop, extent: Extent, generation: u64) {
        tracing::info!(?extent, generation, "native frame presented");
        if !self.smoke {
            return;
        }
        let Some(window) = &self.window else {
            return;
        };
        match self.smoke_step {
            0 => {
                self.smoke_step = 1;
                // Wayland can apply a size synchronously without sending a
                // Resized event. Feed that returned size to the worker too.
                if let Some(size) = window.request_inner_size(PhysicalSize::new(960, 640)) {
                    self.pending_extent = Some(Extent {
                        width: size.width,
                        height: size.height,
                    });
                }
            }
            1 if extent
                == (Extent {
                    width: 960,
                    height: 640,
                }) =>
            {
                self.smoke_step = 2;
                self.smoke_generation = generation;
                self.pending_extent = Some(Extent {
                    width: 0,
                    height: 0,
                });
                self.restore_at = Some(Instant::now() + Duration::from_millis(300));
            }
            3 if generation > self.smoke_generation => {
                self.smoke_step = 4;
                self.smoke_generation = generation;
                #[cfg(debug_assertions)]
                if let Some(worker) = &self.worker
                    && worker
                        .handle
                        .try_send(Command::DiagnoseSurfaceLoss { outdated: false })
                        .is_err()
                {
                    self.fail(event_loop, "Lost diagnostic command was rejected".into());
                }
                #[cfg(not(debug_assertions))]
                event_loop.exit();
            }
            #[cfg(debug_assertions)]
            4 if generation > self.smoke_generation => {
                self.smoke_step = 5;
                self.smoke_generation = generation;
                if let Some(worker) = &self.worker
                    && worker
                        .handle
                        .try_send(Command::DiagnoseSurfaceLoss { outdated: true })
                        .is_err()
                {
                    self.fail(
                        event_loop,
                        "Outdated diagnostic command was rejected".into(),
                    );
                }
            }
            #[cfg(debug_assertions)]
            5 if generation > self.smoke_generation => {
                self.smoke_step = 6;
                println!(
                    "Native surface smoke passed: present, resize, zero-extent suspend/restore, injected Lost/Outdated recovery, generation {generation}."
                );
                event_loop.exit();
            }
            _ => {}
        }
    }
}

impl ApplicationHandler for App<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let title = if self.profile.is_private() {
            "Ioncore — private"
        } else {
            "Ioncore — native renderer"
        };
        let window = match event_loop.create_window(
            Window::default_attributes()
                .with_title(title)
                .with_inner_size(PhysicalSize::new(1280, 800)),
        ) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                self.fail(event_loop, error.to_string());
                return;
            }
        };
        match RenderWorker::for_window(Arc::clone(&window)) {
            Ok(worker) => {
                self.worker = Some(worker);
                self.window = Some(window);
            }
            Err(error) => self.fail(event_loop, error.to_string()),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.window.as_ref().is_none_or(|window| window.id() != id) {
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                if let Some(worker) = &self.worker {
                    worker.handle.shutdown();
                }
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                self.pending_extent = Some(Extent {
                    width: size.width,
                    height: size.height,
                })
            }
            WindowEvent::RedrawRequested => {
                if let Some(worker) = &self.worker {
                    // Redraws may be coalesced. Resize is retried separately.
                    let _ = worker.handle.try_send(Command::Redraw);
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if self.smoke && now >= self.deadline {
            self.fail(event_loop, "native surface smoke timed out".into());
            return;
        }
        if self.restore_at.is_some_and(|deadline| now >= deadline) {
            self.restore_at = None;
            self.smoke_step = 3;
            if let Some(window) = &self.window {
                let size = window.inner_size();
                self.pending_extent = Some(Extent {
                    width: size.width,
                    height: size.height,
                });
                window.request_redraw();
            }
        }
        if let (Some(worker), Some(extent)) = (&self.worker, self.pending_extent) {
            match worker.handle.try_send(Command::Resize(extent)) {
                Ok(()) => self.pending_extent = None,
                Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Disconnected(_)) => {
                    self.fail(event_loop, "GPU worker disconnected".into());
                    return;
                }
            }
        }
        for _ in 0..8 {
            let event = self
                .worker
                .as_ref()
                .and_then(|worker| worker.events.try_recv().ok());
            match event {
                Some(Event::Presented { extent, generation }) => {
                    self.presented(event_loop, extent, generation)
                }
                Some(Event::Failed(error)) => {
                    self.fail(event_loop, error);
                    return;
                }
                Some(Event::Stopped) => {
                    self.fail(event_loop, "GPU worker stopped".into());
                    return;
                }
                Some(Event::Initialized | Event::Recovered { .. } | Event::ImportEpoch { .. }) => {}
                None => break,
            }
        }
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.thread.is_finished())
        {
            self.fail(event_loop, "GPU worker terminated".into());
            return;
        }
        // This sets a native event-loop deadline; it does not sleep or block
        // input handlers. GPU events and pending resize are serviced at 60 Hz.
        event_loop.set_control_flow(ControlFlow::WaitUntil(now + Duration::from_millis(16)));
    }
}
