use std::{
    sync::{Arc, mpsc::TrySendError},
    time::{Duration, Instant},
};

#[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
use std::path::PathBuf;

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

#[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
use ioncore::shell::{browser::Shell, cef};
#[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
use winit::event_loop::EventLoopProxy;
#[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
use winit::window::Fullscreen;

#[cfg(not(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64")))]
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
    let mut app = App::new_plain(profile.is_private(), smoke);
    let loop_result = event_loop.run_app(&mut app);
    teardown_worker(&mut app)?;
    loop_result?;
    if let Some(error) = app.error {
        return Err(error.into());
    }
    Ok(())
}

#[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
fn cef_cache_path(private: bool) -> PathBuf {
    if private {
        return std::env::temp_dir().join(format!("ioncore-cef-private-{}", std::process::id()));
    }
    if let Some(path) = std::env::var_os("IONCORE_CEF_CACHE")
        && !path.is_empty()
    {
        return PathBuf::from(path);
    }
    if let Some(base) = std::env::var_os("XDG_CACHE_HOME") {
        let base = PathBuf::from(base);
        if base.is_absolute() {
            return base.join("ioncore/cef");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        if home.is_absolute() {
            return home.join(".cache/ioncore/cef");
        }
    }
    std::env::temp_dir().join(format!("ioncore-cef-{}", std::process::id()))
}

#[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
pub fn run(
    profile: Profile,
    smoke: bool,
    browser_smoke: Option<String>,
    force_x11: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if smoke && !cfg!(debug_assertions) {
        return Err("--surface-smoke requires a debug build for fault injection".into());
    }
    let private = profile.is_private();
    let browser_smoke_enabled = browser_smoke.is_some();
    let mut shell = Shell::new(profile, browser_smoke.as_deref()).map_err(std::io::Error::other)?;

    if browser_smoke_enabled && !shell.is_private() {
        tracing::debug!("browser smoke uses persistent profile");
    }
    let cache = cef_cache_path(shell.is_private());
    if let Err(error) = std::fs::create_dir_all(&cache) {
        let _ = shell.shutdown();
        return Err(error.into());
    }
    let log = cache.join("cef.log");
    if !ioncore_net::install_doh_hook() {
        let _ = shell.shutdown();
        return Err("installing the Rust DoH hook into Chromium net failed".into());
    }
    let subprocess = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            let _ = shell.shutdown();
            return Err(error.into());
        }
    };
    if !cef::initialize(&subprocess, &cache, &log) {
        let _ = shell.shutdown();
        return Err("CEF initialization failed".into());
    }

    let _ = force_x11;
    let mut builder = EventLoop::builder();
    {
        use winit::platform::x11::EventLoopBuilderExtX11;
        builder.with_x11();
    }
    let event_loop = match builder.build() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            cef::shutdown();
            cef::detach();
            let _ = shell.shutdown();
            return Err(error.into());
        }
    };
    let proxy = event_loop.create_proxy();
    let mut app = App::new_cef(shell, proxy, private, smoke, browser_smoke_enabled);
    let loop_result = event_loop.run_app(&mut app);
    cef::shutdown();
    cef::detach();
    if let Some(mut shell) = app.shell.take()
        && let Err(error) = shell.shutdown()
        && app.error.is_none()
    {
        app.error = Some(error);
    }
    teardown_worker(&mut app)?;
    loop_result?;
    if let Some(error) = app.error {
        return Err(error.into());
    }
    Ok(())
}

fn teardown_worker(app: &mut App) -> Result<(), Box<dyn std::error::Error>> {
    // A supervisor thread owns the GPU worker join; the UI thread never joins
    // it while native event handlers or CEF callbacks are live.
    if let Some(worker) = app.worker.take() {
        worker.handle.shutdown();
        let reaper = std::thread::Builder::new()
            .name("ioncore-gpu-reaper".into())
            .spawn(move || {
                if worker.thread.join().is_err() {
                    tracing::error!("GPU worker panicked during teardown");
                }
            })?;
        reaper.join().map_err(|_| "GPU supervisor panicked")?;
    }
    Ok(())
}

struct App {
    private: bool,
    window: Option<Arc<Window>>,
    worker: Option<RenderWorker>,
    pending_extent: Option<Extent>,
    error: Option<String>,
    smoke: bool,
    smoke_step: u8,
    smoke_generation: u64,
    deadline: Instant,
    restore_at: Option<Instant>,
    #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
    shell: Option<Shell>,
    #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
    proxy: Option<EventLoopProxy<()>>,
    #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
    closing: bool,
    #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
    close_deadline: Option<Instant>,
    #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
    browser_deadline: Option<Instant>,
}

impl App {
    #[cfg(not(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64")))]
    fn new_plain(private: bool, smoke: bool) -> Self {
        let now = Instant::now();
        Self {
            private,
            window: None,
            worker: None,
            pending_extent: None,
            error: None,
            smoke,
            smoke_step: 0,
            smoke_generation: 0,
            deadline: now + Duration::from_secs(20),
            restore_at: None,
        }
    }

    #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
    fn new_cef(
        shell: Shell,
        proxy: EventLoopProxy<()>,
        private: bool,
        smoke: bool,
        browser_smoke: bool,
    ) -> Self {
        let now = Instant::now();
        Self {
            private,
            window: None,
            worker: None,
            pending_extent: None,
            error: None,
            smoke,
            smoke_step: 0,
            smoke_generation: 0,
            deadline: now + Duration::from_secs(20),
            restore_at: None,
            shell: Some(shell),
            proxy: Some(proxy),
            closing: false,
            close_deadline: None,
            browser_deadline: browser_smoke.then(|| now + Duration::from_secs(60)),
        }
    }

    fn begin_close(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
        {
            if self.closing {
                return;
            }
            if let Some(worker) = &self.worker {
                worker.handle.shutdown();
            }
            let has_browsers = if let Some(shell) = self.shell.as_mut() {
                shell.request_close();
                shell.has_browsers()
            } else {
                false
            };
            if has_browsers {
                self.closing = true;
                self.close_deadline = Some(Instant::now() + Duration::from_secs(5));
                return;
            }
        }
        #[cfg(not(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64")))]
        if let Some(worker) = &self.worker {
            worker.handle.shutdown();
        }
        event_loop.exit();
    }

    fn finish_smoke(&mut self, event_loop: &ActiveEventLoop, message: String) {
        println!("{message}");
        #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
        {
            self.begin_close(event_loop);
        }
        #[cfg(not(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64")))]
        event_loop.exit();
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, message: String) {
        tracing::error!(%message, "native window failed");
        if self.error.is_none() {
            self.error = Some(message);
        }
        self.begin_close(event_loop);
    }

    #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
    fn tick_cef(&mut self) -> Result<Option<String>, String> {
        let epoch = self
            .worker
            .as_ref()
            .map_or(0, |worker| worker.handle.import_epoch());
        let Some(shell) = self.shell.as_mut() else {
            return Ok(None);
        };
        if let Some(window) = &self.window {
            let size = window.inner_size();
            shell.sync_size(size.width, size.height, window.scale_factor());
        }
        shell.on_epoch(epoch)?;
        cef::do_work();
        shell.handle_bridge_events()?;
        shell.poll_storage();
        shell.after_cef_work();
        if let Some(window) = &self.window
            && let Some(want) = shell.take_fullscreen_request()
        {
            window.set_fullscreen(want.then_some(Fullscreen::Borderless(None)));
        }
        Ok(shell.smoke_complete())
    }

    #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
    fn pump_closing(&mut self) {
        let epoch = self
            .worker
            .as_ref()
            .map_or(0, |worker| worker.handle.import_epoch());
        let Some(shell) = self.shell.as_mut() else {
            return;
        };
        if let Some(window) = &self.window {
            let size = window.inner_size();
            shell.sync_size(size.width, size.height, window.scale_factor());
        }
        let _ = shell.on_epoch(epoch);
        cef::do_work();
        if let Err(error) = shell.handle_bridge_events() {
            tracing::debug!(%error, "CEF event during shutdown");
        }
        shell.poll_storage();
        shell.after_cef_work();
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
                self.finish_smoke(
                    event_loop,
                    format!(
                        "Native surface smoke passed: present, resize, zero-extent suspend/restore, injected Lost/Outdated recovery, generation {generation}."
                    ),
                );
            }
            _ => {}
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let title = if self.private {
            "Ioncore — private"
        } else {
            "Ioncore — browser"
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
                #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
                if let Some(shell) = self.shell.as_mut() {
                    let size = window.inner_size();
                    shell.sync_size(size.width, size.height, window.scale_factor());
                    let sender = worker.handle.sender();
                    let proxy = self.proxy.clone();
                    let wake: Box<dyn Fn()> = match proxy {
                        Some(proxy) => Box::new(move || {
                            let _ = proxy.send_event(());
                        }),
                        None => Box::new(|| {}),
                    };
                    shell.attach(sender, wake);
                }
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
        #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
        if self.closing {
            return;
        }
        match event {
            WindowEvent::CloseRequested => self.begin_close(event_loop),
            WindowEvent::DroppedFile(path) => {
                #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
                if let Some(shell) = self.shell.as_mut() {
                    shell.open_dropped_file(&path);
                }
                #[cfg(not(all(
                    feature = "cef-shell",
                    target_os = "linux",
                    target_arch = "x86_64"
                )))]
                let _ = path;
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
            WindowEvent::CursorMoved { position, .. } => {
                #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
                if let Some(shell) = self.shell.as_mut() {
                    let scale = self
                        .window
                        .as_ref()
                        .map_or(1.0, |window| window.scale_factor());
                    let scale = if scale.is_finite() && scale > 0.0 {
                        scale as f32
                    } else {
                        1.0
                    };
                    shell.cursor_moved(position.x as f32 / scale, position.y as f32 / scale);
                }
                #[cfg(not(all(
                    feature = "cef-shell",
                    target_os = "linux",
                    target_arch = "x86_64"
                )))]
                let _ = position;
            }
            WindowEvent::CursorLeft { .. } =>
            {
                #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
                if let Some(shell) = self.shell.as_mut() {
                    shell.cursor_left();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
                {
                    let outcome = self
                        .shell
                        .as_mut()
                        .map(|shell| shell.mouse_input(button, state));
                    if let Some(Err(error)) = outcome {
                        self.fail(event_loop, error);
                    }
                }
                #[cfg(not(all(
                    feature = "cef-shell",
                    target_os = "linux",
                    target_arch = "x86_64"
                )))]
                let _ = (state, button);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
                if let Some(shell) = self.shell.as_mut() {
                    shell.wheel(delta);
                }
                #[cfg(not(all(
                    feature = "cef-shell",
                    target_os = "linux",
                    target_arch = "x86_64"
                )))]
                let _ = delta;
            }
            WindowEvent::KeyboardInput { event, .. } => {
                #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
                {
                    let outcome = self
                        .shell
                        .as_mut()
                        .map(|shell| shell.keyboard_input(&event));
                    if let Some(Err(error)) = outcome {
                        self.fail(event_loop, error);
                    }
                }
                #[cfg(not(all(
                    feature = "cef-shell",
                    target_os = "linux",
                    target_arch = "x86_64"
                )))]
                let _ = event;
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
                if let Some(shell) = self.shell.as_mut() {
                    shell.modifiers_changed(modifiers.state());
                }
                #[cfg(not(all(
                    feature = "cef-shell",
                    target_os = "linux",
                    target_arch = "x86_64"
                )))]
                let _ = modifiers;
            }
            WindowEvent::Focused(focused) => {
                #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
                if let Some(shell) = self.shell.as_mut() {
                    shell.focus_changed(focused);
                }
                #[cfg(not(all(
                    feature = "cef-shell",
                    target_os = "linux",
                    target_arch = "x86_64"
                )))]
                let _ = focused;
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
        if self.closing {
            if let Some(worker) = &self.worker {
                worker.handle.shutdown();
            }
            self.pump_closing();
            let done = self
                .shell
                .as_ref()
                .is_none_or(|shell| !shell.has_browsers());
            let timed_out = self.close_deadline.is_some_and(|deadline| now >= deadline);
            if done || timed_out {
                if timed_out && !done {
                    tracing::warn!("CEF browser close timed out");
                }
                event_loop.exit();
                return;
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(now + Duration::from_millis(16)));
            return;
        }
        if self.smoke && now >= self.deadline {
            self.fail(event_loop, "native surface smoke timed out".into());
            return;
        }
        #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
        if self
            .browser_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            self.fail(event_loop, "browser smoke timed out".into());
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
        #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
        {
            match self.tick_cef() {
                Ok(Some(message)) => {
                    self.finish_smoke(event_loop, message);
                    if self.closing {
                        event_loop.set_control_flow(ControlFlow::WaitUntil(
                            now + Duration::from_millis(16),
                        ));
                    }
                    return;
                }
                Ok(None) => {}
                Err(error) => {
                    self.fail(event_loop, error);
                    if self.closing {
                        event_loop.set_control_flow(ControlFlow::WaitUntil(
                            now + Duration::from_millis(16),
                        ));
                    }
                    return;
                }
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
                    #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
                    if let Some(shell) = self.shell.as_mut() {
                        shell.note_presented();
                    }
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
                Some(Event::CaptureDone(result)) => {
                    #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
                    if let Some(shell) = self.shell.as_mut() {
                        shell.on_capture_done(result);
                        shell.after_cef_work();
                    }
                    #[cfg(not(all(
                        feature = "cef-shell",
                        target_os = "linux",
                        target_arch = "x86_64"
                    )))]
                    let _ = result;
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
