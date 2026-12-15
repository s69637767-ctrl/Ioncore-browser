//! DMA-BUF import with explicit DRM modifier and sync_file readiness. This code
//! accepts RGBA/BGRA frames in sRGB only. Unsupported layouts fail closed.
//! External images never enter wgpu's UNDEFINED initial-layout tracking: a
//! native GPU copy writes a tracked browser-owned COPY_DST texture instead.

use std::{
    ffi::CStr,
    os::fd::{AsRawFd, IntoRawFd, OwnedFd},
};

use ash::vk;

use super::PixelFormat;
use crate::{
    RenderError,
    gpu::Gpu,
    lease::{FrameLease, SubmittedLease},
    recovery::Extent,
};

const EXTENSIONS: [&CStr; 6] = [
    ash::khr::external_memory_fd::NAME,
    ash::ext::external_memory_dma_buf::NAME,
    ash::ext::image_drm_format_modifier::NAME,
    ash::ext::queue_family_foreign::NAME,
    ash::khr::external_semaphore_fd::NAME,
    ash::ext::physical_device_drm::NAME,
];

pub(crate) fn open_device(
    adapter: &wgpu::Adapter,
    descriptor: &wgpu::DeviceDescriptor<'_>,
) -> Result<(wgpu::Device, wgpu::Queue), RenderError> {
    // SAFETY: the guard is scoped here, no raw object is destroyed or shared
    // with another thread; all features remain those requested by wgpu.
    let hal = unsafe { adapter.as_hal::<wgpu_hal::api::Vulkan>() }
        .ok_or_else(|| native("Vulkan adapter unavailable"))?;
    let instance = hal.shared_instance().raw_instance();
    // SAFETY: physical device belongs to the live instance/adapter guard.
    let supported =
        unsafe { instance.enumerate_device_extension_properties(hal.raw_physical_device()) }
            .map_err(vk_error)?;
    let extra: Vec<_> = EXTENSIONS
        .into_iter()
        .filter(|name| {
            supported.iter().any(|extension| {
                extension
                    .extension_name_as_c_str()
                    .is_ok_and(|value| value == *name)
            })
        })
        .collect();
    // SAFETY: only advertised extensions are added, no features or queues are
    // removed. The resulting device is opened from this exact wgpu adapter.
    let device = unsafe {
        hal.open_with_callback(
            descriptor.required_features,
            &descriptor.memory_hints,
            Some(Box::new(move |args| {
                for extension in extra {
                    if !args.extensions.contains(&extension) {
                        args.extensions.push(extension);
                    }
                }
            })),
        )
    }
    .map_err(|error| native(error.to_string()))?;
    drop(hal);
    // SAFETY: device came from this adapter and its unchanged feature set.
    unsafe { adapter.create_device_from_hal::<wgpu_hal::api::Vulkan>(device, descriptor) }
        .map_err(RenderError::from)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrmDevice {
    pub major: i64,
    pub minor: i64,
}

#[derive(Debug)]
pub struct Plane {
    pub fd: OwnedFd,
    pub offset: u64,
    pub stride: u32,
    pub size: u64,
}

/// Queue family used by the producer's release barrier. The trusted producer
/// must report its actual Vulkan ownership transfer; the window system alone
/// is insufficient to infer it. No arbitrary queue indices cross this API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalOwner {
    External,
    Foreign,
}

impl ExternalOwner {
    fn queue_family(self) -> u32 {
        match self {
            Self::External => vk::QUEUE_FAMILY_EXTERNAL,
            Self::Foreign => vk::QUEUE_FAMILY_FOREIGN_EXT,
        }
    }
}

#[derive(Debug)]
pub struct DmaBufDescriptor {
    pub adapter: DrmDevice,
    pub extent: Extent,
    pub format: PixelFormat,
    pub modifier: u64,
    pub planes: Vec<Plane>,
    pub ready_sync_file: OwnedFd,
    pub owner: ExternalOwner,
}

#[derive(Debug)]
pub struct DmaBufFrame {
    descriptor: DmaBufDescriptor,
    lease: FrameLease,
}

impl DmaBufFrame {
    pub(crate) fn key(&self) -> crate::lease::FrameKey {
        self.lease.key()
    }
    /// # Safety
    /// A trusted CEF producer must retain the original capture buffer until its
    /// matching ProducerReceipt permits release. Descriptors describe that
    /// exact image, in sRGB, on the stated DRM render node, exported in GENERAL
    /// layout with the declared External/Foreign ownership. ready_sync_file must
    /// signal after all producer writes and ownership release, on all producer queues.
    pub unsafe fn from_retained(descriptor: DmaBufDescriptor, lease: FrameLease) -> Self {
        Self { descriptor, lease }
    }

    /// Must be called on the sole GPU submission worker. This method submits
    /// native work onto wgpu's queue; concurrent queue submissions are forbidden.
    pub(crate) fn import(self, gpu: &Gpu) -> Result<PendingCopy, RenderError> {
        let Self { descriptor, lease } = self;
        validate(&descriptor, gpu)?;
        // SAFETY: guard is local; borrowed handles are not destroyed. The GPU
        // worker exclusively owns queue submission, including this native copy.
        let hal = unsafe { gpu.device.as_hal::<wgpu_hal::api::Vulkan>() }
            .ok_or_else(|| native("not a Vulkan device"))?;
        for extension in EXTENSIONS {
            if !hal.enabled_device_extensions().contains(&extension) {
                return Err(native(format!(
                    "missing extension {}",
                    extension.to_string_lossy()
                )));
            }
        }
        let device = hal.raw_device().clone();
        let instance = hal.shared_instance().raw_instance();
        let physical = hal.raw_physical_device();
        let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
        let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
        // SAFETY: pNext output structures live throughout the synchronous call.
        unsafe {
            instance.get_physical_device_properties2(physical, &mut props);
        }
        if drm.has_render == 0
            || descriptor.adapter
                != (DrmDevice {
                    major: drm.render_major,
                    minor: drm.render_minor,
                })
        {
            return Err(native("DMA-BUF adapter identity mismatch"));
        }
        let format = match descriptor.format {
            PixelFormat::Bgra8 => vk::Format::B8G8R8A8_UNORM,
            PixelFormat::Rgba8 => vk::Format::R8G8B8A8_UNORM,
        };
        check_format(instance, physical, &descriptor, format)?;
        let layouts: Vec<_> = descriptor
            .planes
            .iter()
            .map(|plane| vk::SubresourceLayout {
                offset: plane.offset,
                // The descriptor size validates the exported plane, but Vulkan
                // requires zero here (VUID size-02267) and derives its own size.
                size: 0,
                row_pitch: u64::from(plane.stride),
                ..Default::default()
            })
            .collect();
        let mut modifier = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(descriptor.modifier)
            .plane_layouts(&layouts);
        let mut external = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width: descriptor.extent.width,
                height: descriptor.extent.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk::ImageUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut external)
            .push_next(&mut modifier);
        let mut resources = Resources::new(device.clone(), gpu.device.clone());
        // SAFETY: format/modifier/planes validated above, ownership remains with
        // this scope until a fence-backed PendingCopy takes responsibility.
        resources.image = unsafe { device.create_image(&image_info, None) }.map_err(vk_error)?;
        let mut dedicated_requirements = vk::MemoryDedicatedRequirements::default();
        let mut requirements =
            vk::MemoryRequirements2::default().push_next(&mut dedicated_requirements);
        // SAFETY: image is a live object created by this device.
        unsafe {
            device.get_image_memory_requirements2(
                &vk::ImageMemoryRequirementsInfo2::default().image(resources.image),
                &mut requirements,
            );
        }
        let memory_fd = ash::khr::external_memory_fd::Device::new(instance, &device);
        let fd = descriptor.planes[0].fd.try_clone()?;
        let mut fd_properties = vk::MemoryFdPropertiesKHR::default();
        // SAFETY: a live DMA-BUF fd remains owned until a successful allocation.
        unsafe {
            memory_fd.get_memory_fd_properties(
                vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                fd.as_raw_fd(),
                &mut fd_properties,
            )
        }
        .map_err(vk_error)?;
        let type_bits =
            requirements.memory_requirements.memory_type_bits & fd_properties.memory_type_bits;
        if type_bits == 0 {
            return Err(native("no compatible external memory type"));
        }
        let mut fd_info = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
            .fd(fd.as_raw_fd());
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(resources.image);
        let allocation = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.memory_requirements.size)
            .memory_type_index(type_bits.trailing_zeros())
            .push_next(&mut fd_info)
            .push_next(&mut dedicated);
        // SAFETY: requirements from the imported image and fd properties agree;
        // dedicated allocation binds only this image. Success consumes fd.
        resources.memory =
            unsafe { device.allocate_memory(&allocation, None) }.map_err(vk_error)?;
        let _consumed = fd.into_raw_fd();
        // SAFETY: dedicated image/memory were created on the same device.
        unsafe { device.bind_image_memory(resources.image, resources.memory, 0) }
            .map_err(vk_error)?;
        // SAFETY: a fresh binary semaphore is exclusively owned by resources.
        resources.semaphore =
            unsafe { device.create_semaphore(&Default::default(), None) }.map_err(vk_error)?;
        let semaphore_fd = ash::khr::external_semaphore_fd::Device::new(instance, &device);
        let ready = descriptor.ready_sync_file;
        // SAFETY: temporary sync_file payload is transferred only on success.
        unsafe {
            semaphore_fd.import_semaphore_fd(
                &vk::ImportSemaphoreFdInfoKHR::default()
                    .semaphore(resources.semaphore)
                    .flags(vk::SemaphoreImportFlags::TEMPORARY)
                    .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
                    .fd(ready.as_raw_fd()),
            )
        }
        .map_err(vk_error)?;
        let _consumed = ready.into_raw_fd();
        let family = hal.queue_family_index();
        // SAFETY: dedicated command pool/fence belong exclusively to this copy.
        unsafe {
            resources.pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default().queue_family_index(family),
                    None,
                )
                .map_err(vk_error)?;
            resources.fence = device
                .create_fence(&Default::default(), None)
                .map_err(vk_error)?;
        }
        let destination = super::copy_destination(
            &gpu.device,
            &gpu.queue,
            descriptor.extent,
            descriptor.format,
        );
        // SAFETY: the destination is a live Vulkan texture, owned by wgpu.
        let target = unsafe { destination.as_hal::<wgpu_hal::api::Vulkan>() }
            .ok_or_else(|| native("destination backend mismatch"))?;
        // SAFETY: no resource is destroyed while either native or wgpu work is pending.
        let target_image = unsafe { target.raw_handle() };
        // SAFETY: pool is live and only this thread records its command buffer.
        let command = unsafe {
            device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(resources.pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
        }
        .map_err(vk_error)?
        .into_iter()
        .next()
        .ok_or_else(|| native("no command buffer returned"))?;
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .level_count(1)
            .layer_count(1);
        let acquire = vk::ImageMemoryBarrier::default()
            .image(resources.image)
            .subresource_range(range)
            .old_layout(vk::ImageLayout::GENERAL)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .src_queue_family_index(descriptor.owner.queue_family())
            .dst_queue_family_index(family)
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ);
        let release = vk::ImageMemoryBarrier::default()
            .image(resources.image)
            .subresource_range(range)
            .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(family)
            .dst_queue_family_index(descriptor.owner.queue_family())
            .src_access_mask(vk::AccessFlags::TRANSFER_READ)
            .dst_access_mask(vk::AccessFlags::empty());
        let layers = vk::ImageSubresourceLayers::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .layer_count(1);
        let region = vk::ImageCopy::default()
            .src_subresource(layers)
            .dst_subresource(layers)
            .extent(vk::Extent3D {
                width: descriptor.extent.width,
                height: descriptor.extent.height,
                depth: 1,
            });
        // SAFETY: acquire/release match the producer contract. The wgpu target
        // was initialized and transitioned to COPY_DST on this same VkQueue.
        unsafe {
            device
                .begin_command_buffer(
                    command,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(vk_error)?;
            device.cmd_pipeline_barrier(
                command,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[acquire],
            );
            device.cmd_copy_image(
                command,
                resources.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                target_image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
            );
            device.cmd_pipeline_barrier(
                command,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[release],
            );
            device.end_command_buffer(command).map_err(vk_error)?;
        }
        drop(target);
        let waits = [resources.semaphore];
        let stages = [vk::PipelineStageFlags::TRANSFER];
        let commands = [command];
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(&waits)
            .wait_dst_stage_mask(&stages)
            .command_buffers(&commands);
        let submitted = lease.begin_submission();
        // SAFETY: this worker is the sole submitter; all resources and the lease
        // remain alive through fence completion, including on cancellation.
        unsafe { device.queue_submit(hal.raw_queue(), &[submit], resources.fence) }
            .map_err(vk_error)?;
        Ok(PendingCopy {
            resources: Some(resources),
            lease: Some(submitted),
            destination: Some(destination),
        })
    }
}

fn validate(descriptor: &DmaBufDescriptor, gpu: &Gpu) -> Result<(), RenderError> {
    let limit = gpu.device.limits().max_texture_dimension_2d;
    if descriptor.extent.is_empty()
        || descriptor.extent.width > limit
        || descriptor.extent.height > limit
        || descriptor.planes.is_empty()
        || descriptor.planes.len() > 4
    {
        return Err(native("invalid DMA-BUF dimensions or plane count"));
    }
    // All modifier planes must refer to one backing allocation. Multi-object
    // disjoint images require a separate import path and are rejected here.
    let mut identity = None;
    for plane in &descriptor.planes {
        if plane.stride == 0 || plane.size == 0 || plane.offset.checked_add(plane.size).is_none() {
            return Err(native("invalid plane layout"));
        }
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: fstat writes the complete output on success; fd is owned.
        if unsafe { libc::fstat(plane.fd.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: fstat succeeded and initialized stat.
        let stat = unsafe { stat.assume_init() };
        let current = (stat.st_dev, stat.st_ino);
        if identity.is_some_and(|previous| previous != current) {
            return Err(native("disjoint DMA-BUF allocations are unsupported"));
        }
        identity = Some(current);
    }
    Ok(())
}

fn check_format(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    descriptor: &DmaBufDescriptor,
    format: vk::Format,
) -> Result<(), RenderError> {
    let mut modifier_info = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
        .drm_format_modifier(descriptor.modifier)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let info = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(format)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::TRANSFER_SRC)
        .push_next(&mut modifier_info)
        .push_next(&mut external);
    let mut external_props = vk::ExternalImageFormatProperties::default();
    let mut props = vk::ImageFormatProperties2::default().push_next(&mut external_props);
    // SAFETY: live physical device and initialized input/output pNext chains.
    unsafe { instance.get_physical_device_image_format_properties2(physical, &info, &mut props) }
        .map_err(vk_error)?;
    if !external_props
        .external_memory_properties
        .external_memory_features
        .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
    {
        return Err(native("format/modifier is not importable"));
    }
    let mut modifiers = vk::DrmFormatModifierPropertiesListEXT::default();
    let mut formats = vk::FormatProperties2::default().push_next(&mut modifiers);
    // SAFETY: first query obtains count, second uses an adequately sized output.
    unsafe {
        instance.get_physical_device_format_properties2(physical, format, &mut formats);
    }
    let mut entries = vec![
        vk::DrmFormatModifierPropertiesEXT::default();
        modifiers.drm_format_modifier_count as usize
    ];
    modifiers.p_drm_format_modifier_properties = entries.as_mut_ptr();
    let mut formats = vk::FormatProperties2::default().push_next(&mut modifiers);
    // SAFETY: vector stays allocated throughout the synchronous driver call.
    unsafe {
        instance.get_physical_device_format_properties2(physical, format, &mut formats);
    }
    if !entries.iter().any(|entry| {
        entry.drm_format_modifier == descriptor.modifier
            && entry.drm_format_modifier_plane_count as usize == descriptor.planes.len()
    }) {
        return Err(native("DRM modifier plane count mismatch"));
    }
    Ok(())
}

pub(crate) struct PendingCopy {
    resources: Option<Resources>,
    lease: Option<SubmittedLease>,
    destination: Option<wgpu::Texture>,
}

impl PendingCopy {
    pub(crate) fn poll(&mut self) -> Result<Option<wgpu::Texture>, RenderError> {
        let Some(resources) = &self.resources else {
            return Ok(None);
        };
        // SAFETY: resources exclusively owns the submitted fence and device.
        if !unsafe { resources.device.get_fence_status(resources.fence) }.map_err(vk_error)? {
            return Ok(None);
        }
        if let Some(lease) = self.lease.take() {
            // SAFETY: successful native fence proves the copy and external
            // release completed. Later rendering uses only the owned texture.
            unsafe {
                lease.complete();
            }
        }
        self.resources = None;
        Ok(self.destination.take())
    }
}

impl PendingCopy {
    pub(super) fn retire(&mut self) -> bool {
        let Some(resources) = &self.resources else {
            return true;
        };
        // SAFETY: exclusively owned live native fence, read-only status query.
        match unsafe { resources.device.get_fence_status(resources.fence) } {
            Ok(true) => {
                let _ = self.poll();
                true
            }
            Err(vk::Result::ERROR_DEVICE_LOST) => {
                // Device loss permits native cleanup, but does not authorize
                // producer reuse. Dropping SubmittedLease quarantines storage.
                self.lease = None;
                true
            }
            _ => false,
        }
    }
}

struct Resources {
    device: ash::Device,
    _owner: wgpu::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    semaphore: vk::Semaphore,
    pool: vk::CommandPool,
    fence: vk::Fence,
}

impl Resources {
    fn new(device: ash::Device, owner: wgpu::Device) -> Self {
        Self {
            device,
            _owner: owner,
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            semaphore: vk::Semaphore::null(),
            pool: vk::CommandPool::null(),
            fence: vk::Fence::null(),
        }
    }
}

impl Drop for Resources {
    fn drop(&mut self) {
        // SAFETY: before submit this scope is sole owner; after submit only
        // fence-success or device-loss teardown reaches resource destruction.
        unsafe {
            self.device.destroy_command_pool(self.pool, None);
            self.device.destroy_fence(self.fence, None);
            self.device.destroy_semaphore(self.semaphore, None);
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}

fn native(message: impl Into<String>) -> RenderError {
    RenderError::Native(message.into())
}
fn vk_error(error: vk::Result) -> RenderError {
    native(format!("Vulkan: {error:?}"))
}

#[cfg(test)]
pub(crate) mod tests;
