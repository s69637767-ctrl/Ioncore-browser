//! Real-driver acceptance fixture. The producer clears an exportable image on
//! GPU on a separate VkDevice, releases it to EXTERNAL or FOREIGN_EXT and
//! exports a readiness sync_file. CPU
//! readback exists only here, after composition, to verify the resulting pixels.
use std::{
    os::fd::FromRawFd,
    time::{Duration, Instant},
};

use super::*;
use crate::{
    compositor::Compositor,
    lease::{FrameKey, LeasePool, ReleaseStatus},
    native::CopyReaper,
};

#[test]
#[ignore = "requires a hardware Vulkan GPU with DMA-BUF/modifier/sync_file interop"]
fn dma_buf_gpu_copy_preserves_pixels_and_holds_lease() -> Result<(), Box<dyn std::error::Error>> {
    pixel_fixture(ExternalOwner::Foreign)
}

#[test]
#[ignore = "requires a hardware Vulkan GPU with DMA-BUF/modifier/sync_file interop"]
fn external_dma_buf_copy_preserves_pixels_and_holds_lease() -> Result<(), Box<dyn std::error::Error>>
{
    pixel_fixture(ExternalOwner::External)
}

fn pixel_fixture(owner: ExternalOwner) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    runtime.block_on(async {
        let instance = crate::gpu::native_instance();
        let gpu = Gpu::request(&instance, None).await?;
        let producer_gpu = Gpu::request(&instance, None).await?;
        assert_distinct_devices(&producer_gpu, &gpu)?;
        let (_producer, descriptor) = producer(&producer_gpu, owner)?;
        let key = FrameKey {
            session: 1,
            generation: 1,
            frame: 1,
        };
        let pool = LeasePool::new(1);
        let (lease, mut receipt) = pool.try_acquire(key).ok_or("missing lease slot")?;
        // SAFETY: fixture retains the original image, writes only once, exports
        // from this adapter with the declared external ownership/GENERAL state, and
        // provides a real readiness sync_file from the producer submission.
        let frame = unsafe { DmaBufFrame::from_retained(descriptor, lease) };
        let reaper = CopyReaper::new()?;
        let mut copy = reaper.import(frame, &gpu)?.ok_or("copy budget exhausted")?;
        assert_eq!(receipt.status(), ReleaseStatus::InFlight);
        assert!(!receipt.acknowledge(key));
        let deadline = Instant::now() + Duration::from_secs(5);
        let texture = loop {
            if let Some(texture) = copy.poll()? {
                break texture;
            }
            if Instant::now() >= deadline {
                return Err("DMA-BUF copy fence timed out".into());
            }
            std::thread::park_timeout(Duration::from_millis(1));
        };
        assert_eq!(receipt.status(), ReleaseStatus::Complete);
        assert!(receipt.acknowledge(key));
        assert_eq!(pool.outstanding(), 0);

        let output = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("diagnostic composite output"),
            size: texture.size(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let compositor = Compositor::new(&gpu.device, output.format()).await?;
        let binding =
            compositor.bind_source(&gpu.device, &texture.create_view(&Default::default()));
        let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("test-only pixel readback"),
            size: 256 * 16,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        compositor.encode(
            &mut encoder,
            &output.create_view(&Default::default()),
            Some(&binding),
            &gpu.queue,
        );
        encoder.copy_texture_to_buffer(
            output.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: None,
                },
            },
            output.size(),
        );
        gpu.queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        readback.map_async(wgpu::MapMode::Read, .., move |result| {
            let _ = sender.send(result);
        });
        gpu.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_secs(5)),
        })?;
        receiver.recv_timeout(Duration::from_secs(1))??;
        let data = readback.get_mapped_range(..);
        for row in data.as_chunks::<256>().0 {
            for pixel in row[..64].as_chunks::<4>().0 {
                for (actual, expected) in pixel.iter().zip([64u8, 128, 191, 255]) {
                    assert!(
                        actual.abs_diff(expected) <= 1,
                        "import/composite pixel mismatch: {pixel:?}"
                    );
                }
            }
        }
        drop(data);
        readback.unmap();
        if gpu.fault().is_some() || producer_gpu.fault().is_some() {
            return Err("GPU validation fault during import fixture".into());
        }
        Ok(())
    })
}

pub(crate) struct Producer {
    resources: Option<Resources>,
    submitted: bool,
}

#[test]
#[ignore = "requires hardware DMA-BUF/modifier/sync_file interop; performs 64 cancelled imports"]
fn cancelled_imports_reclaim_leases_after_native_fences() -> Result<(), Box<dyn std::error::Error>>
{
    cancellation_fixture(ExternalOwner::Foreign)
}

#[test]
#[ignore = "requires hardware DMA-BUF/modifier/sync_file interop; performs 64 cancelled imports"]
fn cancelled_external_imports_reclaim_leases_after_native_fences()
-> Result<(), Box<dyn std::error::Error>> {
    cancellation_fixture(ExternalOwner::External)
}

fn cancellation_fixture(owner: ExternalOwner) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    runtime.block_on(async {
        let instance = crate::gpu::native_instance();
        let gpu = Gpu::request(&instance, None).await?;
        let producer_gpu = Gpu::request(&instance, None).await?;
        assert_distinct_devices(&producer_gpu, &gpu)?;
        let reaper = CopyReaper::new()?;
        let pool = LeasePool::new(1);
        let mut initial_fds = None;
        for frame_id in 1..=64 {
            let (producer, descriptor) = producer(&producer_gpu, owner)?;
            let key = FrameKey {
                session: 1,
                generation: 1,
                frame: frame_id,
            };
            let (lease, mut receipt) = pool.try_acquire(key).ok_or("pool remained occupied")?;
            // SAFETY: fixture satisfies retention, adapter, layout, ownership
            // and readiness requirements and stays alive until the fence passes.
            let frame = unsafe { DmaBufFrame::from_retained(descriptor, lease) };
            let copy = reaper
                .import(frame, &gpu)?
                .ok_or("native budget remained occupied")?;
            drop(copy); // Exercise cancellation without worker/UI fence waits.
            let deadline = Instant::now() + Duration::from_secs(5);
            while receipt.status() != ReleaseStatus::Complete || reaper.outstanding() != 0 {
                if Instant::now() >= deadline {
                    return Err("cancelled copy was not reclaimed".into());
                }
                std::thread::park_timeout(Duration::from_millis(1));
            }
            assert!(receipt.acknowledge(key));
            assert_eq!(pool.outstanding(), 0);
            drop(producer);
            if initial_fds.is_none() {
                initial_fds = Some(std::fs::read_dir("/proc/self/fd")?.count());
            }
        }
        // Per-frame exported DMA-BUF/sync_file descriptors must all be closed.
        assert_eq!(
            Some(std::fs::read_dir("/proc/self/fd")?.count()),
            initial_fds
        );
        if gpu.fault().is_some() || producer_gpu.fault().is_some() {
            return Err("GPU fault during cancellation soak".into());
        }
        Ok(())
    })
}
impl Drop for Producer {
    fn drop(&mut self) {
        if let Some(resources) = self.resources.take() {
            // SAFETY: diagnostic-only producer owns all native work and runs
            // without a UI. Keep storage alive through consumer error cleanup.
            if self.submitted
                // SAFETY: diagnostic owns the device's native submissions;
                // no UI or concurrent submitter is present during teardown.
                && unsafe { resources.device.device_wait_idle() }
                    .is_err_and(|error| error != vk::Result::ERROR_DEVICE_LOST)
            {
                std::mem::forget(resources);
            }
        }
    }
}

fn assert_distinct_devices(producer: &Gpu, consumer: &Gpu) -> Result<(), RenderError> {
    // SAFETY: both guards only inspect the raw identity of live devices.
    let producer = unsafe { producer.device.as_hal::<wgpu_hal::api::Vulkan>() }
        .ok_or_else(|| native("Vulkan producer required"))?;
    // SAFETY: both guards only inspect the raw identity of live devices.
    let consumer = unsafe { consumer.device.as_hal::<wgpu_hal::api::Vulkan>() }
        .ok_or_else(|| native("Vulkan consumer required"))?;
    assert_ne!(
        producer.raw_device().handle(),
        consumer.raw_device().handle()
    );
    Ok(())
}

pub(crate) fn producer(
    gpu: &Gpu,
    owner: ExternalOwner,
) -> Result<(Producer, DmaBufDescriptor), RenderError> {
    // SAFETY: scoped guard on a live adapter/device, sole submission thread.
    let hal = unsafe { gpu.device.as_hal::<wgpu_hal::api::Vulkan>() }
        .ok_or_else(|| native("Vulkan required"))?;
    for name in EXTENSIONS {
        if !hal.enabled_device_extensions().contains(&name) {
            return Err(native(format!("missing {}", name.to_string_lossy())));
        }
    }
    let device = hal.raw_device().clone();
    let instance = hal.shared_instance().raw_instance();
    let physical = hal.raw_physical_device();
    let family = hal.queue_family_index();
    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
    // SAFETY: live physical device and initialized output pNext chain.
    unsafe {
        instance.get_physical_device_properties2(physical, &mut properties);
    }
    if drm.has_render == 0 {
        return Err(native("DRM render node unavailable"));
    }
    let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
    let mut properties = vk::FormatProperties2::default().push_next(&mut list);
    // SAFETY: two-step modifier query with adequately sized output storage.
    unsafe {
        instance.get_physical_device_format_properties2(
            physical,
            vk::Format::R8G8B8A8_UNORM,
            &mut properties,
        );
    }
    let mut modifiers = vec![
        vk::DrmFormatModifierPropertiesEXT::default();
        list.drm_format_modifier_count as usize
    ];
    list.p_drm_format_modifier_properties = modifiers.as_mut_ptr();
    let mut properties = vk::FormatProperties2::default().push_next(&mut list);
    // SAFETY: vector storage stays live through this synchronous query.
    unsafe {
        instance.get_physical_device_format_properties2(
            physical,
            vk::Format::R8G8B8A8_UNORM,
            &mut properties,
        );
    }
    let modifier = modifiers
        .iter()
        .find(|entry| {
            entry.drm_format_modifier_plane_count == 1
                && entry.drm_format_modifier_tiling_features.contains(
                    vk::FormatFeatureFlags::TRANSFER_SRC | vk::FormatFeatureFlags::TRANSFER_DST,
                )
        })
        .ok_or_else(|| native("no single-plane transfer modifier"))?
        .drm_format_modifier;
    let modifier_values = [modifier];
    let mut modifier_info = vk::ImageDrmFormatModifierListCreateInfoEXT::default()
        .drm_format_modifiers(&modifier_values);
    let mut external = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let image_info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk::Format::R8G8B8A8_UNORM)
        .extent(vk::Extent3D {
            width: 16,
            height: 16,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut external)
        .push_next(&mut modifier_info);
    let mut producer = Producer {
        resources: Some(Resources::new(device.clone(), gpu.device.clone())),
        submitted: false,
    };
    let resources = producer
        .resources
        .as_mut()
        .ok_or_else(|| native("missing fixture resources"))?;
    // SAFETY: all native objects have one RAII owner. The fixture checks native
    // results, binds the dedicated image allocation and records one command list.
    unsafe {
        resources.image = device.create_image(&image_info, None).map_err(vk_error)?;
        let requirements = device.get_image_memory_requirements(resources.image);
        let mut export = vk::ExportMemoryAllocateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(resources.image);
        if requirements.memory_type_bits == 0 {
            return Err(native("no producer memory type"));
        }
        resources.memory = device
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(requirements.size)
                    .memory_type_index(requirements.memory_type_bits.trailing_zeros())
                    .push_next(&mut export)
                    .push_next(&mut dedicated),
                None,
            )
            .map_err(vk_error)?;
        device
            .bind_image_memory(resources.image, resources.memory, 0)
            .map_err(vk_error)?;
        let mut export_semaphore = vk::ExportSemaphoreCreateInfo::default()
            .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        resources.semaphore = device
            .create_semaphore(
                &vk::SemaphoreCreateInfo::default().push_next(&mut export_semaphore),
                None,
            )
            .map_err(vk_error)?;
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
    let memory_fd = ash::khr::external_memory_fd::Device::new(instance, &device);
    // SAFETY: successful export transfers ownership of a fresh fd to the caller.
    let fd = unsafe {
        memory_fd.get_memory_fd(
            &vk::MemoryGetFdInfoKHR::default()
                .memory(resources.memory)
                .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT),
        )
    }
    .map_err(vk_error)?;
    // SAFETY: Vulkan returned a newly owned valid DMA-BUF descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: querying a live modifier image for its sole memory plane layout.
    let layout = unsafe {
        device.get_image_subresource_layout(
            resources.image,
            vk::ImageSubresource::default().aspect_mask(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT),
        )
    };
    // SAFETY: live exclusively owned pool with one primary command buffer.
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
    .ok_or_else(|| native("missing fixture command"))?;
    let range = vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(1);
    let initialize = vk::ImageMemoryBarrier::default()
        .image(resources.image)
        .subresource_range(range)
        .old_layout(vk::ImageLayout::UNDEFINED)
        .new_layout(vk::ImageLayout::GENERAL)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
    let release = vk::ImageMemoryBarrier::default()
        .image(resources.image)
        .subresource_range(range)
        .old_layout(vk::ImageLayout::GENERAL)
        .new_layout(vk::ImageLayout::GENERAL)
        .src_queue_family_index(family)
        .dst_queue_family_index(owner.queue_family())
        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE);
    // SAFETY: first use initializes all texels, then releases to the consumer's
    // documented external layout/ownership; semaphore follows these commands.
    unsafe {
        device
            .begin_command_buffer(command, &vk::CommandBufferBeginInfo::default())
            .map_err(vk_error)?;
        device.cmd_pipeline_barrier(
            command,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::TRANSFER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[initialize],
        );
        device.cmd_clear_color_image(
            command,
            resources.image,
            vk::ImageLayout::GENERAL,
            &vk::ClearColorValue {
                float32: [0.25, 0.5, 0.75, 1.0],
            },
            &[range],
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
        let commands = [command];
        let signals = [resources.semaphore];
        device
            .queue_submit(
                hal.raw_queue(),
                &[vk::SubmitInfo::default()
                    .command_buffers(&commands)
                    .signal_semaphores(&signals)],
                resources.fence,
            )
            .map_err(vk_error)?;
    }
    producer.submitted = true;
    let semaphore_fd = ash::khr::external_semaphore_fd::Device::new(instance, &device);
    // SAFETY: export from an exportable semaphore with a pending signal; the
    // producer submission owns its payload even after SYNC_FD transfers it.
    let ready_fd = unsafe {
        semaphore_fd.get_semaphore_fd(
            &vk::SemaphoreGetFdInfoKHR::default()
                .semaphore(resources.semaphore)
                .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD),
        )
    }
    .map_err(vk_error)?;
    if ready_fd < 0 {
        return Err(native(
            "fixture semaphore completed without an owned sync_file",
        ));
    }
    // SAFETY: successful export returned a fresh owned sync_file fd.
    let ready = unsafe { OwnedFd::from_raw_fd(ready_fd) };
    let descriptor = DmaBufDescriptor {
        adapter: DrmDevice {
            major: drm.render_major,
            minor: drm.render_minor,
        },
        extent: Extent {
            width: 16,
            height: 16,
        },
        format: PixelFormat::Rgba8,
        modifier,
        planes: vec![Plane {
            fd,
            offset: layout.offset,
            stride: u32::try_from(layout.row_pitch).map_err(|error| native(error.to_string()))?,
            size: layout.size,
        }],
        ready_sync_file: ready,
        owner,
    };
    Ok((producer, descriptor))
}
