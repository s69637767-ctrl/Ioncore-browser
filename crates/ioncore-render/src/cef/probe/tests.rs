use std::{
    cell::RefCell,
    os::fd::AsRawFd,
    thread,
    time::{Duration, Instant},
};

use super::*;
use crate::{
    cef::{ABANDONED, GPU_COMPLETE, PaintExtra, PaintPlane, UNUSED},
    gpu::{self, Gpu},
    native::linux::{ExternalOwner, tests::producer},
};

thread_local! {
    static EVENTS: RefCell<Vec<(u64, Option<u32>)>> = const { RefCell::new(Vec::new()) };
}

extern "C" fn release(token: u64, disposition: u32) {
    EVENTS.with_borrow_mut(|events| events.push((token, Some(disposition))));
}

extern "C" fn teardown(token: u64) {
    EVENTS.with_borrow_mut(|events| events.push((token, None)));
}

fn drain(probe: &mut Probe) -> Result<(), RenderError> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while probe.busy
        || matches!(
            probe.phase,
            Phase::Starting | Phase::Recreating | Phase::Stopping | Phase::Exiting
        )
    {
        if Instant::now() >= deadline {
            return Err(RenderError::DeviceLost);
        }
        probe.tick()?;
        thread::park_timeout(Duration::from_millis(1));
    }
    Ok(())
}

#[test]
#[ignore = "requires hardware Vulkan DMA-BUF export, import and sync_file"]
fn probe_disconnect_and_recreate_with_vulkan_producer() -> Result<(), Box<dyn std::error::Error>> {
    run_fixture(false)
}

#[test]
#[ignore = "requires hardware Vulkan DMA-BUF export, import and sync_file"]
fn probe_channel_loss_with_one_submitted_copy() -> Result<(), Box<dyn std::error::Error>> {
    run_fixture(true)
}

fn run_fixture(early_exit: bool) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let gpu = runtime.block_on(Gpu::request(&gpu::native_instance(), None))?;
    let mut probe = Probe::new()?;
    drain(&mut probe)?;
    let mut held = Vec::new();
    let mut baseline = None;
    for token in 1..=75 {
        let (owner, descriptor) = producer(&gpu, ExternalOwner::External)?;
        let plane = &descriptor.planes[0];
        let info = PaintInfo {
            size: size_of::<PaintInfo>(),
            planes: [PaintPlane {
                fd: plane.fd.as_raw_fd(),
                offset: plane.offset,
                size: plane.size,
                stride: plane.stride,
            }; 4],
            plane_count: 1,
            modifier: descriptor.modifier,
            format: 0,
            extra: PaintExtra {
                size: size_of::<PaintExtra>(),
                coded_size: [16, 16],
                visible_rect: [0, 0, 16, 16],
                ..Default::default()
            },
            readiness_fence_fd: descriptor.ready_sync_file.as_raw_fd(),
            external_queue_family: ash::vk::QUEUE_FAMILY_EXTERNAL,
            drm_render_major: descriptor.adapter.major,
            drm_render_minor: descriptor.adapter.minor,
            lease_token: token,
            lease_session: 1,
            lease_generation: 1,
            lease_frame: token,
            quarantined_leases: if token > 5 { held.len() as u32 } else { 0 },
            release_lease: Some(release),
            confirm_lease_teardown: Some(teardown),
        };
        probe.paint(&info)?;
        drop(descriptor);
        drain(&mut probe)?;
        if early_exit && token == 4 {
            assert_eq!(probe.consumer.pending.len(), 1);
            assert_eq!(
                probe.consumer.pending[0].receipt.status(),
                ReleaseStatus::InFlight
            );
            probe.consumer.disconnect();
            probe.worker.close_and_join()?;
            assert_eq!(
                probe.consumer.pending[0].receipt.status(),
                ReleaseStatus::Complete
            );
            assert_eq!(probe.snapshot().outstanding, 1);
            drop(probe);
            assert_eq!(
                EVENTS.with_borrow_mut(std::mem::take),
                [(4, Some(ABANDONED))]
            );
            drop(owner);
            assert!(gpu.fault().is_none());
            return Ok(());
        }
        if token == 5 {
            assert_eq!(probe.snapshot().ready, 1);
            probe.disconnect()?;
            drain(&mut probe)?;
        }
        let events = EVENTS.with_borrow_mut(std::mem::take);
        match token {
            4 => assert!(events.is_empty()),
            5 => assert_eq!(events, [(4, Some(ABANDONED)), (5, Some(ABANDONED))]),
            6 | 7 => {
                assert_eq!(events, [(token - 2, None), (token, Some(UNUSED))]);
                drop(held.remove(0));
            }
            _ => assert_eq!(events, [(token, Some(GPU_COMPLETE))]),
        }
        if matches!(token, 4 | 5) {
            held.push(owner);
        } else {
            drop(owner);
        }
        assert_eq!(probe.snapshot().outstanding, held.len() as u64);
        if token == 15 {
            baseline = Some(std::fs::read_dir("/proc/self/fd")?.count());
        }
    }
    let stats = probe.snapshot();
    assert_eq!(stats.completed, 71);
    assert_eq!(stats.imported, 73);
    assert_eq!(stats.teardown_proofs, 2);
    assert_eq!(stats.quarantined, 2);
    assert_eq!(stats.outstanding, 0);
    assert_eq!(baseline, Some(std::fs::read_dir("/proc/self/fd")?.count()));
    probe.stop()?;
    drain(&mut probe)?;
    assert_eq!(probe.snapshot().stopped, 1);
    assert!(gpu.fault().is_none());
    Ok(())
}
