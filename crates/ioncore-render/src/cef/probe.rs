mod worker;

#[cfg(test)]
mod tests;

use std::{mem::size_of, sync::mpsc::TryRecvError};

use crate::{RenderError, lease::FrameKey, worker::Command};

use super::{Consumer, PaintInfo, ReleaseStatus};
use worker::{Event, Request, Worker};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProbeStats {
    paints: u64,
    completed: u64,
    unused: u64,
    quarantined: u64,
    imported: u64,
    outstanding: u64,
    teardown_proofs: u64,
    producer_quarantined: u32,
    ready: u32,
    stopped: u32,
}

const _: () = assert!(size_of::<ProbeStats>() == 72);

#[derive(PartialEq, Eq)]
enum Phase {
    Starting,
    Warmup,
    CollectPair,
    PairHeld,
    Recreating,
    AwaitQuarantine { expected: u32, retired_epoch: u64 },
    Recovered,
    Stopping,
    Exiting,
    Stopped,
}

struct Probe {
    worker: Worker,
    consumer: Consumer,
    phase: Phase,
    pair: Vec<FrameKey>,
    device_epoch: u64,
    busy: bool,
    stats: ProbeStats,
}

impl Probe {
    fn new() -> Result<Self, RenderError> {
        Ok(Self {
            worker: Worker::start()?,
            consumer: Consumer::new(),
            phase: Phase::Starting,
            pair: Vec::with_capacity(2),
            device_epoch: 1,
            busy: false,
            stats: ProbeStats::default(),
        })
    }

    fn send(&self, request: Request) -> Result<(), RenderError> {
        self.worker
            .requests
            .try_send(request)
            .map_err(|_| RenderError::DeviceLost)
    }

    fn paint(&mut self, info: &PaintInfo) -> Result<(), RenderError> {
        self.stats.paints += 1;
        let depth = info.quarantined_leases;
        self.stats.producer_quarantined = depth;
        if let Phase::AwaitQuarantine {
            expected,
            retired_epoch,
        } = self.phase
        {
            if depth == expected {
                if expected == 0 {
                    self.phase = Phase::Recovered;
                } else {
                    let key = *self.pair.first().ok_or(RenderError::CefLeaseUnavailable)?;
                    if !self.consumer.confirm_teardown(key, retired_epoch) {
                        return Err(RenderError::CefLeaseUnavailable);
                    }
                    self.pair.remove(0);
                    self.stats.teardown_proofs += 1;
                    self.phase = Phase::AwaitQuarantine {
                        expected: expected - 1,
                        retired_epoch,
                    };
                }
                eprintln!("cef_lease_probe: Viz quarantine {depth}");
            } else if depth > 2 || (expected < 2 && depth < expected) {
                return Err(RenderError::CefLeaseUnavailable);
            }
        } else if depth != 0 && !matches!(self.phase, Phase::Recreating) {
            return Err(RenderError::CefLeaseUnavailable);
        }
        let accept = !self.busy
            && matches!(
                self.phase,
                Phase::Warmup | Phase::CollectPair | Phase::Recovered
            );
        if !accept {
            return self.consumer.skip(info);
        }
        let hold = self.phase == Phase::CollectPair;
        let mut frame = None;
        let queued = self.consumer.paint(info, self.device_epoch, |cmd| {
            if let Command::Frame(value) = cmd {
                frame = Some(value);
            }
            true
        })?;
        if !queued {
            return Err(RenderError::CefLeaseUnavailable);
        }
        if let Some(frame) = frame {
            self.send(Request::Copy(frame, hold))?;
            self.busy = true;
        }
        Ok(())
    }

    fn tick(&mut self) -> Result<(), RenderError> {
        if self.phase == Phase::Exiting {
            if self.worker.finished() {
                self.phase = Phase::Stopped;
            }
            return Ok(());
        }
        if self.phase == Phase::Stopped {
            return Ok(());
        }
        let event = match self.worker.events.try_recv() {
            Ok(result) => result?,
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => return Err(RenderError::DeviceLost),
        };
        match event {
            Event::Ready(1) if self.phase == Phase::Starting => self.phase = Phase::Warmup,
            Event::Ready(epoch) if self.phase == Phase::Recreating => {
                if epoch != self.device_epoch + 1
                    || self.consumer.pending.len() != 2
                    || !self.consumer.pending.iter().all(|item| {
                        item.abandoned
                            && matches!(
                                item.receipt.status(),
                                ReleaseStatus::Complete | ReleaseStatus::Quarantined
                            )
                    })
                {
                    return Err(RenderError::CefLeaseUnavailable);
                }
                self.phase = Phase::AwaitQuarantine {
                    expected: 2,
                    retired_epoch: self.device_epoch,
                };
                self.device_epoch = epoch;
            }
            Event::Held(key) if self.phase == Phase::CollectPair && self.busy => {
                self.busy = false;
                self.stats.imported += 1;
                self.pair.push(key);
                if let [first, second] = self.pair.as_slice() {
                    if first.session != second.session
                        || first.generation != second.generation
                        || first.frame >= second.frame
                    {
                        return Err(RenderError::CefLeaseUnavailable);
                    }
                    self.phase = Phase::PairHeld;
                }
            }
            Event::Copied if self.busy => {
                self.busy = false;
                self.stats.imported += 1;
                self.consumer.poll();
                if self.consumer.pool.outstanding() != 0 {
                    return Err(RenderError::CefLeaseUnavailable);
                }
                if self.phase == Phase::Warmup && self.consumer.outcomes.completed >= 3 {
                    self.phase = Phase::CollectPair;
                }
            }
            Event::Stopped if self.phase == Phase::Stopping => self.phase = Phase::Exiting,
            _ => return Err(RenderError::CefLeaseUnavailable),
        }
        Ok(())
    }

    fn disconnect(&mut self) -> Result<(), RenderError> {
        if self.phase != Phase::PairHeld
            || self.consumer.pending.len() != 2
            || !self
                .consumer
                .pending
                .iter()
                .zip(&self.pair)
                .all(|(item, key)| {
                    item.key == *key && item.receipt.status() == ReleaseStatus::InFlight
                })
        {
            return Err(RenderError::CefLeaseUnavailable);
        }
        self.consumer.disconnect();
        self.phase = Phase::Recreating;
        self.send(Request::Disconnect)
    }

    fn stop(&mut self) -> Result<(), RenderError> {
        if self.phase != Phase::Recovered || self.busy || self.consumer.pool.outstanding() != 0 {
            return Err(RenderError::CefLeaseUnavailable);
        }
        self.phase = Phase::Stopping;
        self.send(Request::Stop)
    }

    fn snapshot(&self) -> ProbeStats {
        let outcomes = &self.consumer.outcomes;
        ProbeStats {
            completed: outcomes.completed,
            unused: outcomes.unused,
            quarantined: outcomes.quarantined,
            outstanding: self.consumer.pool.outstanding() as u64,
            ready: u32::from(self.phase == Phase::PairHeld),
            stopped: u32::from(self.phase == Phase::Stopped),
            ..self.stats
        }
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.consumer.disconnect();
    }
}

fn status(result: Result<(), RenderError>) -> i32 {
    if let Err(error) = result {
        eprintln!("cef_lease_probe: {error}");
        return -1;
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn ioncore_probe_create() -> *mut Probe {
    match Probe::new() {
        Ok(probe) => Box::into_raw(Box::new(probe)),
        Err(error) => {
            eprintln!("cef_lease_probe: {error}");
            std::ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn ioncore_probe_paint(probe: &mut Probe, info: &PaintInfo) -> i32 {
    status(probe.paint(info))
}

#[unsafe(no_mangle)]
extern "C" fn ioncore_probe_tick(probe: &mut Probe) -> i32 {
    status(probe.tick())
}

#[unsafe(no_mangle)]
extern "C" fn ioncore_probe_stats(probe: &Probe, out: &mut ProbeStats) -> usize {
    *out = probe.snapshot();
    size_of::<ProbeStats>()
}

#[unsafe(no_mangle)]
extern "C" fn ioncore_probe_disconnect(probe: &mut Probe) -> i32 {
    status(probe.disconnect())
}

#[unsafe(no_mangle)]
extern "C" fn ioncore_probe_stop(probe: &mut Probe) -> i32 {
    status(probe.stop())
}

#[unsafe(no_mangle)]
extern "C" fn ioncore_probe_destroy(probe: Option<Box<Probe>>) {
    drop(probe);
}
