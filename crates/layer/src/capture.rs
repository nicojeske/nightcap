//! The shared image and the copy into it: an exportable dmabuf image of the captured swapchain's size and
//! format, and per swapchain image the commands and semaphores of one copy.

use alloc::vec::Vec;
use core::ffi::{CStr, c_void};

use ash::vk;
use ash::vk::Handle;

use crate::link::Link;
use crate::protocol::{self, Msg};
use crate::{InstanceData, SetDeviceLoaderData, Swapchain};

/// A device and what the copy needs of it and its GPU.
pub struct Gpu {
    pub device: ash::Device,
    pub swapchain: ash::khr::swapchain::DeviceFn,
    memory_fd: ash::khr::external_memory_fd::DeviceFn,
    semaphore_fd: ash::khr::external_semaphore_fd::DeviceFn,
    modifiers: ash::ext::image_drm_format_modifier::DeviceFn,
    set_loader_data: Option<SetDeviceLoaderData>,
    physical: vk::PhysicalDevice,
    memory: vk::PhysicalDeviceMemoryProperties,
    format_properties2: Option<vk::PFN_vkGetPhysicalDeviceFormatProperties2>,
    image_format_properties2: Option<vk::PFN_vkGetPhysicalDeviceImageFormatProperties2>,
    pub uuid: [u8; 16],
    /// The device has the extensions to share images.
    pub capable: bool,
}

impl Gpu {
    /// # Safety
    /// `device` was created from `physical` of `instance`; `load` returns its functions.
    pub unsafe fn new(
        instance: &InstanceData,
        physical: vk::PhysicalDevice,
        device: vk::Device,
        load: impl Fn(&CStr) -> *const c_void,
        set_loader_data: Option<SetDeviceLoaderData>,
        capable: bool,
    ) -> Gpu {
        let mut ids = vk::PhysicalDeviceIDProperties::default();
        let mut uuid = [0; 16];
        // SAFETY: the instance's own physical device
        unsafe {
            if let Some(properties2) = instance.properties2 {
                let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut ids);
                properties2(physical, &mut properties);
                uuid = ids.device_uuid;
            }
            Gpu {
                device: ash::Device::load_with(&load, device),
                swapchain: ash::khr::swapchain::DeviceFn::load(&load),
                memory_fd: ash::khr::external_memory_fd::DeviceFn::load(&load),
                semaphore_fd: ash::khr::external_semaphore_fd::DeviceFn::load(&load),
                modifiers: ash::ext::image_drm_format_modifier::DeviceFn::load(&load),
                set_loader_data,
                physical,
                memory: instance.instance.get_physical_device_memory_properties(physical),
                format_properties2: instance.format_properties2,
                image_format_properties2: instance.image_format_properties2,
                uuid,
                capable: capable && instance.properties2.is_some(),
            }
        }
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

/// One copy per swapchain image, reused when the image is presented again.
struct Slot {
    commands: vk::CommandBuffer,
    fence: vk::Fence,
    /// The present waits on this.
    present: vk::Semaphore,
    /// Exported as the sync fd Nightcap waits on.
    export: vk::Semaphore,
}

pub struct Capture {
    pub device: vk::Device,
    pub swapchain: vk::SwapchainKHR,
    extent: vk::Extent2D,
    color_space: vk::ColorSpaceKHR,
    family: u32,
    image: vk::Image,
    memory: vk::DeviceMemory,
    /// The image's dmabuf, kept so a reconnected Nightcap can have it again.
    fd: i32,
    fourcc: u32,
    modifier: u64,
    stride: u32,
    offset: u32,
    pool: vk::CommandPool,
    slots: Vec<Option<Slot>>,
}

impl Capture {
    pub fn new(gpu: &Gpu, swapchain: &Swapchain, family: u32) -> Option<Capture> {
        let (format, fourcc) = shared_format(swapchain.format)?;
        let mut capture = Capture {
            device: gpu.device.handle(),
            swapchain: swapchain.handle,
            extent: swapchain.extent,
            color_space: swapchain.color_space,
            family,
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            fd: -1,
            fourcc,
            modifier: 0,
            stride: 0,
            offset: 0,
            pool: vk::CommandPool::null(),
            slots: swapchain.images.iter().map(|_| None).collect(),
        };
        // SAFETY: the device is valid and capable; everything made here is destroyed by `destroy`
        match unsafe { capture.make_image(gpu, format) } {
            Ok(()) => Some(capture),
            Err(_) => {
                capture.destroy(gpu);
                None
            }
        }
    }

    unsafe fn make_image(&mut self, gpu: &Gpu, format: vk::Format) -> Result<(), vk::Result> {
        let modifiers = modifiers(gpu, format);
        if modifiers.is_empty() {
            return Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED);
        }
        // SAFETY: valid create infos on a valid device
        unsafe {
            let mut list = vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&modifiers);
            let mut external = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format)
                .extent(self.extent.into())
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(vk::ImageUsageFlags::TRANSFER_DST)
                .push_next(&mut list)
                .push_next(&mut external);
            self.image = gpu.device.create_image(&info, None)?;

            let requirements = gpu.device.get_image_memory_requirements(self.image);
            let types = &gpu.memory.memory_types[..gpu.memory.memory_type_count as usize];
            let usable = |i: usize| requirements.memory_type_bits & (1 << i) != 0;
            let index = (0..types.len())
                .find(|&i| usable(i) && types[i].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL))
                .or_else(|| (0..types.len()).find(|&i| usable(i)))
                .ok_or(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)?;
            let mut export = vk::ExportMemoryAllocateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(self.image);
            let allocate = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(index as u32)
                .push_next(&mut export)
                .push_next(&mut dedicated);
            self.memory = gpu.device.allocate_memory(&allocate, None)?;
            gpu.device.bind_image_memory(self.image, self.memory, 0)?;

            let get_fd = vk::MemoryGetFdInfoKHR::default()
                .memory(self.memory)
                .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            (gpu.memory_fd.get_memory_fd_khr)(self.device, &get_fd, &mut self.fd).result()?;
            let mut chosen = vk::ImageDrmFormatModifierPropertiesEXT::default();
            (gpu.modifiers.get_image_drm_format_modifier_properties_ext)(self.device, self.image, &mut chosen)
                .result()?;
            self.modifier = chosen.drm_format_modifier;
            let plane = vk::ImageSubresource::default().aspect_mask(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT);
            let layout = gpu.device.get_image_subresource_layout(self.image, plane);
            self.stride = layout.row_pitch as u32;
            self.offset = layout.offset as u32;

            let pool = vk::CommandPoolCreateInfo::default()
                .queue_family_index(self.family)
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
            self.pool = gpu.device.create_command_pool(&pool, None)?;
        }
        Ok(())
    }

    fn slot(&mut self, gpu: &Gpu, index: usize) -> Result<&Slot, vk::Result> {
        let slot = self.slots.get_mut(index).ok_or(vk::Result::ERROR_UNKNOWN)?;
        if slot.is_none() {
            // SAFETY: valid create infos on a valid device
            unsafe {
                let allocate = vk::CommandBufferAllocateInfo::default()
                    .command_pool(self.pool)
                    .command_buffer_count(1);
                let commands = gpu.device.allocate_command_buffers(&allocate)?[0];
                // a dispatchable handle made inside a layer needs the loader's dispatch table
                if let Some(set) = gpu.set_loader_data {
                    set(self.device, commands.as_raw() as usize as *mut c_void).result()?;
                }
                let signaled = vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
                let fence = gpu.device.create_fence(&signaled, None)?;
                let present = gpu.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?;
                let mut export_info = vk::ExportSemaphoreCreateInfo::default()
                    .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
                let info = vk::SemaphoreCreateInfo::default().push_next(&mut export_info);
                let export = gpu.device.create_semaphore(&info, None)?;
                *slot = Some(Slot { commands, fence, present, export });
            }
        }
        slot.as_ref().ok_or(vk::Result::ERROR_UNKNOWN)
    }

    /// Copies swapchain image `source` (number `index`) into the shared image and tells Nightcap. Returns
    /// the semaphore the present must wait on instead of `waits`.
    ///
    /// # Safety
    /// Called within `vkQueuePresentKHR` on `queue`, with the image being presented and the present's
    /// semaphores.
    pub unsafe fn copy(
        &mut self,
        gpu: &Gpu,
        queue: vk::Queue,
        source: vk::Image,
        index: usize,
        waits: &[vk::Semaphore],
        link: &mut Link,
    ) -> Option<vk::Semaphore> {
        let (image, extent) = (self.image, self.extent);
        let slot = self.slot(gpu, index).ok()?;
        let (commands, fence, present, export) = (slot.commands, slot.fence, slot.present, slot.export);
        // SAFETY: the slot's objects are idle once its fence is signaled; the image is ours
        unsafe {
            gpu.device.wait_for_fences(&[fence], true, 1_000_000_000).ok()?;
            let begin = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            gpu.device.begin_command_buffer(commands, &begin).ok()?;
            let range = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1);
            let barrier = |image, from, to, src, dst| {
                vk::ImageMemoryBarrier::default()
                    .image(image)
                    .old_layout(from)
                    .new_layout(to)
                    .src_access_mask(src)
                    .dst_access_mask(dst)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .subresource_range(range)
            };
            use vk::AccessFlags as A;
            use vk::ImageLayout as L;
            use vk::PipelineStageFlags as S;
            let before = [
                barrier(source, L::PRESENT_SRC_KHR, L::TRANSFER_SRC_OPTIMAL, A::MEMORY_WRITE, A::TRANSFER_READ),
                barrier(image, L::UNDEFINED, L::GENERAL, A::empty(), A::TRANSFER_WRITE),
            ];
            gpu.device.cmd_pipeline_barrier(
                commands,
                S::ALL_COMMANDS,
                S::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &before,
            );
            let layers =
                vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
            let region =
                vk::ImageCopy::default().src_subresource(layers).dst_subresource(layers).extent(extent.into());
            gpu.device.cmd_copy_image(commands, source, L::TRANSFER_SRC_OPTIMAL, image, L::GENERAL, &[region]);
            let after = [
                barrier(source, L::TRANSFER_SRC_OPTIMAL, L::PRESENT_SRC_KHR, A::TRANSFER_READ, A::MEMORY_READ),
                barrier(image, L::GENERAL, L::GENERAL, A::TRANSFER_WRITE, A::MEMORY_READ),
            ];
            gpu.device.cmd_pipeline_barrier(
                commands,
                S::TRANSFER,
                S::ALL_COMMANDS,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &after,
            );
            gpu.device.end_command_buffer(commands).ok()?;

            let stages: Vec<_> = waits.iter().map(|_| S::ALL_COMMANDS).collect();
            let signals = [present, export];
            let buffers = [commands];
            let submit = vk::SubmitInfo::default()
                .wait_semaphores(waits)
                .wait_dst_stage_mask(&stages)
                .command_buffers(&buffers)
                .signal_semaphores(&signals);
            gpu.device.reset_fences(&[fence]).ok()?;
            gpu.device.queue_submit(queue, &[submit], fence).ok()?;

            // the app's semaphores are consumed now: whatever goes wrong, the present waits on ours
            let mut sync = -1;
            let get_fd = vk::SemaphoreGetFdInfoKHR::default()
                .semaphore(export)
                .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
            if (gpu.semaphore_fd.get_semaphore_fd_khr)(self.device, &get_fd, &mut sync) != vk::Result::SUCCESS {
                // no sync fd: Nightcap may only read once the copy is done
                let _ = gpu.device.wait_for_fences(&[fence], true, 1_000_000_000);
                sync = -1;
            }
            self.send(link, sync);
            if sync >= 0 {
                libc::close(sync);
            }
        }
        Some(present)
    }

    /// Tells Nightcap about the frame (and first about the shared image, if it hasn't got it).
    fn send(&self, link: &mut Link, sync: i32) {
        if !link.texture_sent {
            let mut msg = Msg::new(protocol::TEXTURE);
            msg.width = self.extent.width;
            msg.height = self.extent.height;
            msg.fourcc = self.fourcc;
            msg.modifier = self.modifier;
            msg.stride = self.stride;
            msg.offset = self.offset;
            msg.color_space = self.color_space.as_raw() as u32;
            link.send(&msg, Some(self.fd));
            link.texture_sent = true;
        }
        link.send(&Msg::new(protocol::FRAME), (sync >= 0).then_some(sync));
        link.requested = false;
    }

    /// Frees everything, once the copies still running are done.
    pub fn destroy(self, gpu: &Gpu) {
        // SAFETY: made on this device; null handles are allowed to be destroyed
        unsafe {
            for slot in self.slots.iter().flatten() {
                let _ = gpu.device.wait_for_fences(&[slot.fence], true, 1_000_000_000);
                gpu.device.destroy_fence(slot.fence, None);
                gpu.device.destroy_semaphore(slot.present, None);
                gpu.device.destroy_semaphore(slot.export, None);
            }
            gpu.device.destroy_command_pool(self.pool, None);
            gpu.device.destroy_image(self.image, None);
            gpu.device.free_memory(self.memory, None);
            if self.fd >= 0 {
                libc::close(self.fd);
            }
        }
    }
}

/// The DRM format modifiers the GPU can copy into and share for `format`: single-plane, tiled ones if it has
/// any (a linear dmabuf doesn't import as a 2D texture on NVIDIA).
fn modifiers(gpu: &Gpu, format: vk::Format) -> Vec<u64> {
    let (Some(properties2), Some(image_properties2)) = (gpu.format_properties2, gpu.image_format_properties2) else {
        return Vec::new();
    };
    // SAFETY: the two-call pattern with an array of the reported size
    let all = unsafe {
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut properties = vk::FormatProperties2::default().push_next(&mut list);
        properties2(gpu.physical, format, &mut properties);
        let mut all = Vec::new();
        all.resize(list.drm_format_modifier_count as usize, vk::DrmFormatModifierPropertiesEXT::default());
        let mut list = vk::DrmFormatModifierPropertiesListEXT {
            p_drm_format_modifier_properties: all.as_mut_ptr(),
            drm_format_modifier_count: all.len() as u32,
            ..Default::default()
        };
        let mut properties = vk::FormatProperties2::default().push_next(&mut list);
        properties2(gpu.physical, format, &mut properties);
        all
    };
    let usable = all.iter().filter(|m| {
        m.drm_format_modifier_plane_count == 1
            && m.drm_format_modifier_tiling_features.contains(vk::FormatFeatureFlags::TRANSFER_DST)
            && exportable(gpu, image_properties2, format, m.drm_format_modifier)
    });
    let mut out: Vec<u64> = usable.map(|m| m.drm_format_modifier).collect();
    if out.iter().any(|&m| m != 0) {
        out.retain(|&m| m != 0);
    }
    out
}

fn exportable(
    gpu: &Gpu,
    image_properties2: vk::PFN_vkGetPhysicalDeviceImageFormatProperties2,
    format: vk::Format,
    modifier: u64,
) -> bool {
    let mut drm = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
        .drm_format_modifier(modifier)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let info = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(format)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::TRANSFER_DST)
        .push_next(&mut drm)
        .push_next(&mut external);
    let mut external_properties = vk::ExternalImageFormatProperties::default();
    let mut properties = vk::ImageFormatProperties2::default().push_next(&mut external_properties);
    // SAFETY: valid chains on the GPU's physical device
    let ok = unsafe { image_properties2(gpu.physical, &info, &mut properties) } == vk::Result::SUCCESS;
    ok && external_properties
        .external_memory_properties
        .external_memory_features
        .contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
}
