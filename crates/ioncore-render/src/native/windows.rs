//! DXGI NT shared texture + shared fence import on wgpu's DX12 device/queue.
//! D3D11 keyed mutex handles are intentionally not accepted as readiness fences.

use std::{
    mem::ManuallyDrop,
    os::windows::io::{AsRawHandle, OwnedHandle},
};

use windows::{
    Win32::{
        Foundation::HANDLE,
        Graphics::{Direct3D12::*, Dxgi::Common::*},
    },
    core::Interface,
};

use super::PixelFormat;
use crate::{
    RenderError,
    gpu::Gpu,
    lease::{FrameLease, SubmittedLease},
    recovery::Extent,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdapterLuid {
    pub low: u32,
    pub high: i32,
}

#[derive(Debug)]
pub struct DxgiDescriptor {
    pub adapter: AdapterLuid,
    pub extent: Extent,
    pub format: PixelFormat,
    pub texture: OwnedHandle,
    pub ready_fence: OwnedHandle,
    pub ready_value: u64,
}

#[derive(Debug)]
pub struct DxgiFrame {
    descriptor: DxgiDescriptor,
    lease: FrameLease,
}

impl DxgiFrame {
    pub(crate) fn key(&self) -> crate::lease::FrameKey {
        self.lease.key()
    }
    /// # Safety
    /// The trusted producer must retain the backing capture buffer until the
    /// matching producer receipt authorizes release. Texture must be an NT
    /// shared resource on adapter LUID, in COMMON state, sRGB color space, no
    /// concurrent writes. The shared fence/value proves completion of all prior
    /// producer access and the transition to COMMON; a keyed mutex is insufficient.
    pub unsafe fn from_retained(descriptor: DxgiDescriptor, lease: FrameLease) -> Self {
        Self { descriptor, lease }
    }

    pub(crate) fn import(self, gpu: &Gpu) -> Result<PendingCopy, RenderError> {
        let Self { descriptor, lease } = self;
        let limit = gpu.device.limits().max_texture_dimension_2d;
        if descriptor.extent.is_empty()
            || descriptor.extent.width > limit
            || descriptor.extent.height > limit
            || descriptor.ready_value == u64::MAX
        {
            return Err(native("invalid DXGI extent/fence value"));
        }
        // SAFETY: handle guard is local; the sole GPU worker serializes native
        // and wgpu queue submissions and does not destroy borrowed HAL objects.
        let hal = unsafe { gpu.device.as_hal::<wgpu_hal::api::Dx12>() }
            .ok_or_else(|| native("DX12 backend required for DXGI frame"))?;
        let device = hal.raw_device();
        let queue = hal.raw_queue();
        // SAFETY: live device COM interface from the HAL guard.
        let luid = unsafe { device.GetAdapterLuid() };
        if descriptor.adapter
            != (AdapterLuid {
                low: luid.LowPart,
                high: luid.HighPart,
            })
        {
            return Err(native("DXGI adapter identity mismatch"));
        }
        let mut source: Option<ID3D12Resource> = None;
        let mut ready: Option<ID3D12Fence> = None;
        // SAFETY: owned NT handles remain valid for both synchronous opens. COM
        // references independently retain resources after handles are closed.
        unsafe {
            device
                .OpenSharedHandle(HANDLE(descriptor.texture.as_raw_handle()), &mut source)
                .map_err(win_error)?;
            device
                .OpenSharedHandle(HANDLE(descriptor.ready_fence.as_raw_handle()), &mut ready)
                .map_err(win_error)?;
        }
        let source = source.ok_or_else(|| native("OpenSharedHandle returned no texture"))?;
        let ready = ready.ok_or_else(|| native("OpenSharedHandle returned no fence"))?;
        // SAFETY: source is a live ID3D12Resource.
        let source_desc = unsafe { source.GetDesc() };
        let expected_format = match descriptor.format {
            PixelFormat::Bgra8 => [DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB],
            PixelFormat::Rgba8 => [DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB],
        };
        if source_desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || source_desc.Width != u64::from(descriptor.extent.width)
            || source_desc.Height != descriptor.extent.height
            || source_desc.DepthOrArraySize != 1
            || source_desc.MipLevels != 1
            || source_desc.SampleDesc.Count != 1
            || !expected_format.contains(&source_desc.Format)
        {
            return Err(native("DXGI texture description mismatch"));
        }
        let destination = super::copy_destination(
            &gpu.device,
            &gpu.queue,
            descriptor.extent,
            descriptor.format,
        );
        // SAFETY: live wgpu-owned DX12 texture. We do not destroy the HAL object.
        let target = unsafe { destination.as_hal::<wgpu_hal::api::Dx12>() }
            .ok_or_else(|| native("DX12 target unavailable"))?;
        // SAFETY: resource kept alive by destination through native completion.
        let target_resource = unsafe { target.raw_resource() };
        // SAFETY: fresh per-frame allocator/list/fence are not reused before
        // completion. Node zero matches the wgpu device's direct command queue.
        let (allocator, list, completed): (
            ID3D12CommandAllocator,
            ID3D12GraphicsCommandList,
            ID3D12Fence,
        ) = unsafe {
            let allocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(win_error)?;
            let list = device
                .CreateCommandList(
                    0,
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                    &allocator,
                    None::<&ID3D12PipelineState>,
                )
                .map_err(win_error)?;
            let completed = device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .map_err(win_error)?;
            (allocator, list, completed)
        };
        let before = Transition::new(
            &source,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        );
        let after = Transition::new(
            &source,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        );
        // SAFETY: target is already COPY_DEST through wgpu's tracked transition;
        // source state is the explicit producer contract. Queue wait is on GPU.
        unsafe {
            list.ResourceBarrier(std::slice::from_ref(&before.0));
            list.CopyResource(target_resource, &source);
            list.ResourceBarrier(std::slice::from_ref(&after.0));
            list.Close().map_err(win_error)?;
        }
        let command: ID3D12CommandList = list.cast().map_err(win_error)?;
        // SAFETY: queue waits only on the supplied readiness value; no CPU wait.
        unsafe { queue.Wait(&ready, descriptor.ready_value) }.map_err(win_error)?;
        let submitted = lease.begin_submission();
        // All fallible setup happens before ExecuteCommandLists. A signal error
        // indicates device loss; retain the list, allocator and texture in the
        // returned PendingCopy until removal is verified, never drop them early.
        // SAFETY: this GPU worker is sole submitter to the wgpu direct queue.
        unsafe {
            queue.ExecuteCommandLists(&[Some(command)]);
        }
        // SAFETY: completion fence follows copy and source transition on queue.
        let signal_failed = unsafe { queue.Signal(&completed, 1) }.is_err();
        drop(target);
        Ok(PendingCopy {
            device: device.clone(),
            _owner: gpu.device.clone(),
            _source: source,
            _ready: ready,
            _allocator: allocator,
            _list: list,
            completed,
            lease: Some(submitted),
            destination: Some(destination),
            signal_failed,
        })
    }
}

struct Transition(D3D12_RESOURCE_BARRIER);

impl Transition {
    fn new(
        resource: &ID3D12Resource,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) -> Self {
        Self(D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: ManuallyDrop::new(Some(resource.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        })
    }
}

impl Drop for Transition {
    fn drop(&mut self) {
        // SAFETY: this union always contains a Transition with a cloned COM
        // resource. Releasing that clone exactly once prevents a per-frame leak.
        unsafe {
            let transition = &mut *self.0.Anonymous.Transition;
            ManuallyDrop::drop(&mut transition.pResource);
        }
    }
}

pub(crate) struct PendingCopy {
    device: ID3D12Device,
    _owner: wgpu::Device,
    _source: ID3D12Resource,
    _ready: ID3D12Fence,
    _allocator: ID3D12CommandAllocator,
    _list: ID3D12GraphicsCommandList,
    completed: ID3D12Fence,
    lease: Option<SubmittedLease>,
    destination: Option<wgpu::Texture>,
    signal_failed: bool,
}

impl PendingCopy {
    pub(crate) fn poll(&mut self) -> Result<Option<wgpu::Texture>, RenderError> {
        // SAFETY: fence and device remain live throughout native work.
        let value = unsafe { self.completed.GetCompletedValue() };
        if value == u64::MAX {
            return Err(native("DX12 device removed; frame quarantined"));
        }
        if self.signal_failed {
            // SAFETY: live device removal query; no mutation of queue state.
            if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                return Err(native("DX12 device removed before completion signal"));
            }
            return Ok(None);
        }
        if value < 1 {
            return Ok(None);
        }
        if let Some(lease) = self.lease.take() {
            // SAFETY: fence one follows the final source access and COMMON
            // transition. UINT64_MAX device-removed sentinel was rejected.
            unsafe {
                lease.complete();
            }
        }
        Ok(self.destination.take())
    }
}

impl PendingCopy {
    pub(super) fn retire(&mut self) -> bool {
        // poll returns Err only after native device removal is established;
        // ordinary cancellation never releases producer storage prematurely.
        !matches!(self.poll(), Ok(None))
    }
}

fn native(message: impl Into<String>) -> RenderError {
    RenderError::Native(message.into())
}
fn win_error(error: windows::core::Error) -> RenderError {
    native(error.to_string())
}
