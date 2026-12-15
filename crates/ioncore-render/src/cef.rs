use std::{
    mem::{offset_of, size_of},
    os::fd::{BorrowedFd, OwnedFd},
};

use crate::{
    RenderError,
    lease::{FrameKey, LeasePool, ProducerReceipt, ReleaseStatus},
    native::{
        PixelFormat,
        linux::{DmaBufDescriptor, DmaBufFrame, DrmDevice, ExternalOwner, Plane},
    },
    recovery::Extent,
    worker::Command,
};

const LIMIT: usize = 8;
const ABANDONED: u32 = 0;
const GPU_COMPLETE: u32 = 1;
const UNUSED: u32 = 2;
type Release = extern "C" fn(u64, u32);
type ConfirmTeardown = extern "C" fn(u64);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PaintPlane {
    stride: u32,
    offset: u64,
    size: u64,
    fd: i32,
}

#[repr(C)]
#[derive(Default)]
struct PaintExtra {
    size: usize,
    timestamp: u64,
    coded_size: [i32; 2],
    visible_rect: [i32; 4],
    content_rect: [i32; 4],
    source_size: [i32; 2],
    capture_update_rect: [i32; 4],
    region_capture_rect: [i32; 4],
    capture_counter: u64,
    flags: [u8; 4],
}

#[repr(C)]
#[derive(Default)]
struct PaintInfo {
    size: usize,
    planes: [PaintPlane; 4],
    plane_count: i32,
    modifier: u64,
    format: u32,
    extra: PaintExtra,
    lease_token: u64,
    readiness_fence_fd: i32,
    external_queue_family: u32,
    drm_render_major: i64,
    drm_render_minor: i64,
    lease_session: u64,
    lease_generation: u64,
    lease_frame: u64,
    quarantined_leases: u32,
    release_lease: Option<Release>,
    confirm_lease_teardown: Option<ConfirmTeardown>,
}

const _: () = {
    assert!(size_of::<PaintPlane>() == 32);
    assert!(size_of::<PaintExtra>() == 112);
    assert!(size_of::<PaintInfo>() == 352);
    assert!(offset_of!(PaintInfo, extra) == 160);
    assert!(offset_of!(PaintInfo, lease_token) == 272);
    assert!(offset_of!(PaintInfo, readiness_fence_fd) == 280);
    assert!(offset_of!(PaintInfo, release_lease) == 336);
    assert!(offset_of!(PaintInfo, confirm_lease_teardown) == 344);
};

#[expect(
    clippy::undocumented_unsafe_blocks,
    reason = "CEF owns each live descriptor throughout the synchronous paint callback"
)]
fn duplicate(fd: i32) -> Result<OwnedFd, RenderError> {
    if fd < 0 {
        return Err(RenderError::CefLeaseUnavailable);
    }
    Ok(unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()?)
}

impl PaintInfo {
    fn descriptor(&self) -> Result<DmaBufDescriptor, RenderError> {
        let [width, height] = self.extra.coded_size;
        if self.extra.size != size_of::<PaintExtra>()
            || width <= 0
            || height <= 0
            || self.extra.visible_rect != [0, 0, width, height]
            || !(1..=4).contains(&self.plane_count)
            || self.drm_render_major <= 0
            || self.drm_render_minor < 0
        {
            return Err(RenderError::CefLeaseUnavailable);
        }
        let format = match self.format {
            0 => PixelFormat::Rgba8,
            1 => PixelFormat::Bgra8,
            _ => return Err(RenderError::CefLeaseUnavailable),
        };
        let owner = match self.external_queue_family {
            ash::vk::QUEUE_FAMILY_EXTERNAL => ExternalOwner::External,
            ash::vk::QUEUE_FAMILY_FOREIGN_EXT => ExternalOwner::Foreign,
            _ => return Err(RenderError::CefLeaseUnavailable),
        };
        let ready_sync_file = duplicate(self.readiness_fence_fd)?;
        let mut planes = Vec::with_capacity(self.plane_count as usize);
        for plane in &self.planes[..self.plane_count as usize] {
            if plane.stride == 0
                || plane.size == 0
                || plane.offset.checked_add(plane.size).is_none()
            {
                return Err(RenderError::CefLeaseUnavailable);
            }
            planes.push(Plane {
                fd: duplicate(plane.fd)?,
                offset: plane.offset,
                stride: plane.stride,
                size: plane.size,
            });
        }
        Ok(DmaBufDescriptor {
            adapter: DrmDevice {
                major: self.drm_render_major,
                minor: self.drm_render_minor,
            },
            extent: Extent {
                width: width as u32,
                height: height as u32,
            },
            format,
            modifier: self.modifier,
            planes,
            ready_sync_file,
            owner,
        })
    }
}

struct Pending {
    token: u64,
    key: FrameKey,
    receipt: ProducerReceipt,
    release: Release,
    confirm_teardown: ConfirmTeardown,
    abandoned: bool,
}

#[derive(Default)]
struct Outcomes {
    completed: u64,
    unused: u64,
    quarantined: u64,
}

struct Consumer {
    pool: LeasePool,
    pending: Vec<Pending>,
    last_token: u64,
    producer: (u64, u64, u64),
    session: u64,
    epoch: u64,
    outcomes: Outcomes,
}

impl Consumer {
    fn new() -> Self {
        Self {
            pool: LeasePool::new(LIMIT),
            pending: Vec::with_capacity(LIMIT),
            last_token: 0,
            producer: (0, 0, 0),
            session: 0,
            epoch: 0,
            outcomes: Outcomes::default(),
        }
    }

    fn poll(&mut self) {
        self.pending.retain_mut(|item| {
            if item.abandoned {
                return true;
            }
            let status = item.receipt.status();
            let disposition = match status {
                ReleaseStatus::Retained | ReleaseStatus::InFlight => return true,
                ReleaseStatus::Quarantined => {
                    (item.release)(item.token, ABANDONED);
                    self.outcomes.quarantined += 1;
                    item.abandoned = true;
                    return true;
                }
                ReleaseStatus::Complete | ReleaseStatus::Unused => {
                    if !item.receipt.acknowledge(item.key) {
                        return true;
                    }
                    if status == ReleaseStatus::Complete {
                        self.outcomes.completed += 1;
                        GPU_COMPLETE
                    } else {
                        self.outcomes.unused += 1;
                        UNUSED
                    }
                }
            };
            (item.release)(item.token, disposition);
            false
        });
    }

    fn disconnect(&mut self) {
        for item in &mut self.pending {
            if !item.abandoned {
                (item.release)(item.token, ABANDONED);
                self.outcomes.quarantined += 1;
                item.abandoned = true;
            }
        }
    }

    fn confirm_teardown(&mut self, key: FrameKey, retired_epoch: u64) -> bool {
        if retired_epoch == 0 || retired_epoch != key.generation {
            return false;
        }
        let Some(index) = self
            .pending
            .iter()
            .position(|item| item.abandoned && item.key == key)
        else {
            return false;
        };
        let acknowledged = match self.pending[index].receipt.status() {
            ReleaseStatus::Quarantined => {
                // SAFETY: the worker reports this only after dropping the old
                // Vulkan device and draining its native reaper.
                unsafe { self.pending[index].receipt.context_destroyed(key) }
            }
            ReleaseStatus::Complete | ReleaseStatus::Unused => {
                self.pending[index].receipt.acknowledge(key)
            }
            ReleaseStatus::Retained | ReleaseStatus::InFlight => false,
        };
        if !acknowledged {
            return false;
        }
        let item = self.pending.remove(index);
        (item.confirm_teardown)(item.token);
        true
    }

    fn skip(&mut self, info: &PaintInfo) -> Result<(), RenderError> {
        if info.size != size_of::<PaintInfo>() || info.lease_token <= self.last_token {
            return Err(RenderError::CefLeaseUnavailable);
        }
        let release = info.release_lease.ok_or(RenderError::CefLeaseUnavailable)?;
        self.last_token = info.lease_token;
        self.outcomes.unused += 1;
        release(info.lease_token, UNUSED);
        Ok(())
    }

    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "Only patched Viz callbacks enter this module, with a GENERAL release barrier and a receipt held until the native fence"
    )]
    fn paint(
        &mut self,
        info: &PaintInfo,
        epoch: u64,
        mut send: impl FnMut(Command) -> bool,
    ) -> Result<bool, RenderError> {
        let token = info.lease_token;
        if info.size != size_of::<PaintInfo>() || token <= self.last_token {
            return Err(RenderError::CefLeaseUnavailable);
        }
        let release = info.release_lease.ok_or(RenderError::CefLeaseUnavailable)?;
        let Some(confirm_teardown) = info.confirm_lease_teardown else {
            self.skip(info)?;
            return Err(RenderError::CefLeaseUnavailable);
        };
        self.last_token = token;
        let id = (info.lease_session, info.lease_generation, info.lease_frame);
        let mut unused = || {
            release(token, UNUSED);
            self.outcomes.unused += 1;
        };
        if id.0 == 0
            || id.1 == 0
            || id.2 == 0
            || id <= self.producer
            || epoch == 0
            || epoch < self.epoch
        {
            unused();
            return Ok(false);
        }
        let descriptor = match info.descriptor() {
            Ok(value) => value,
            Err(error) => {
                unused();
                return Err(error);
            }
        };
        let changed = (id.0, id.1, epoch) != (self.producer.0, self.producer.1, self.epoch);
        let key = FrameKey {
            session: if changed { token } else { self.session },
            generation: epoch,
            frame: id.2,
        };
        let Some((lease, receipt)) = self.pool.try_acquire(key) else {
            unused();
            return Ok(false);
        };
        self.pending.push(Pending {
            token,
            key,
            receipt,
            release,
            confirm_teardown,
            abandoned: false,
        });
        if changed
            && !send(Command::BeginFrameSession {
                session: key.session,
                device_epoch: epoch,
            })
        {
            drop(lease);
            self.poll();
            return Ok(false);
        }
        self.producer = id;
        self.session = key.session;
        self.epoch = epoch;
        let frame = unsafe { DmaBufFrame::from_retained(descriptor, lease) };
        let queued = send(Command::Frame(frame));
        if !queued {
            self.poll();
        }
        Ok(queued)
    }
}

#[cfg(feature = "cef-osr-probe")]
mod probe;

#[cfg(test)]
mod tests;
