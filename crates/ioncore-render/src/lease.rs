//! Consumer/producer lease state shared through atomics. Producer receipts must
//! be owned by the CEF sequence that retains the capture buffer and Mojo Done
//! callback. This module alone does not extend upstream CEF buffer lifetimes.
//!
//! No lock, native destruction, allocation or arbitrary callback is executed
//! by a completion notification. The producer polls receipts on its sequence.

use std::sync::{
    Arc,
    atomic::{AtomicU8, AtomicUsize, Ordering},
};

const RETAINED: u8 = 0;
const SUBMITTED: u8 = 1;
const UNUSED: u8 = 2;
const COMPLETE: u8 = 3;
const QUARANTINED: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameKey {
    pub session: u64,
    pub generation: u64,
    pub frame: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseStatus {
    Retained,
    InFlight,
    Unused,
    Complete,
    Quarantined,
}

/// Capture sessions increase monotonically within this worker's lifetime.
/// Device replacement invalidates queued frames; surface resize does not.
pub(crate) struct FrameGate {
    epoch: u64,
    available: bool,
    highest_session: Option<u64>,
    active: Option<CaptureSession>,
}

struct CaptureSession {
    id: u64,
    accepted: Option<u64>,
    displayed: Option<u64>,
}

impl FrameGate {
    pub(crate) fn new() -> Self {
        Self {
            epoch: 1,
            available: true,
            highest_session: None,
            active: None,
        }
    }
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }
    pub(crate) fn invalidate(&mut self) {
        self.active = None;
        self.available = false;
    }
    pub(crate) fn replace_device(&mut self) -> Option<u64> {
        self.invalidate();
        self.epoch = self.epoch.checked_add(1)?;
        self.available = true;
        Some(self.epoch)
    }
    pub(crate) fn register(&mut self, session: u64, epoch: u64) -> bool {
        if !self.available || epoch != self.epoch {
            return false;
        }
        if self.session() == Some(session) {
            return true;
        }
        if self
            .highest_session
            .is_some_and(|previous| session <= previous)
        {
            return false;
        }
        self.highest_session = Some(session);
        self.active = Some(CaptureSession {
            id: session,
            accepted: None,
            displayed: None,
        });
        true
    }
    pub(crate) fn session(&self) -> Option<u64> {
        self.active.as_ref().map(|session| session.id)
    }
    pub(crate) fn disconnect(&mut self, session: u64, epoch: u64) -> bool {
        if self.epoch != epoch || self.session() != Some(session) {
            return false;
        }
        self.active = None;
        true
    }
    pub(crate) fn accept(&mut self, key: FrameKey) -> bool {
        let Some(session) = &mut self.active else {
            return false;
        };
        if key.session != session.id
            || key.generation != self.epoch
            || session.accepted.is_some_and(|last| key.frame <= last)
        {
            return false;
        }
        session.accepted = Some(key.frame);
        true
    }
    pub(crate) fn is_current(&self, key: FrameKey) -> bool {
        self.available
            && key.generation == self.epoch
            && self.session().is_some_and(|session| session == key.session)
    }
    pub(crate) fn display(&mut self, key: FrameKey) -> bool {
        if !self.is_current(key) {
            return false;
        }
        let Some(session) = &mut self.active else {
            return false;
        };
        if session.accepted.is_none_or(|last| key.frame > last)
            || session.displayed.is_some_and(|last| key.frame <= last)
        {
            return false;
        }
        session.displayed = Some(key.frame);
        true
    }
}

/// A capacity reservation lasts until the producer acknowledges release, not
/// merely until a queued consumer frame is dropped. A stalled producer cannot
/// accumulate arbitrarily many buffers by continuing to issue leases.
pub struct LeasePool {
    outstanding: Arc<AtomicUsize>,
    capacity: usize,
}

impl LeasePool {
    pub fn new(capacity: usize) -> Self {
        Self {
            outstanding: Arc::new(AtomicUsize::new(0)),
            capacity,
        }
    }

    /// The key must be issued uniquely by the producer for its capture session.
    /// Success reserves capacity, but does not retain any CEF resource itself.
    pub fn try_acquire(&self, key: FrameKey) -> Option<(FrameLease, ProducerReceipt)> {
        self.outstanding
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < self.capacity).then(|| count + 1)
            })
            .ok()?;
        let signal = Arc::new(Signal {
            key,
            state: AtomicU8::new(RETAINED),
        });
        Some((
            FrameLease {
                signal: Arc::clone(&signal),
                armed: true,
            },
            ProducerReceipt {
                signal,
                outstanding: Arc::clone(&self.outstanding),
                acknowledged: false,
            },
        ))
    }

    pub fn outstanding(&self) -> usize {
        self.outstanding.load(Ordering::Acquire)
    }
}

struct Signal {
    key: FrameKey,
    state: AtomicU8,
}

/// Single owner of an unsubmitted frame; deliberately not Clone. Dropping it
/// before submission lets the producer reclaim a frame that GPU never read.
pub struct FrameLease {
    signal: Arc<Signal>,
    armed: bool,
}

impl std::fmt::Debug for FrameLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FrameLease")
            .field("key", &self.key())
            .finish()
    }
}

impl FrameLease {
    pub fn key(&self) -> FrameKey {
        self.signal.key
    }

    /// Transitions before queuing any native wait/copy/render work. If native
    /// submission subsequently fails, drop quarantines instead of reusing the
    /// buffer on an uncertain device. There is no fallible gap after submission.
    pub fn begin_submission(mut self) -> SubmittedLease {
        self.armed = false;
        self.signal.state.store(SUBMITTED, Ordering::Release);
        SubmittedLease {
            signal: Arc::clone(&self.signal),
            armed: true,
        }
    }
}

impl Drop for FrameLease {
    fn drop(&mut self) {
        if self.armed {
            self.signal.state.store(UNUSED, Ordering::Release);
        }
    }
}

/// An in-flight lease is never released merely because a Rust callback/object
/// was dropped. Lost devices and cancelled callbacks quarantine the frame.
pub struct SubmittedLease {
    signal: Arc<Signal>,
    armed: bool,
}

impl SubmittedLease {
    pub fn key(&self) -> FrameKey {
        self.signal.key
    }

    /// Notify exactly once from a fence/completion callback with proven success.
    ///
    /// # Safety
    /// The GPU must have finished its last access to this lease's capture
    /// buffer, including all queues and any native copy. A cancelled wgpu
    /// callback, timeout or device-lost notification is NOT completion proof.
    pub unsafe fn complete(mut self) {
        self.armed = false;
        self.signal.state.store(COMPLETE, Ordering::Release);
    }
}

impl Drop for SubmittedLease {
    fn drop(&mut self) {
        if self.armed {
            self.signal.state.store(QUARANTINED, Ordering::Release);
        }
    }
}

/// Owned by the producer, alongside the original VideoBufferHandle and Mojo
/// completion remote. It must never release those resources while pending.
/// Dropping an unacknowledged receipt deliberately keeps its pool slot reserved:
/// misuse fails closed instead of silently permitting buffer reuse.
pub struct ProducerReceipt {
    signal: Arc<Signal>,
    outstanding: Arc<AtomicUsize>,
    acknowledged: bool,
}

impl ProducerReceipt {
    pub fn key(&self) -> FrameKey {
        self.signal.key
    }

    pub fn status(&self) -> ReleaseStatus {
        match self.signal.state.load(Ordering::Acquire) {
            UNUSED => ReleaseStatus::Unused,
            COMPLETE => ReleaseStatus::Complete,
            SUBMITTED => ReleaseStatus::InFlight,
            QUARANTINED => ReleaseStatus::Quarantined,
            _ => ReleaseStatus::Retained,
        }
    }

    /// Call on the producer sequence after checking the full key against its
    /// retained-frame table. Only true authorizes invoking Mojo Done(). Repeated
    /// acknowledgements are harmless and cannot release a newer frame's slot.
    pub fn acknowledge(&mut self, expected: FrameKey) -> bool {
        if expected != self.key() || self.acknowledged {
            return false;
        }
        if !matches!(
            self.status(),
            ReleaseStatus::Unused | ReleaseStatus::Complete
        ) {
            return false;
        }
        self.acknowledged = true;
        self.outstanding.fetch_sub(1, Ordering::AcqRel);
        true
    }

    /// Reclaim a quarantined frame after verified consumer-context teardown.
    ///
    /// # Safety
    /// All GPU contexts that could access the matching session/generation must
    /// have been destroyed, or the consumer process must be confirmed dead.
    /// A closed IPC socket or elapsed timeout alone does not establish this.
    pub unsafe fn context_destroyed(&mut self, expected: FrameKey) -> bool {
        if expected != self.key()
            || self.acknowledged
            || self.status() != ReleaseStatus::Quarantined
        {
            return false;
        }
        self.signal.state.store(COMPLETE, Ordering::Release);
        self.acknowledge(expected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(generation: u64) -> FrameKey {
        FrameKey {
            session: 17,
            generation,
            frame: 42,
        }
    }

    #[test]
    fn device_replacement_rejects_queued_frames_and_replayed_registration() {
        let mut gate = FrameGate::new();
        assert!(!gate.accept(key(1)));
        assert!(gate.register(17, 1));
        assert!(gate.accept(key(1)));
        assert!(gate.register(17, 1));
        assert!(!gate.accept(key(1))); // Register cannot reset frame IDs.
        gate.invalidate();
        assert!(!gate.accept(FrameKey {
            frame: 43,
            ..key(1)
        }));
        assert_eq!(gate.replace_device(), Some(2));
        assert!(!gate.register(18, 1));
        assert!(!gate.register(17, 2));
        assert!(gate.register(18, 2));
        assert!(!gate.accept(FrameKey {
            session: 18,
            ..key(1)
        }));
        assert!(gate.accept(FrameKey {
            session: 18,
            ..key(2)
        }));
    }

    #[test]
    fn late_copy_and_disconnect_cannot_replace_a_newer_session_or_frame() {
        let mut gate = FrameGate::new();
        assert!(gate.register(17, 1));
        assert!(!gate.display(key(1)));
        assert!(gate.accept(key(1)));
        let newer = FrameKey {
            frame: 43,
            ..key(1)
        };
        assert!(gate.accept(newer));
        assert!(gate.display(newer));
        assert!(!gate.display(key(1)));
        assert!(!gate.disconnect(17, 2));
        assert!(gate.disconnect(17, 1));
        assert!(!gate.display(newer));
        assert!(!gate.register(17, 1));
        assert!(gate.register(18, 1));
        assert!(!gate.disconnect(17, 1));
        assert!(!gate.display(newer));
        assert!(gate.accept(FrameKey {
            session: 18,
            ..key(1)
        }));
        assert!(gate.display(FrameKey {
            session: 18,
            ..key(1)
        }));
    }

    #[test]
    fn gpu_work_holds_slot_until_successful_fence_and_producer_ack() -> Result<(), &'static str> {
        let pool = LeasePool::new(1);
        let (lease, mut producer) = pool.try_acquire(key(1)).ok_or("slot unavailable")?;
        let in_flight = lease.begin_submission();
        assert_eq!(producer.status(), ReleaseStatus::InFlight);
        assert!(!producer.acknowledge(key(1)));
        assert!(pool.try_acquire(key(2)).is_none());
        // SAFETY: this test has no native GPU work. This simulates the successful
        // native fence notification; actual native adapters must prove it.
        unsafe {
            in_flight.complete();
        }
        assert_eq!(pool.outstanding(), 1);
        assert!(!producer.acknowledge(key(2)));
        assert!(producer.acknowledge(key(1)));
        assert!(!producer.acknowledge(key(1)));
        assert_eq!(pool.outstanding(), 0);
        Ok(())
    }

    #[test]
    fn dropped_unsubmitted_frame_releases_only_on_producer_sequence() -> Result<(), &'static str> {
        let pool = LeasePool::new(1);
        let (lease, mut producer) = pool.try_acquire(key(1)).ok_or("slot unavailable")?;
        drop(lease);
        assert_eq!(producer.status(), ReleaseStatus::Unused);
        assert_eq!(pool.outstanding(), 1);
        assert!(producer.acknowledge(key(1)));
        Ok(())
    }

    #[test]
    fn cancelled_completion_and_device_loss_never_release_live_gpu_buffer()
    -> Result<(), &'static str> {
        let pool = LeasePool::new(1);
        let (lease, mut producer) = pool.try_acquire(key(1)).ok_or("slot unavailable")?;
        drop(lease.begin_submission());
        assert_eq!(producer.status(), ReleaseStatus::Quarantined);
        assert!(!producer.acknowledge(key(1)));
        assert!(pool.try_acquire(key(2)).is_none());
        // SAFETY: there is no native context in this test. A real producer
        // must wait for independently verified context/process destruction.
        assert!(unsafe { producer.context_destroyed(key(1)) });
        assert_eq!(pool.outstanding(), 0);
        Ok(())
    }

    #[test]
    fn abandoned_producer_does_not_reopen_capacity() -> Result<(), &'static str> {
        let pool = LeasePool::new(1);
        let (lease, producer) = pool.try_acquire(key(1)).ok_or("slot unavailable")?;
        drop(producer);
        drop(lease);
        assert_eq!(pool.outstanding(), 1);
        assert!(pool.try_acquire(key(2)).is_none());
        Ok(())
    }
}
