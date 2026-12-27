//! The shared images and the copy into them: a ring of exportable dmabuf images of the captured swapchain's
//! size and format, and per swapchain image the commands and semaphores of one copy.

use alloc::vec::Vec;
use core::ffi::{CStr, c_void};
use core::ptr::null;

use vulkanalia_sys as vk;
use vulkanalia_sys::Handle;
use vulkanalia_sys::layer::PFN_vkSetDeviceLoaderData;

use crate::link::Link;
use crate::next::{InstanceData, Swapchain, functions};
use crate::protocol::{self, Msg, SLOTS};

functions!(
    /// The device functions a copy takes.
    CopyFunctions {
        create_image: PFN_vkCreateImage = c"vkCreateImage",
        destroy_image: PFN_vkDestroyImage = c"vkDestroyImage",
        image_memory_requirements: PFN_vkGetImageMemoryRequirements = c"vkGetImageMemoryRequirements",
        allocate_memory: PFN_vkAllocateMemory = c"vkAllocateMemory",
        free_memory: PFN_vkFreeMemory = c"vkFreeMemory",
        bind_image_memory: PFN_vkBindImageMemory = c"vkBindImageMemory",
        image_layout: PFN_vkGetImageSubresourceLayout = c"vkGetImageSubresourceLayout",
        create_pool: PFN_vkCreateCommandPool = c"vkCreateCommandPool",
        destroy_pool: PFN_vkDestroyCommandPool = c"vkDestroyCommandPool",
        allocate_commands: PFN_vkAllocateCommandBuffers = c"vkAllocateCommandBuffers",
        create_fence: PFN_vkCreateFence = c"vkCreateFence",
        destroy_fence: PFN_vkDestroyFence = c"vkDestroyFence",
        wait_for_fences: PFN_vkWaitForFences = c"vkWaitForFences",
        reset_fences: PFN_vkResetFences = c"vkResetFences",
        create_semaphore: PFN_vkCreateSemaphore = c"vkCreateSemaphore",
        destroy_semaphore: PFN_vkDestroySemaphore = c"vkDestroySemaphore",
        begin_commands: PFN_vkBeginCommandBuffer = c"vkBeginCommandBuffer",
        end_commands: PFN_vkEndCommandBuffer = c"vkEndCommandBuffer",
        barrier: PFN_vkCmdPipelineBarrier = c"vkCmdPipelineBarrier",
        copy_image: PFN_vkCmdCopyImage = c"vkCmdCopyImage",
        submit: PFN_vkQueueSubmit = c"vkQueueSubmit",
        memory_fd: PFN_vkGetMemoryFdKHR = c"vkGetMemoryFdKHR",
        semaphore_fd: PFN_vkGetSemaphoreFdKHR = c"vkGetSemaphoreFdKHR",
        image_modifier: PFN_vkGetImageDrmFormatModifierPropertiesEXT = c"vkGetImageDrmFormatModifierPropertiesEXT",
    }
);

/// A device that can share images, and what the copy needs of it and its GPU.
pub struct Gpu {
    device: vk::Device,
    fns: CopyFunctions,
    set_loader_data: Option<PFN_vkSetDeviceLoaderData>,
    physical: vk::PhysicalDevice,
    memory: vk::PhysicalDeviceMemoryProperties,
    format_properties2: vk::PFN_vkGetPhysicalDeviceFormatProperties2,
    image_format_properties2: vk::PFN_vkGetPhysicalDeviceImageFormatProperties2,
    pub uuid: [u8; 16],
}

impl Gpu {
    /// # Safety
    /// `device` was created from `physical` of `instance` with the sharing extensions; `load` returns its
    /// functions.
    pub unsafe fn new(
        instance: &InstanceData,
        physical: vk::PhysicalDevice,
        device: vk::Device,
        load: &impl Fn(&CStr) -> vk::PFN_vkVoidFunction,
        set_loader_data: Option<PFN_vkSetDeviceLoaderData>,
    ) -> Option<Gpu> {
        let mut ids = vk::PhysicalDeviceIDProperties::default();
        let mut properties = vk::PhysicalDeviceProperties2 {
            next: (&mut ids as *mut vk::PhysicalDeviceIDProperties).cast(),
            ..Default::default()
        };
        let mut memory = vk::PhysicalDeviceMemoryProperties::default();
        // SAFETY: the instance's own physical device
        unsafe {
            (instance.properties2?)(physical, &mut properties);
            (instance.memory)(physical, &mut memory);
        }
        let mut uuid = [0; 16];
        for (out, &b) in uuid.iter_mut().zip(ids.device_uuid.iter()) {
            *out = b;
        }
        Some(Gpu {
            device,
            fns: CopyFunctions::load(load)?,
            set_loader_data,
            physical,
            memory,
            format_properties2: instance.format_properties2?,
            image_format_properties2: instance.image_format_properties2?,
            uuid,
        })
    }
}

/// The format of the shared image for a swapchain format, and its DRM fourcc. The sRGB formats share as
/// their linear twins: a copy keeps the bytes.
fn shared_format(format: vk::Format) -> Option<(vk::Format, u32)> {
    let code = |c: &[u8; 4]| u32::from_le_bytes(*c);
    Some(match format {
        vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB => (vk::Format::B8G8R8A8_UNORM, code(b"AR24")),
        vk::Format::R8G8B8A8_UNORM | vk::Format::R8G8B8A8_SRGB => (vk::Format::R8G8B8A8_UNORM, code(b"AB24")),
        vk::Format::A2R10G10B10_UNORM_PACK32 => (format, code(b"AR30")),
        vk::Format::A2B10G10R10_UNORM_PACK32 => (format, code(b"AB30")),
        vk::Format::R16G16B16A16_SFLOAT => (format, code(b"AB4H")),
        _ => return None,
    })
}

fn check(result: vk::Result) -> Result<(), vk::Result> {
    if result == vk::Result::SUCCESS { Ok(()) } else { Err(result) }
}

/// One copy per swapchain image, reused when the image is presented again.
#[derive(Clone, Copy)]
struct Slot {
    commands: vk::CommandBuffer,
    fence: vk::Fence,
    /// The present waits on this.
    present: vk::Semaphore,
    /// Exported as the sync fd Nightcap waits on.
    export: vk::Semaphore,
}

/// An image of the ring.
#[derive(Clone, Copy)]
struct Shared {
    image: vk::Image,
    memory: vk::DeviceMemory,
    /// The image's dmabuf, kept so a reconnected Nightcap can have it again.
    fd: i32,
    modifier: u64,
    stride: u32,
    offset: u32,
}

/// Where a copy goes, and when its frame was presented.
pub struct Target {
    pub slot: usize,
    pub presented_us: i64,
}

pub struct Capture {
    pub device: vk::Device,
    pub swapchain: vk::SwapchainKHR,
    extent: vk::Extent2D,
    color_space: vk::ColorSpaceKHR,
    format: vk::Format,
    fourcc: u32,
    /// Each made when Nightcap first asks for it.
    images: [Option<Shared>; SLOTS],
    pool: vk::CommandPool,
    slots: Vec<Option<Slot>>,
}

impl Capture {
    pub fn new(gpu: &Gpu, swapchain: &Swapchain, family: u32) -> Option<Capture> {
        let (format, fourcc) = shared_format(swapchain.format)?;
        let mut capture = Capture {
            device: gpu.device,
            swapchain: swapchain.handle,
            extent: swapchain.extent,
            color_space: swapchain.color_space,
            format,
            fourcc,
            images: [None; SLOTS],
            pool: vk::CommandPool::null(),
            slots: swapchain.images.iter().map(|_| None).collect(),
        };
        let pool = vk::CommandPoolCreateInfo {
            flags: vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER,
            queue_family_index: family,
            ..Default::default()
        };
        // SAFETY: a valid create info on a valid device
        let made = unsafe { (gpu.fns.create_pool)(gpu.device, &pool, null(), &mut capture.pool) };
        check(made).ok()?;
        Some(capture)
    }

    /// The image of `slot`, made if it isn't there yet.
    fn shared(&mut self, gpu: &Gpu, slot: usize) -> Result<Shared, vk::Result> {
        if let Some(shared) = self.images[slot] {
            return Ok(shared);
        }
        let mut shared = Shared {
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            fd: -1,
            modifier: 0,
            stride: 0,
            offset: 0,
        };
        // SAFETY: the device is valid; what is made is destroyed here or by `destroy`
        unsafe {
            match self.make_image(gpu, &mut shared) {
                Ok(()) => {
                    self.images[slot] = Some(shared);
                    Ok(shared)
                }
                Err(e) => {
                    free(gpu, &shared);
                    Err(e)
                }
            }
        }
    }

    unsafe fn make_image(&self, gpu: &Gpu, shared: &mut Shared) -> Result<(), vk::Result> {
        let format = self.format;
        let modifiers = modifiers(gpu, format);
        if modifiers.is_empty() {
            return Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED);
        }
        let (f, device) = (&gpu.fns, gpu.device);
        // SAFETY: valid create infos on a valid device
        unsafe {
            let mut list = vk::ImageDrmFormatModifierListCreateInfoEXT {
                drm_format_modifier_count: modifiers.len() as u32,
                drm_format_modifiers: modifiers.as_ptr(),
                ..Default::default()
            };
            let external = vk::ExternalMemoryImageCreateInfo {
                next: (&mut list as *mut vk::ImageDrmFormatModifierListCreateInfoEXT).cast(),
                handle_types: vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                ..Default::default()
            };
            let info = vk::ImageCreateInfo {
                next: (&external as *const vk::ExternalMemoryImageCreateInfo).cast(),
                image_type: vk::ImageType::_2D,
                format,
                extent: vk::Extent3D { width: self.extent.width, height: self.extent.height, depth: 1 },
                mip_levels: 1,
                array_layers: 1,
                samples: vk::SampleCountFlags::_1,
                tiling: vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT,
                usage: vk::ImageUsageFlags::TRANSFER_DST,
                ..Default::default()
            };
            check((f.create_image)(device, &info, null(), &mut shared.image))?;

            let mut requirements = vk::MemoryRequirements::default();
            (f.image_memory_requirements)(device, shared.image, &mut requirements);
            let types = &gpu.memory.memory_types;
            let count = gpu.memory.memory_type_count as usize;
            let usable = |i: usize| requirements.memory_type_bits & (1 << i) != 0;
            let index = (0..count)
                .find(|&i| usable(i) && types[i].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL))
                .or_else(|| (0..count).find(|&i| usable(i)))
                .ok_or(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)?;
            let dedicated = vk::MemoryDedicatedAllocateInfo { image: shared.image, ..Default::default() };
            let export = vk::ExportMemoryAllocateInfo {
                next: (&dedicated as *const vk::MemoryDedicatedAllocateInfo).cast(),
                handle_types: vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                ..Default::default()
            };
            let allocate = vk::MemoryAllocateInfo {
                next: (&export as *const vk::ExportMemoryAllocateInfo).cast(),
                allocation_size: requirements.size,
                memory_type_index: index as u32,
                ..Default::default()
            };
            check((f.allocate_memory)(device, &allocate, null(), &mut shared.memory))?;
            check((f.bind_image_memory)(device, shared.image, shared.memory, 0))?;

            let get_fd = vk::MemoryGetFdInfoKHR {
                memory: shared.memory,
                handle_type: vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                ..Default::default()
            };
            check((f.memory_fd)(device, &get_fd, &mut shared.fd))?;
            let mut chosen = vk::ImageDrmFormatModifierPropertiesEXT::default();
            check((f.image_modifier)(device, shared.image, &mut chosen))?;
            shared.modifier = chosen.drm_format_modifier;
            let plane = vk::ImageSubresource {
                aspect_mask: vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
                mip_level: 0,
                array_layer: 0,
            };
            let mut layout = vk::SubresourceLayout::default();
            (f.image_layout)(device, shared.image, &plane, &mut layout);
            shared.stride = layout.row_pitch as u32;
            shared.offset = layout.offset as u32;
        }
        Ok(())
    }

    fn slot(&mut self, gpu: &Gpu, index: usize) -> Result<Slot, vk::Result> {
        let (pool, device, f) = (self.pool, gpu.device, &gpu.fns);
        let slot = self.slots.get_mut(index).ok_or(vk::Result::ERROR_UNKNOWN)?;
        if let Some(slot) = slot {
            return Ok(*slot);
        }
        // SAFETY: valid create infos on a valid device
        unsafe {
            let allocate =
                vk::CommandBufferAllocateInfo { command_pool: pool, command_buffer_count: 1, ..Default::default() };
            let mut commands = vk::CommandBuffer::null();
            check((f.allocate_commands)(device, &allocate, &mut commands))?;
            // a dispatchable handle made inside a layer needs the loader's dispatch table
            if let Some(set) = gpu.set_loader_data {
                check(set(device, commands.as_raw() as *mut c_void))?;
            }
            let signaled = vk::FenceCreateInfo { flags: vk::FenceCreateFlags::SIGNALED, ..Default::default() };
            let mut new = Slot {
                commands,
                fence: vk::Fence::null(),
                present: vk::Semaphore::null(),
                export: vk::Semaphore::null(),
            };
            check((f.create_fence)(device, &signaled, null(), &mut new.fence))?;
            let plain = vk::SemaphoreCreateInfo::default();
            check((f.create_semaphore)(device, &plain, null(), &mut new.present))?;
            let export = vk::ExportSemaphoreCreateInfo {
                handle_types: vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD,
                ..Default::default()
            };
            let exported = vk::SemaphoreCreateInfo {
                next: (&export as *const vk::ExportSemaphoreCreateInfo).cast(),
                ..Default::default()
            };
            check((f.create_semaphore)(device, &exported, null(), &mut new.export))?;
            *slot = Some(new);
            Ok(new)
        }
    }

    /// Copies swapchain image `source` (number `index`) into the target's image and tells Nightcap. Returns
    /// the semaphore the present must wait on instead of `waits`.
    ///
    /// # Safety
    /// Called within `vkQueuePresentKHR` on `queue`, with the image being presented and the present's
    /// semaphores.
    pub unsafe fn copy(
        &mut self,
        gpu: &Gpu,
        queue: vk::Queue,
        (source, index): (vk::Image, usize),
        waits: &[vk::Semaphore],
        target: Target,
        link: &mut Link,
    ) -> Option<vk::Semaphore> {
        let shared = self.shared(gpu, target.slot).ok()?;
        let (image, extent) = (shared.image, self.extent);
        let slot = self.slot(gpu, index).ok()?;
        let (device, f) = (gpu.device, &gpu.fns);
        // SAFETY: the slot's objects are idle once its fence is signaled; the image is ours
        unsafe {
            check((f.wait_for_fences)(device, 1, &slot.fence, vk::TRUE, 1_000_000_000)).ok()?;
            let begin = vk::CommandBufferBeginInfo {
                flags: vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT,
                ..Default::default()
            };
            check((f.begin_commands)(slot.commands, &begin)).ok()?;
            use vk::AccessFlags as A;
            use vk::ImageLayout as L;
            use vk::PipelineStageFlags as S;
            let barrier = |image, from, to, src, dst| vk::ImageMemoryBarrier {
                src_access_mask: src,
                dst_access_mask: dst,
                old_layout: from,
                new_layout: to,
                src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                image,
                subresource_range: vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                },
                ..Default::default()
            };
            let pipeline_barrier = |from, to, barriers: &[vk::ImageMemoryBarrier; 2]| {
                (f.barrier)(
                    slot.commands,
                    from,
                    to,
                    vk::DependencyFlags::empty(),
                    0,
                    null(),
                    0,
                    null(),
                    2,
                    barriers.as_ptr(),
                )
            };
            pipeline_barrier(
                S::ALL_COMMANDS,
                S::TRANSFER,
                &[
                    barrier(source, L::PRESENT_SRC_KHR, L::TRANSFER_SRC_OPTIMAL, A::MEMORY_WRITE, A::TRANSFER_READ),
                    barrier(image, L::UNDEFINED, L::GENERAL, A::empty(), A::TRANSFER_WRITE),
                ],
            );
            let layers = vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            };
            let region = vk::ImageCopy {
                src_subresource: layers,
                dst_subresource: layers,
                extent: vk::Extent3D { width: extent.width, height: extent.height, depth: 1 },
                ..Default::default()
            };
            (f.copy_image)(slot.commands, source, L::TRANSFER_SRC_OPTIMAL, image, L::GENERAL, 1, &region);
            pipeline_barrier(
                S::TRANSFER,
                S::ALL_COMMANDS,
                &[
                    barrier(source, L::TRANSFER_SRC_OPTIMAL, L::PRESENT_SRC_KHR, A::TRANSFER_READ, A::MEMORY_READ),
                    barrier(image, L::GENERAL, L::GENERAL, A::TRANSFER_WRITE, A::MEMORY_READ),
                ],
            );
            check((f.end_commands)(slot.commands)).ok()?;

            let stages: Vec<_> = waits.iter().map(|_| S::ALL_COMMANDS).collect();
            let signals = [slot.present, slot.export];
            let submit = vk::SubmitInfo {
                wait_semaphore_count: waits.len() as u32,
                wait_semaphores: waits.as_ptr(),
                wait_dst_stage_mask: stages.as_ptr(),
                command_buffer_count: 1,
                command_buffers: &slot.commands,
                signal_semaphore_count: 2,
                signal_semaphores: signals.as_ptr(),
                ..Default::default()
            };
            check((f.reset_fences)(device, 1, &slot.fence)).ok()?;
            check((f.submit)(queue, 1, &submit, slot.fence)).ok()?;

            // the app's semaphores are consumed now: whatever goes wrong, the present waits on ours
            let mut sync = -1;
            let get_fd = vk::SemaphoreGetFdInfoKHR {
                semaphore: slot.export,
                handle_type: vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD,
                ..Default::default()
            };
            if (f.semaphore_fd)(device, &get_fd, &mut sync) != vk::Result::SUCCESS {
                // no sync fd: Nightcap may only read once the copy is done
                let _ = (f.wait_for_fences)(device, 1, &slot.fence, vk::TRUE, 1_000_000_000);
                sync = -1;
            }
            self.send(link, &shared, &target, sync);
            if sync >= 0 {
                libc::close(sync);
            }
        }
        Some(slot.present)
    }

    /// Tells Nightcap about the frame (and first about its image, if it hasn't got it).
    fn send(&self, link: &mut Link, shared: &Shared, target: &Target, sync: i32) {
        let slot = target.slot as u32;
        if link.textures_sent & (1 << slot) == 0 {
            let mut msg = Msg::new(protocol::TEXTURE);
            msg.slot = slot;
            msg.width = self.extent.width;
            msg.height = self.extent.height;
            msg.fourcc = self.fourcc;
            msg.modifier = shared.modifier;
            msg.stride = shared.stride;
            msg.offset = shared.offset;
            msg.color_space = self.color_space.as_raw() as u32;
            link.send(&msg, Some(shared.fd));
            link.textures_sent |= 1 << slot;
        }
        let mut msg = Msg::new(protocol::FRAME);
        msg.slot = slot;
        msg.time_us = target.presented_us;
        link.send(&msg, (sync >= 0).then_some(sync));
        link.requests.done(target.slot);
    }

    /// Frees everything, once the copies still running are done.
    pub fn destroy(self, gpu: &Gpu) {
        let (device, f) = (gpu.device, &gpu.fns);
        // SAFETY: made on this device; null handles are allowed to be destroyed
        unsafe {
            for slot in self.slots.iter().flatten() {
                let _ = (f.wait_for_fences)(device, 1, &slot.fence, vk::TRUE, 1_000_000_000);
                (f.destroy_fence)(device, slot.fence, null());
                (f.destroy_semaphore)(device, slot.present, null());
                (f.destroy_semaphore)(device, slot.export, null());
            }
            (f.destroy_pool)(device, self.pool, null());
            for shared in self.images.iter().flatten() {
                free(gpu, shared);
            }
        }
    }
}

/// # Safety
/// `shared` was made on this GPU's device and no copy into it is running.
unsafe fn free(gpu: &Gpu, shared: &Shared) {
    // SAFETY: as above; null handles are allowed to be destroyed
    unsafe {
        (gpu.fns.destroy_image)(gpu.device, shared.image, null());
        (gpu.fns.free_memory)(gpu.device, shared.memory, null());
        if shared.fd >= 0 {
            libc::close(shared.fd);
        }
    }
}

/// The DRM format modifiers the GPU can copy into and share for `format`: single-plane, tiled ones if it has
/// any (a linear dmabuf doesn't import as a 2D texture on NVIDIA).
fn modifiers(gpu: &Gpu, format: vk::Format) -> Vec<u64> {
    // SAFETY: the two-call pattern with an array of the reported size
    let all = unsafe {
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut properties = vk::FormatProperties2 {
            next: (&mut list as *mut vk::DrmFormatModifierPropertiesListEXT).cast(),
            ..Default::default()
        };
        (gpu.format_properties2)(gpu.physical, format, &mut properties);
        let mut all = Vec::new();
        all.resize(list.drm_format_modifier_count as usize, vk::DrmFormatModifierPropertiesEXT::default());
        list.drm_format_modifier_properties = all.as_mut_ptr();
        properties.next = (&mut list as *mut vk::DrmFormatModifierPropertiesListEXT).cast();
        (gpu.format_properties2)(gpu.physical, format, &mut properties);
        all
    };
    let usable = all.iter().filter(|m| {
        m.drm_format_modifier_plane_count == 1
            && m.drm_format_modifier_tiling_features.contains(vk::FormatFeatureFlags::TRANSFER_DST)
            && exportable(gpu, format, m.drm_format_modifier)
    });
    let mut out: Vec<u64> = usable.map(|m| m.drm_format_modifier).collect();
    if out.iter().any(|&m| m != 0) {
        out.retain(|&m| m != 0);
    }
    out
}

fn exportable(gpu: &Gpu, format: vk::Format, modifier: u64) -> bool {
    let drm = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT {
        drm_format_modifier: modifier,
        sharing_mode: vk::SharingMode::EXCLUSIVE,
        ..Default::default()
    };
    let external = vk::PhysicalDeviceExternalImageFormatInfo {
        next: (&drm as *const vk::PhysicalDeviceImageDrmFormatModifierInfoEXT).cast(),
        handle_type: vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
        ..Default::default()
    };
    let info = vk::PhysicalDeviceImageFormatInfo2 {
        next: (&external as *const vk::PhysicalDeviceExternalImageFormatInfo).cast(),
        format,
        type_: vk::ImageType::_2D,
        tiling: vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT,
        usage: vk::ImageUsageFlags::TRANSFER_DST,
        ..Default::default()
    };
    let mut external_properties = vk::ExternalImageFormatProperties::default();
    let mut properties = vk::ImageFormatProperties2 {
        next: (&mut external_properties as *mut vk::ExternalImageFormatProperties).cast(),
        ..Default::default()
    };
    // SAFETY: valid chains on the GPU's physical device
    let ok = unsafe { (gpu.image_format_properties2)(gpu.physical, &info, &mut properties) } == vk::Result::SUCCESS;
    ok && external_properties
        .external_memory_properties
        .external_memory_features
        .contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
}
