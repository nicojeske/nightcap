//! Nightcap's implicit Vulkan layer (ADR 0001): in a Game's process (one with `SteamAppId`), it connects to
//! Nightcap and, for each frame Nightcap asks for, copies a presented image into one of a ring of images shared
//! as dmabufs, and hands Nightcap a sync fd that says when the copy is done. Everywhere else, and while
//! Nightcap isn't running, it only forwards calls.
//!
//! It is loaded into games inside the Steam runtime container, so it is `no_std` and links nothing but libc.

#![cfg_attr(all(target_os = "linux", not(test)), no_std)]
#![cfg(target_os = "linux")]

extern crate alloc;

// `libc` leaves linking the C library to `std` when another workspace member turns its `std` feature on
#[link(name = "c")]
unsafe extern "C" {}

mod capture;
mod link;
mod next;
mod protocol;
mod runtime;

use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_void};
use core::ptr::{null, null_mut};

use vulkanalia_sys as vk;
use vulkanalia_sys::Handle;
use vulkanalia_sys::layer::{LayerDeviceCreateInfo, LayerFunction, LayerInstanceCreateInfo, NegotiateLayerInterface};

use capture::{Capture, Gpu, Target};
use link::Link;
use next::{Destroyers, DeviceData, InstanceData, Swapchain};
use runtime::Mutex;

type VoidFn = vk::PFN_vkVoidFunction;

struct State {
    instances: Vec<InstanceData>,
    devices: Vec<DeviceData>,
    link: Link,
    /// The swapchain being captured: the largest one that presents.
    target: Option<vk::SwapchainKHR>,
    capture: Option<Capture>,
}

static STATE: Mutex<State> =
    Mutex::new(State { instances: Vec::new(), devices: Vec::new(), link: Link::new(), target: None, capture: None });

/// Only a Steam launch's processes are captured; elsewhere the layer only forwards.
fn in_a_game() -> bool {
    // SAFETY: getenv with a NUL-terminated name
    let v = unsafe { libc::getenv(c"SteamAppId".as_ptr()) };
    // SAFETY: a non-null result is a NUL-terminated string
    !v.is_null() && unsafe { *v } != 0
}

/// # Safety
/// `handle` must be a dispatchable Vulkan handle.
unsafe fn key(handle: usize) -> usize {
    // SAFETY: a dispatchable handle starts with its dispatch table pointer
    unsafe { *(handle as *const usize) }
}

/// The loader's negotiation: the only exported function.
///
/// # Safety
/// Called by the Vulkan loader with a valid structure.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn vkNegotiateLoaderLayerInterfaceVersion(
    interface: *mut NegotiateLayerInterface,
) -> vk::Result {
    // SAFETY: the loader's structure
    let interface = unsafe { &mut *interface };
    if interface.loader_layer_interface_version < 2 {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    }
    interface.loader_layer_interface_version = 2;
    interface.get_instance_proc_addr = get_instance_proc_addr;
    interface.get_device_proc_addr = get_device_proc_addr;
    vk::Result::SUCCESS
}

/// Casts a hook to what the Vulkan "proc addr" functions return.
macro_rules! void {
    ($f:expr, $t:ty) => {
        // SAFETY: a function pointer cast to the generic one the loader asks for
        Some(unsafe { core::mem::transmute::<$t, unsafe extern "system" fn()>($f) })
    };
}

fn instance_hook(name: &[u8]) -> VoidFn {
    match name {
        b"vkGetInstanceProcAddr" => void!(get_instance_proc_addr, vk::PFN_vkGetInstanceProcAddr),
        b"vkCreateInstance" => void!(create_instance, vk::PFN_vkCreateInstance),
        b"vkDestroyInstance" => void!(destroy_instance, vk::PFN_vkDestroyInstance),
        b"vkCreateDevice" => void!(create_device, vk::PFN_vkCreateDevice),
        _ => None,
    }
}

fn device_hook(name: &[u8]) -> VoidFn {
    match name {
        b"vkGetDeviceProcAddr" => void!(get_device_proc_addr, vk::PFN_vkGetDeviceProcAddr),
        b"vkDestroyDevice" => void!(destroy_device, vk::PFN_vkDestroyDevice),
        b"vkGetDeviceQueue" => void!(get_device_queue, vk::PFN_vkGetDeviceQueue),
        b"vkGetDeviceQueue2" => void!(get_device_queue2, vk::PFN_vkGetDeviceQueue2),
        b"vkCreateSwapchainKHR" => void!(create_swapchain, vk::PFN_vkCreateSwapchainKHR),
        b"vkDestroySwapchainKHR" => void!(destroy_swapchain, vk::PFN_vkDestroySwapchainKHR),
        b"vkQueuePresentKHR" => void!(queue_present, vk::PFN_vkQueuePresentKHR),
        _ => None,
    }
}

/// Without a Game the device's functions are left as they are, but destroying it must still free ours.
fn hooked(name: &[u8]) -> bool {
    in_a_game() || name == b"vkDestroyDevice"
}

unsafe extern "system" fn get_instance_proc_addr(instance: vk::Instance, name: *const c_char) -> VoidFn {
    // SAFETY: the caller passes a NUL-terminated name
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    if let Some(f) = instance_hook(bytes) {
        return Some(f);
    }
    if instance.is_null() {
        return None;
    }
    // SAFETY: a valid instance
    let k = unsafe { key(instance.as_raw()) };
    let gipa = STATE.lock().instances.iter().find(|i| i.key == k)?.gipa;
    // SAFETY: forwarding the call
    let next = unsafe { gipa(instance, name) };
    // a device function the app gets through the instance must be ours too, if it exists below
    match device_hook(bytes) {
        Some(f) if next.is_some() && hooked(bytes) => Some(f),
        _ => next,
    }
}

unsafe extern "system" fn get_device_proc_addr(device: vk::Device, name: *const c_char) -> VoidFn {
    // SAFETY: the caller passes a NUL-terminated name
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    // SAFETY: a valid device
    let k = unsafe { key(device.as_raw()) };
    let gdpa = STATE.lock().devices.iter().find(|d| d.key == k)?.gdpa;
    // SAFETY: forwarding the call
    let next = unsafe { gdpa(device, name) };
    match device_hook(bytes) {
        Some(f) if next.is_some() && hooked(bytes) => Some(f),
        _ => next,
    }
}

/// The loader's `function` entry in a create info's chain.
///
/// # Safety
/// `chain` is a create info's `pNext`, and `T` the loader's struct for `s_type`.
unsafe fn find_link<T>(mut chain: *const c_void, s_type: vk::StructureType, function: LayerFunction) -> *mut T {
    #[repr(C)]
    struct Head {
        s_type: vk::StructureType,
        next: *const c_void,
        function: LayerFunction,
    }
    while !chain.is_null() {
        let head = chain.cast::<Head>();
        // SAFETY: every chain member starts with sType and pNext
        unsafe {
            if (*head).s_type == s_type && (*head).function == function {
                return head.cast_mut().cast();
            }
            chain = (*head).next;
        }
    }
    null_mut()
}

/// The extensions the app enabled plus those of `wanted` it didn't, and whether all of `wanted` are there.
///
/// # Safety
/// `names` points to `count` NUL-terminated strings.
unsafe fn with_extensions(
    names: *const *const c_char,
    count: u32,
    wanted: &[&'static CStr],
    available: impl Fn(&CStr) -> bool,
) -> (Vec<*const c_char>, bool) {
    let mut out: Vec<*const c_char> = if count == 0 {
        Vec::new()
    } else {
        // SAFETY: the caller's array
        unsafe { core::slice::from_raw_parts(names, count as usize) }.to_vec()
    };
    let mut all = true;
    for &name in wanted {
        // SAFETY: the caller's strings
        if out.iter().any(|&n| unsafe { CStr::from_ptr(n) } == name) {
            continue;
        }
        if available(name) {
            out.push(name.as_ptr());
        } else {
            all = false;
        }
    }
    (out, all)
}

unsafe extern "system" fn create_instance(
    info: *const vk::InstanceCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::Instance,
) -> vk::Result {
    // SAFETY: the loader's arguments, per the layer interface
    unsafe {
        let link: *mut LayerInstanceCreateInfo =
            find_link((*info).next, vk::StructureType::LOADER_INSTANCE_CREATE_INFO, LayerFunction::LAYER_LINK_INFO);
        if link.is_null() {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        }
        let layer = (*link).payload.layer_info;
        let gipa = (*layer).next_get_instance_proc_addr;
        (*link).payload.layer_info = (*layer).next;
        let by_name = |instance: vk::Instance| move |name: &CStr| gipa(instance, name.as_ptr());
        let Some(create) =
            next::function::<vk::PFN_vkCreateInstance>(&by_name(vk::Instance::null()), c"vkCreateInstance")
        else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };

        // Vulkan 1.0 instances need these for external memory; on 1.1+ they are core and harmless
        let api = (*info).application_info.as_ref().map_or(0, |a| a.api_version);
        let mut result = vk::Result::ERROR_EXTENSION_NOT_PRESENT;
        if in_a_game() && api < vk::make_version(1, 1, 0) {
            let wanted = [
                c"VK_KHR_get_physical_device_properties2",
                c"VK_KHR_external_memory_capabilities",
                c"VK_KHR_external_semaphore_capabilities",
            ];
            let (names, _) =
                with_extensions((*info).enabled_extension_names, (*info).enabled_extension_count, &wanted, |_| true);
            let mut more = *info;
            more.enabled_extension_names = names.as_ptr();
            more.enabled_extension_count = names.len() as u32;
            result = create(&more, allocator, out);
        }
        if result != vk::Result::SUCCESS {
            result = create(info, allocator, out);
        }
        if result != vk::Result::SUCCESS {
            return result;
        }
        let instance = *out;
        let load = by_name(instance);
        let data = (|| {
            Some(InstanceData {
                key: key(instance.as_raw()),
                gipa,
                instance,
                destroy: next::function(&load, c"vkDestroyInstance")?,
                extensions: next::function(&load, c"vkEnumerateDeviceExtensionProperties")?,
                memory: next::function(&load, c"vkGetPhysicalDeviceMemoryProperties")?,
                properties2: next::function(&load, c"vkGetPhysicalDeviceProperties2")
                    .or_else(|| next::function(&load, c"vkGetPhysicalDeviceProperties2KHR")),
                format_properties2: next::function(&load, c"vkGetPhysicalDeviceFormatProperties2")
                    .or_else(|| next::function(&load, c"vkGetPhysicalDeviceFormatProperties2KHR")),
                image_format_properties2: next::function(&load, c"vkGetPhysicalDeviceImageFormatProperties2")
                    .or_else(|| next::function(&load, c"vkGetPhysicalDeviceImageFormatProperties2KHR")),
            })
        })();
        match data {
            Some(data) => {
                STATE.lock().instances.push(data);
                vk::Result::SUCCESS
            }
            None => vk::Result::ERROR_INITIALIZATION_FAILED,
        }
    }
}

unsafe extern "system" fn destroy_instance(instance: vk::Instance, allocator: *const vk::AllocationCallbacks) {
    if instance.is_null() {
        return;
    }
    // SAFETY: a valid instance
    let k = unsafe { key(instance.as_raw()) };
    let mut state = STATE.lock();
    let Some(at) = state.instances.iter().position(|i| i.key == k) else { return };
    let data = state.instances.swap_remove(at);
    drop(state);
    // SAFETY: forwarding the call
    unsafe { (data.destroy)(instance, allocator) };
}

unsafe extern "system" fn create_device(
    physical: vk::PhysicalDevice,
    info: *const vk::DeviceCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::Device,
) -> vk::Result {
    // SAFETY: the loader's arguments, per the layer interface
    unsafe {
        let link: *mut LayerDeviceCreateInfo =
            find_link((*info).next, vk::StructureType::LOADER_DEVICE_CREATE_INFO, LayerFunction::LAYER_LINK_INFO);
        if link.is_null() {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        }
        let layer = (*link).payload.layer_info;
        let gipa = (*layer).next_get_instance_proc_addr;
        let gdpa = (*layer).next_get_device_proc_addr;
        (*link).payload.layer_info = (*layer).next;
        let loader_data: *mut LayerDeviceCreateInfo =
            find_link((*info).next, vk::StructureType::LOADER_DEVICE_CREATE_INFO, LayerFunction::LOADER_DATA_CALLBACK);
        let set_loader_data = loader_data.as_ref().map(|l| l.payload.set_device_loader_data);

        let k = key(physical.as_raw());
        let state = STATE.lock();
        let Some(instance) = state.instances.iter().find(|i| i.key == k) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let instance_handle = instance.instance;
        let available = device_extensions(instance, physical);
        drop(state);
        let by_name = |name: &CStr| gipa(instance_handle, name.as_ptr());
        let Some(create) = next::function::<vk::PFN_vkCreateDevice>(&by_name, c"vkCreateDevice") else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };

        let wanted = [
            c"VK_KHR_external_memory",
            c"VK_KHR_external_memory_fd",
            c"VK_EXT_external_memory_dma_buf",
            c"VK_KHR_image_format_list",
            c"VK_EXT_image_drm_format_modifier",
            c"VK_KHR_external_semaphore",
            c"VK_KHR_external_semaphore_fd",
        ];
        let (names, mut capable) =
            with_extensions((*info).enabled_extension_names, (*info).enabled_extension_count, &wanted, |name| {
                available.iter().any(|e| e.extension_name.as_cstr() == name)
            });
        let mut more = *info;
        more.enabled_extension_names = names.as_ptr();
        more.enabled_extension_count = names.len() as u32;
        let mut result = if in_a_game() && capable {
            create(physical, &more, allocator, out)
        } else {
            vk::Result::ERROR_EXTENSION_NOT_PRESENT
        };
        if result != vk::Result::SUCCESS {
            capable = false;
            result = create(physical, info, allocator, out);
        }
        if result != vk::Result::SUCCESS {
            return result;
        }

        let device = *out;
        let load = |name: &CStr| gdpa(device, name.as_ptr());
        let Some(destroyers) = Destroyers::load(&load) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let mut state = STATE.lock();
        let gpu = state
            .instances
            .iter()
            .find(|i| i.key == k)
            .filter(|_| capable)
            .and_then(|instance| Gpu::new(instance, physical, device, &load, set_loader_data));
        let data = DeviceData {
            key: key(device.as_raw()),
            device,
            gdpa,
            destroyers,
            get_device_queue2: next::function(&load, c"vkGetDeviceQueue2"),
            swapchain: next::SwapchainFunctions::load(&load),
            gpu,
            queues: Vec::new(),
            swapchains: Vec::new(),
        };
        state.devices.push(data);
        result
    }
}

/// # Safety
/// `physical` is a device of `instance`.
unsafe fn device_extensions(instance: &InstanceData, physical: vk::PhysicalDevice) -> Vec<vk::ExtensionProperties> {
    let mut count = 0;
    let mut out = Vec::new();
    // SAFETY: the two-call pattern with an array of the reported size
    unsafe {
        if (instance.extensions)(physical, null(), &mut count, null_mut()) == vk::Result::SUCCESS {
            out.resize(count as usize, vk::ExtensionProperties::default());
            let _ = (instance.extensions)(physical, null(), &mut count, out.as_mut_ptr());
            out.truncate(count as usize);
        }
    }
    out
}

unsafe extern "system" fn destroy_device(device: vk::Device, allocator: *const vk::AllocationCallbacks) {
    if device.is_null() {
        return;
    }
    // SAFETY: a valid device
    let k = unsafe { key(device.as_raw()) };
    let mut state = STATE.lock();
    let Some(at) = state.devices.iter().position(|d| d.key == k) else { return };
    let data = state.devices.swap_remove(at);
    if let Some(gpu) = &data.gpu
        && state.capture.as_ref().is_some_and(|c| c.device == device)
        && let Some(capture) = state.capture.take()
    {
        capture.destroy(gpu);
    }
    drop(state);
    // SAFETY: forwarding the call
    unsafe { (data.destroyers.destroy_device)(device, allocator) };
}

/// Remembers which queue family a queue belongs to: its command pool must match.
fn remember_queue(k: usize, queue: vk::Queue, family: u32) {
    let mut state = STATE.lock();
    if let Some(d) = state.devices.iter_mut().find(|d| d.key == k)
        && !queue.is_null()
        && !d.queues.iter().any(|q| q.0 == queue)
    {
        d.queues.push((queue, family));
    }
}

unsafe extern "system" fn get_device_queue(device: vk::Device, family: u32, index: u32, out: *mut vk::Queue) {
    // SAFETY: a valid device
    let k = unsafe { key(device.as_raw()) };
    let Some(next) = STATE.lock().devices.iter().find(|d| d.key == k).map(|d| d.destroyers.get_device_queue) else {
        return;
    };
    // SAFETY: forwarding the call, then reading what it wrote
    unsafe {
        next(device, family, index, out);
        remember_queue(k, *out, family);
    }
}

unsafe extern "system" fn get_device_queue2(
    device: vk::Device,
    info: *const vk::DeviceQueueInfo2,
    out: *mut vk::Queue,
) {
    // SAFETY: a valid device
    let k = unsafe { key(device.as_raw()) };
    let Some(next) = STATE.lock().devices.iter().find(|d| d.key == k).and_then(|d| d.get_device_queue2) else {
        return;
    };
    // SAFETY: forwarding the call, then reading what it wrote
    unsafe {
        next(device, info, out);
        remember_queue(k, *out, (*info).queue_family_index);
    }
}

/// The next layer's swapchain functions of a device.
///
/// # Safety
/// `handle` is a device or one of its queues.
unsafe fn swapchain_functions(handle: usize) -> Option<(usize, next::SwapchainFunctions)> {
    // SAFETY: a dispatchable handle
    let k = unsafe { key(handle) };
    STATE.lock().devices.iter().find(|d| d.key == k).and_then(|d| d.swapchain).map(|f| (k, f))
}

unsafe extern "system" fn create_swapchain(
    device: vk::Device,
    info: *const vk::SwapchainCreateInfoKHR,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::SwapchainKHR,
) -> vk::Result {
    // SAFETY: a valid device and create info
    unsafe {
        let Some((k, fns)) = swapchain_functions(device.as_raw()) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        // the copy reads the swapchain's images
        let mut more = *info;
        more.image_usage |= vk::ImageUsageFlags::TRANSFER_SRC;
        let mut readable = true;
        let mut result = (fns.create)(device, &more, allocator, out);
        if result != vk::Result::SUCCESS {
            readable = false;
            result = (fns.create)(device, info, allocator, out);
        }
        if result != vk::Result::SUCCESS || !readable {
            return result;
        }
        let swapchain = *out;
        let mut count = 0;
        let mut images = Vec::new();
        if (fns.images)(device, swapchain, &mut count, null_mut()) == vk::Result::SUCCESS {
            images.resize(count as usize, vk::Image::null());
            let _ = (fns.images)(device, swapchain, &mut count, images.as_mut_ptr());
        }
        let data = Swapchain {
            handle: swapchain,
            format: (*info).image_format,
            extent: (*info).image_extent,
            color_space: (*info).image_color_space,
            images,
        };
        if let Some(d) = STATE.lock().devices.iter_mut().find(|d| d.key == k) {
            d.swapchains.push(data);
        }
        result
    }
}

unsafe extern "system" fn destroy_swapchain(
    device: vk::Device,
    swapchain: vk::SwapchainKHR,
    allocator: *const vk::AllocationCallbacks,
) {
    // SAFETY: a valid device
    let Some((k, fns)) = (unsafe { swapchain_functions(device.as_raw()) }) else { return };
    let mut guard = STATE.lock();
    let state = &mut *guard;
    if let Some(d) = state.devices.iter_mut().find(|d| d.key == k) {
        d.swapchains.retain(|s| s.handle != swapchain);
        if state.target == Some(swapchain) {
            state.target = None;
            state.link.show(0, 0);
        }
        if let Some(gpu) = &d.gpu
            && state.capture.as_ref().is_some_and(|c| c.swapchain == swapchain)
            && let Some(capture) = state.capture.take()
        {
            capture.destroy(gpu);
        }
    }
    drop(guard);
    // SAFETY: forwarding the call
    unsafe { (fns.destroy)(device, swapchain, allocator) };
}

unsafe extern "system" fn queue_present(queue: vk::Queue, info: *const vk::PresentInfoKHR) -> vk::Result {
    // SAFETY: a valid queue and present info
    unsafe {
        let Some((k, fns)) = swapchain_functions(queue.as_raw()) else {
            return vk::Result::ERROR_DEVICE_LOST;
        };
        let signal = STATE.lock().before_present(k, queue, &*info);
        match signal {
            Some(semaphore) => {
                // the present now waits for the copy, which waits for what the app's present waited for
                let mut more = *info;
                more.wait_semaphores = &semaphore;
                more.wait_semaphore_count = 1;
                (fns.present)(queue, &more)
            }
            None => (fns.present)(queue, info),
        }
    }
}

impl State {
    /// Copies the frame Nightcap asked for. Returns the semaphore the present must now wait on, if the
    /// app's own wait semaphores were consumed by the copy.
    ///
    /// # Safety
    /// Called within `vkQueuePresentKHR` on `queue` of the device with key `k`, with its present info.
    unsafe fn before_present(
        &mut self,
        k: usize,
        queue: vk::Queue,
        info: &vk::PresentInfoKHR,
    ) -> Option<vk::Semaphore> {
        let State { devices, link, target, capture, .. } = self;
        let at = devices.iter().position(|d| d.key == k)?;
        let device = &devices[at];
        let gpu = device.gpu.as_ref()?;
        // SAFETY: the present info's arrays have swapchain_count elements
        let (presented, indices) = unsafe {
            (
                core::slice::from_raw_parts(info.swapchains, info.swapchain_count as usize),
                core::slice::from_raw_parts(info.image_indices, info.swapchain_count as usize),
            )
        };
        let area = |s: &Swapchain| u64::from(s.extent.width) * u64::from(s.extent.height);
        let current = device.swapchains.iter().find(|s| Some(s.handle) == *target).map_or(0, area);
        // the largest window that is showing frames; small popouts and helper windows don't count
        let larger = device
            .swapchains
            .iter()
            .filter(|s| presented.contains(&s.handle))
            .filter(|s| s.extent.width >= 320 && s.extent.height >= 240 && area(s) > current)
            .max_by_key(|s| area(s));
        if let Some(s) = larger {
            *target = Some(s.handle);
        }
        let index = presented.iter().position(|&s| Some(s) == *target)?;
        if !link.poll(&gpu.uuid) {
            return None;
        }
        let swapchain = device.swapchains.iter().find(|s| Some(s.handle) == *target)?;
        link.show(swapchain.extent.width, swapchain.extent.height);
        let now = protocol::now_us();
        let slot = link.requests.due(now)?;
        if capture.as_ref().is_none_or(|c| c.swapchain != swapchain.handle) {
            if let Some(old) = capture.take()
                && let Some(owner) = devices.iter().find(|d| d.device == old.device).and_then(|d| d.gpu.as_ref())
            {
                old.destroy(owner);
            }
            let family = device.queues.iter().find(|q| q.0 == queue).map(|q| q.1)?;
            *capture = Capture::new(gpu, swapchain, family);
            link.textures_sent = 0;
        }
        let capture = capture.as_mut()?;
        let image = indices[index] as usize;
        // SAFETY: the present info's wait semaphores
        let waits = unsafe {
            if info.wait_semaphore_count == 0 {
                &[]
            } else {
                core::slice::from_raw_parts(info.wait_semaphores, info.wait_semaphore_count as usize)
            }
        };
        let source = *swapchain.images.get(image)?;
        // SAFETY: we are inside the present of this image on this queue
        let copied =
            unsafe { capture.copy(gpu, queue, (source, image), waits, Target { slot, presented_us: now }, link) };
        if copied.is_none() {
            // later, so that one image that can't be made doesn't hold up the others
            link.requests.add(slot as u32, now + 100_000);
        }
        copied
    }
}
