use std::{
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};

use crate::{
    RenderError,
    gpu::{self, Gpu},
    lease::FrameKey,
    native::{CopyReaper, NativeFrame},
};

const DEADLINE: Duration = Duration::from_secs(5);

pub(super) enum Request {
    Copy(NativeFrame, bool),
    Disconnect,
    Stop,
}

pub(super) enum Event {
    Ready(u64),
    Held(FrameKey),
    Copied,
    Stopped,
}

pub(super) struct Worker {
    pub requests: SyncSender<Request>,
    pub events: Receiver<Result<Event, RenderError>>,
    thread: thread::JoinHandle<()>,
}

impl Worker {
    pub fn start() -> Result<Self, RenderError> {
        let (requests, rx) = mpsc::sync_channel(3);
        let (tx, events) = mpsc::sync_channel(4);
        let thread = thread::Builder::new()
            .name("ioncore-probe-gpu".into())
            .spawn(move || {
                let result = run(rx, &tx);
                let _ = tx.send(result.map(|()| Event::Stopped));
            })?;
        Ok(Self {
            requests,
            events,
            thread,
        })
    }

    pub fn finished(&self) -> bool {
        self.thread.is_finished()
    }

    #[cfg(test)]
    pub fn close_and_join(&mut self) -> Result<(), RenderError> {
        let (closed, _) = mpsc::sync_channel(0);
        self.requests = closed;
        let deadline = Instant::now() + DEADLINE * 2;
        while !self.finished() {
            if Instant::now() >= deadline {
                return Err(RenderError::DeviceLost);
            }
            thread::park_timeout(Duration::from_millis(1));
        }
        match self.events.try_recv() {
            Ok(Ok(Event::Stopped)) => Ok(()),
            Ok(Err(error)) => Err(error),
            _ => Err(RenderError::DeviceLost),
        }
    }
}

fn run(
    rx: Receiver<Request>,
    tx: &SyncSender<Result<Event, RenderError>>,
) -> Result<(), RenderError> {
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let notify = |event| tx.send(Ok(event)).map_err(|_| RenderError::DeviceLost);
    let mut epoch = 1;
    loop {
        let instance = gpu::native_instance();
        let gpu = runtime.block_on(Gpu::request(&instance, None))?;
        let adapter = gpu.adapter.get_info();
        if adapter.backend != wgpu::Backend::Vulkan || adapter.device_type == wgpu::DeviceType::Cpu
        {
            return Err(RenderError::SoftwareAdapter);
        }
        eprintln!("cef_lease_probe: Vulkan adapter {}", adapter.name);
        let reaper = CopyReaper::new()?;
        let mut held = Vec::with_capacity(2);
        notify(Event::Ready(epoch))?;
        let stop = loop {
            match rx.recv() {
                Ok(Request::Copy(frame, hold)) => {
                    if frame.key().generation != epoch {
                        return Err(RenderError::CefLeaseUnavailable);
                    }
                    let mut copy = reaper
                        .import(frame, &gpu)?
                        .ok_or(RenderError::CefLeaseUnavailable)?;
                    if hold {
                        let key = copy.key();
                        held.push(copy);
                        notify(Event::Held(key))?;
                    } else {
                        let deadline = Instant::now() + DEADLINE;
                        while copy.poll()?.is_none() {
                            check_deadline(&gpu, deadline)?;
                            thread::park_timeout(Duration::from_millis(1));
                        }
                        gpu.device
                            .poll(wgpu::PollType::Poll)
                            .map_err(|error| RenderError::Native(error.to_string()))?;
                        check_deadline(&gpu, deadline)?;
                        notify(Event::Copied)?;
                    }
                }
                Ok(Request::Disconnect) if held.len() == 2 => break false,
                Ok(Request::Stop) if held.is_empty() => break true,
                Err(_) => break true,
                _ => return Err(RenderError::CefLeaseUnavailable),
            }
        };
        drop(held);
        let deadline = Instant::now() + DEADLINE;
        while reaper.outstanding() != 0 {
            check_deadline(&gpu, deadline)?;
            thread::park_timeout(Duration::from_millis(1));
        }
        check_deadline(&gpu, deadline)?;
        drop(reaper);
        drop(gpu);
        drop(instance);
        if stop {
            return Ok(());
        }
        epoch += 1;
    }
}

fn check_deadline(gpu: &Gpu, deadline: Instant) -> Result<(), RenderError> {
    if gpu.fault().is_some() {
        Err(RenderError::DeviceLost)
    } else if Instant::now() >= deadline {
        Err(RenderError::Native("GPU fence deadline elapsed".into()))
    } else {
        Ok(())
    }
}
