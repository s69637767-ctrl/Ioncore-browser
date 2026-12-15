use std::{cell::RefCell, fs::File, os::fd::AsRawFd};

use super::*;

thread_local! {
    static RELEASES: RefCell<Vec<(u64, u32)>> = const { RefCell::new(Vec::new()) };
    static TEARDOWNS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

extern "C" fn release(token: u64, disposition: u32) {
    RELEASES.with_borrow_mut(|events| events.push((token, disposition)));
}

fn events() -> Vec<(u64, u32)> {
    RELEASES.with_borrow_mut(std::mem::take)
}

extern "C" fn confirm_teardown(token: u64) {
    TEARDOWNS.with_borrow_mut(|events| events.push(token));
}

fn teardowns() -> Vec<u64> {
    TEARDOWNS.with_borrow_mut(std::mem::take)
}

fn paint(fd: i32) -> PaintInfo {
    PaintInfo {
        size: size_of::<PaintInfo>(),
        extra: PaintExtra {
            size: size_of::<PaintExtra>(),
            coded_size: [16, 16],
            visible_rect: [0, 0, 16, 16],
            ..Default::default()
        },
        planes: [PaintPlane {
            stride: 64,
            offset: 0,
            size: 1024,
            fd,
        }; 4],
        plane_count: 1,
        lease_token: 10,
        lease_session: 1,
        lease_generation: 1,
        lease_frame: 1,
        readiness_fence_fd: fd,
        external_queue_family: ash::vk::QUEUE_FAMILY_EXTERNAL,
        drm_render_major: 226,
        drm_render_minor: 128,
        release_lease: Some(release),
        confirm_lease_teardown: Some(confirm_teardown),
        ..Default::default()
    }
}

#[test]
fn duplicates_borrowed_fds_and_rejects_missing_fence() -> Result<(), RenderError> {
    let file = File::open("/dev/null")?;
    let mut info = paint(file.as_raw_fd());
    let descriptor = info.descriptor()?;
    assert_ne!(descriptor.ready_sync_file.as_raw_fd(), file.as_raw_fd());
    assert_ne!(descriptor.planes[0].fd.as_raw_fd(), file.as_raw_fd());
    drop(file);
    descriptor.ready_sync_file.try_clone()?;
    descriptor.planes[0].fd.try_clone()?;
    info.readiness_fence_fd = -1;
    let mut consumer = Consumer::new();
    assert!(consumer.paint(&info, 1, |_| false).is_err());
    assert_eq!(events(), [(10, UNUSED)]);
    assert_eq!(consumer.pool.outstanding(), 0);
    Ok(())
}

#[test]
fn full_queue_and_disconnect_are_distinct() -> Result<(), RenderError> {
    let file = File::open("/dev/null")?;
    let mut info = paint(file.as_raw_fd());
    let mut consumer = Consumer::new();
    assert!(!consumer.paint(&info, 1, |_| false)?);
    assert_eq!(events(), [(10, UNUSED)]);
    info.lease_token += 1;
    let mut queued = None;
    assert!(consumer.paint(&info, 1, |cmd| {
        queued = Some(cmd);
        true
    })?);
    assert!(consumer.paint(&info, 1, |_| false).is_err());
    consumer.poll();
    assert!(events().is_empty());
    consumer.disconnect();
    consumer.disconnect();
    assert_eq!(consumer.pool.outstanding(), 1);
    assert_eq!(events(), [(11, ABANDONED)]);
    let key = consumer.pending[0].key;
    assert!(!consumer.confirm_teardown(key, 1));
    assert!(teardowns().is_empty());
    drop(queued);
    consumer.poll();
    assert!(events().is_empty());
    assert!(consumer.confirm_teardown(key, 1));
    assert_eq!(teardowns(), [11]);
    assert_eq!(consumer.pool.outstanding(), 0);
    Ok(())
}

#[test]
fn teardown_is_per_frame_and_requires_proof() -> Result<(), RenderError> {
    let file = File::open("/dev/null")?;
    let mut info = paint(file.as_raw_fd());
    let mut consumer = Consumer::new();
    let mut frames = Vec::new();
    for id in 1..=2 {
        info.lease_token = 9 + id;
        info.lease_frame = id;
        assert!(consumer.paint(&info, 1, |command| {
            if let Command::Frame(frame) = command {
                frames.push(frame);
            }
            true
        })?);
    }
    let first = frames[0].key();
    let second = frames[1].key();
    assert_eq!(
        (first.session, first.generation),
        (second.session, second.generation)
    );
    assert!(!consumer.confirm_teardown(first, 1));
    consumer.disconnect();
    assert_eq!(events(), [(10, ABANDONED), (11, ABANDONED)]);
    drop(frames.remove(0));
    assert!(!consumer.confirm_teardown(
        FrameKey {
            generation: 2,
            ..first
        },
        2
    ));
    assert!(consumer.confirm_teardown(first, 1));
    assert!(!consumer.confirm_teardown(first, 1));
    assert!(!consumer.confirm_teardown(second, 1));
    assert_eq!(teardowns(), [10]);
    assert_eq!(consumer.pool.outstanding(), 1);
    drop(frames);
    assert!(consumer.confirm_teardown(second, 1));
    assert_eq!(teardowns(), [11]);
    assert_eq!(consumer.pool.outstanding(), 0);
    Ok(())
}

#[test]
fn inflight_or_lost_submission_cannot_confirm_teardown() -> Result<(), RenderError> {
    let mut consumer = Consumer::new();
    let key = FrameKey {
        session: 10,
        generation: 1,
        frame: 1,
    };
    let (lease, receipt) = consumer
        .pool
        .try_acquire(key)
        .ok_or(RenderError::CefLeaseUnavailable)?;
    let submission = lease.begin_submission();
    consumer.pending.push(Pending {
        token: 10,
        key,
        receipt,
        release,
        confirm_teardown,
        abandoned: false,
    });
    consumer.disconnect();
    assert!(!consumer.confirm_teardown(key, 1));
    drop(submission);
    consumer.poll();
    assert!(!consumer.confirm_teardown(key, 0));
    assert_eq!(events(), [(10, ABANDONED)]);
    assert!(teardowns().is_empty());
    assert_eq!(consumer.pool.outstanding(), 1);
    Ok(())
}

#[test]
fn teardown_confirmation_is_per_quarantined_submitted_frame() -> Result<(), RenderError> {
    let mut consumer = Consumer::new();
    let first = FrameKey {
        session: 10,
        generation: 4,
        frame: 1,
    };
    let second = FrameKey { frame: 2, ..first };
    let mut submissions = Vec::new();
    for (token, key) in [(10, first), (11, second)] {
        let (lease, receipt) = consumer
            .pool
            .try_acquire(key)
            .ok_or(RenderError::CefLeaseUnavailable)?;
        submissions.push(lease.begin_submission());
        consumer.pending.push(Pending {
            token,
            key,
            receipt,
            release,
            confirm_teardown,
            abandoned: false,
        });
    }
    assert!(
        consumer
            .pending
            .iter()
            .all(|item| item.receipt.status() == ReleaseStatus::InFlight)
    );
    consumer.disconnect();
    assert_eq!(events(), [(10, ABANDONED), (11, ABANDONED)]);
    assert!(!consumer.confirm_teardown(first, 4));
    drop(submissions);
    assert!(
        consumer
            .pending
            .iter()
            .all(|item| item.receipt.status() == ReleaseStatus::Quarantined)
    );
    assert!(!consumer.confirm_teardown(first, 3));
    assert!(!consumer.confirm_teardown(
        FrameKey {
            generation: 5,
            ..first
        },
        5
    ));
    assert!(consumer.confirm_teardown(first, 4));
    assert_eq!(teardowns(), [10]);
    assert_eq!(consumer.pool.outstanding(), 1);
    assert!(!consumer.confirm_teardown(first, 4));
    assert!(!consumer.confirm_teardown(second, 3));
    assert!(consumer.confirm_teardown(second, 4));
    assert_eq!(teardowns(), [11]);
    assert_eq!(consumer.pool.outstanding(), 0);
    Ok(())
}

#[test]
fn stale_generation_and_late_release_do_not_free_new_frame() -> Result<(), RenderError> {
    let file = File::open("/dev/null")?;
    let mut info = paint(file.as_raw_fd());
    let mut consumer = Consumer::new();
    let mut queued = Vec::new();
    for token in [10, 11] {
        info.lease_token = token;
        info.lease_generation = token - 9;
        assert!(consumer.paint(&info, 1, |command| {
            if let Command::Frame(frame) = command {
                queued.push(frame);
            }
            true
        })?);
    }
    info.lease_token = 12;
    info.lease_generation = 1;
    assert!(!consumer.paint(&info, 1, |_| true)?);
    drop(queued.remove(0));
    consumer.poll();
    assert_eq!(events(), [(12, UNUSED), (10, UNUSED)]);
    assert_eq!(consumer.pool.outstanding(), 1);
    drop(queued);
    consumer.poll();
    assert_eq!(events(), [(11, UNUSED)]);
    Ok(())
}
