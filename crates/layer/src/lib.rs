//! Nightcap's implicit Vulkan layer (ADR 0001): in a Game's process (one with `SteamAppId`), it connects to
//! Nightcap and, when asked for a frame, copies the next presented image into one shared as a dmabuf, and
//! hands Nightcap a sync fd that says when the copy is done. Everywhere else, and while Nightcap isn't
//! running, it only forwards calls.
//!
//! It is loaded into games inside the Steam runtime container, so it is `no_std` and links nothing but libc.

#![cfg_attr(all(target_os = "linux", not(test)), no_std)]
#![cfg(target_os = "linux")]

extern crate alloc;

mod capture;
mod link;
mod protocol;
mod runtime;

use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_void};
use core::ptr::{null, null_mut};

use ash::vk;
use ash::vk::Handle;

use capture::{Capture, Gpu};
use link::Link;
use runtime::Mutex;

type VoidFn = vk::PFN_vkVoidFunction;

const LINK_INFO: i32 = 0;
const LOADER_DATA_CALLBACK: i32 = 1;

#[repr(C)]
struct LayerInstanceLink {
    next: *mut LayerInstanceLink,
    next_gipa: vk::PFN_vkGetInstanceProcAddr,
    next_gpdpa: *const c_void,
}

#[repr(C)]
struct LayerDeviceLink {
    next: *mut LayerDeviceLink,
    next_gipa: vk::PFN_vkGetInstanceProcAddr,
    next_gdpa: vk::PFN_vkGetDeviceProcAddr,
}

/// `VkLayerInstanceCreateInfo` / `VkLayerDeviceCreateInfo`: the loader's links in the create info's chain.
#[repr(C)]
struct LayerCreateInfo {
    s_type: vk::StructureType,
    next: *const c_void,
    function: i32,
    /// The link, or `vkSetDeviceLoaderData`.
    data: *mut c_void,
}

type SetDeviceLoaderData = unsafe extern "system" fn(vk::Device, *mut c_void) -> vk::Result;

#[repr(C)]
pub struct NegotiateLayerInterface {
    s_type: i32,
    next: *mut c_void,
    version: u32,
    get_instance_proc_addr: Option<vk::PFN_vkGetInstanceProcAddr>,
    get_device_proc_addr: Option<vk::PFN_vkGetDeviceProcAddr>,
    get_physical_device_proc_addr: *const c_void,
}

struct InstanceData {
    /// The loader's dispatch table pointer, shared by the instance and its physical devices.
    key: usize,
    gipa: vk::PFN_vkGetInstanceProcAddr,
    instance: ash::Instance,
    properties2: Option<vk::PFN_vkGetPhysicalDeviceProperties2>,
    format_properties2: Option<vk::PFN_vkGetPhysicalDeviceFormatProperties2>,
    image_format_properties2: Option<vk::PFN_vkGetPhysicalDeviceImageFormatProperties2>,
}

struct Swapchain {
    handle: vk::SwapchainKHR,
    format: vk::Format,
    extent: vk::Extent2D,
    color_space: vk::ColorSpaceKHR,
    images: Vec<vk::Image>,
}

struct DeviceData {
    key: usize,
    gdpa: vk::PFN_vkGetDeviceProcAddr,
    gpu: Gpu,
    queues: Vec<(vk::Queue, u32)>,
    swapchains: Vec<Swapchain>,
}

struct State {
    instances: Vec<InstanceData>,
    devices: Vec<DeviceData>,
    link: Link,
    /// The swapchain being captured: the largest one that presents.
    target: vk::SwapchainKHR,
    capture: Option<Capture>,
}

static STATE: Mutex<State> = Mutex::new(State {
    instances: Vec::new(),
    devices: Vec::new(),
    link: Link::new(),
    target: vk::SwapchainKHR::null(),
    capture: None,
});

/// Only a Steam launch's processes are captured; elsewhere the layer only forwards.
fn in_a_game() -> bool {
    // SAFETY: getenv with a NUL-terminated name
    let v = unsafe { libc::getenv(c"SteamAppId".as_ptr()) };
    // SAFETY: a non-null result is a NUL-terminated string
    !v.is_null() && unsafe { *v } != 0
}

/// # Safety
/// `handle` must be a dispatchable Vulkan handle.
unsafe fn key(handle: u64) -> usize {
    // SAFETY: a dispatchable handle starts with its dispatch table pointer
    unsafe { *(handle as usize as *const usize) }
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
    if interface.version < 2 {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    }
    interface.version = 2;
    interface.get_instance_proc_addr = Some(get_instance_proc_addr);
    interface.get_device_proc_addr = Some(get_device_proc_addr);
    interface.get_physical_device_proc_addr = null();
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

unsafe extern "system" fn get_instance_proc_addr(instance: vk::Instance, name: *const c_char) -> VoidFn {
    // SAFETY: the caller passes a NUL-terminated name
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    if let Some(f) = instance_hook(bytes) {
        return Some(f);
    }
    if instance == vk::Instance::null() {
        return None;
    }
    // SAFETY: a valid instance
    let k = unsafe { key(instance.as_raw()) };
    let state = STATE.lock();
    let gipa = state.instances.iter().find(|i| i.key == k)?.gipa;
    drop(state);
    // SAFETY: forwarding the call
    let next = unsafe { gipa(instance, name) };
    // a device function the app gets through the instance must be ours too, if it exists below
    match device_hook(bytes) {
        Some(f) if next.is_some() && in_a_game() => Some(f),
        _ => next,
    }
}

unsafe extern "system" fn get_device_proc_addr(device: vk::Device, name: *const c_char) -> VoidFn {
    // SAFETY: the caller passes a NUL-terminated name
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    // SAFETY: a valid device
    let k = unsafe { key(device.as_raw()) };
    let state = STATE.lock();
    let gdpa = state.devices.iter().find(|d| d.key == k)?.gdpa;
    drop(state);
    // SAFETY: forwarding the call
    let next = unsafe { gdpa(device, name) };
    match device_hook(bytes) {
        Some(f) if next.is_some() && (in_a_game() || bytes == b"vkDestroyDevice") => Some(f),
        _ => next,
    }
}

/// The loader's `function` entry in a create info's chain.
///
/// # Safety
/// `chain` is a create info's `pNext`.
unsafe fn find_link(mut chain: *const c_void, s_type: vk::StructureType, function: i32) -> *mut LayerCreateInfo {
    while !chain.is_null() {
        let info = chain.cast::<LayerCreateInfo>().cast_mut();
        // SAFETY: every chain member starts with sType and pNext
        unsafe {
            if (*info).s_type == s_type && (*info).function == function {
                return info;
            }
            chain = (*info).next;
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
    info: *const vk::InstanceCreateInfo<'_>,
    allocator: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::Instance,
) -> vk::Result {
    // SAFETY: the loader's arguments, per the layer interface
    unsafe {
        let link = find_link((*info).p_next, vk::StructureType::LOADER_INSTANCE_CREATE_INFO, LINK_INFO);
        if link.is_null() {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        }
        let layer = (*link).data.cast::<LayerInstanceLink>();
        let gipa = (*layer).next_gipa;
        (*link).data = (*layer).next.cast();
        let Some(create) = gipa(vk::Instance::null(), c"vkCreateInstance".as_ptr()) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let create: vk::PFN_vkCreateInstance = core::mem::transmute(create);

        // Vulkan 1.0 instances need these for external memory; on 1.1+ they are core and harmless
        let api = (*info).p_application_info.as_ref().map_or(0, |a| a.api_version);
        let mut result = vk::Result::ERROR_EXTENSION_NOT_PRESENT;
        if in_a_game() && api < vk::make_api_version(0, 1, 1, 0) {
            let wanted = [
                ash::khr::get_physical_device_properties2::NAME,
                ash::khr::external_memory_capabilities::NAME,
                ash::khr::external_semaphore_capabilities::NAME,
            ];
            let (names, _) = with_extensions(
                (*info).pp_enabled_extension_names,
                (*info).enabled_extension_count,
                &wanted,
                |_| true,
            );
            let mut more = *info;
            more.pp_enabled_extension_names = names.as_ptr();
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
        let load = |name: &CStr| -> *const c_void {
            match gipa(instance, name.as_ptr()) {
                Some(f) => f as *const c_void,
                None => null(),
            }
        };
        let either = |core: &CStr, khr: &CStr| {
            let p = load(core);
            if p.is_null() { load(khr) } else { p }
        };
        let properties2 = either(c"vkGetPhysicalDeviceProperties2", c"vkGetPhysicalDeviceProperties2KHR");
        let format2 = either(c"vkGetPhysicalDeviceFormatProperties2", c"vkGetPhysicalDeviceFormatProperties2KHR");
        let image2 =
            either(c"vkGetPhysicalDeviceImageFormatProperties2", c"vkGetPhysicalDeviceImageFormatProperties2KHR");
        let data = InstanceData {
            key: key(instance.as_raw()),
            gipa,
            instance: ash::Instance::load_with(load, instance),
            properties2: core::mem::transmute::<*const c_void, Option<vk::PFN_vkGetPhysicalDeviceProperties2>>(
                properties2,
            ),
            format_properties2: core::mem::transmute::<
                *const c_void,
                Option<vk::PFN_vkGetPhysicalDeviceFormatProperties2>,
            >(format2),
            image_format_properties2: core::mem::transmute::<
                *const c_void,
                Option<vk::PFN_vkGetPhysicalDeviceImageFormatProperties2>,
            >(image2),
        };
        STATE.lock().instances.push(data);
        vk::Result::SUCCESS
    }
}

unsafe extern "system" fn destroy_instance(instance: vk::Instance, allocator: *const vk::AllocationCallbacks<'_>) {
    if instance == vk::Instance::null() {
        return;
    }
    // SAFETY: a valid instance
    let k = unsafe { key(instance.as_raw()) };
    let mut state = STATE.lock();
    let Some(at) = state.instances.iter().position(|i| i.key == k) else { return };
    let data = state.instances.swap_remove(at);
    drop(state);
    // SAFETY: forwarding the call
    unsafe { (data.instance.fp_v1_0().destroy_instance)(instance, allocator) };
}

unsafe extern "system" fn create_device(
    physical: vk::PhysicalDevice,
    info: *const vk::DeviceCreateInfo<'_>,
    allocator: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::Device,
) -> vk::Result {
    // SAFETY: the loader's arguments, per the layer interface
    unsafe {
        let link = find_link((*info).p_next, vk::StructureType::LOADER_DEVICE_CREATE_INFO, LINK_INFO);
        if link.is_null() {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        }
        let layer = (*link).data.cast::<LayerDeviceLink>();
        let gipa = (*layer).next_gipa;
        let gdpa = (*layer).next_gdpa;
        (*link).data = (*layer).next.cast();
        let loader_data = find_link((*info).p_next, vk::StructureType::LOADER_DEVICE_CREATE_INFO, LOADER_DATA_CALLBACK);
        let set_loader_data: Option<SetDeviceLoaderData> = if loader_data.is_null() {
            None
        } else {
            core::mem::transmute::<*mut c_void, Option<SetDeviceLoaderData>>((*loader_data).data)
        };

        let k = key(physical.as_raw());
        let state = STATE.lock();
        let Some(instance) = state.instances.iter().find(|i| i.key == k) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let instance_handle = instance.instance.handle();
        let available = instance.instance.enumerate_device_extension_properties(physical).unwrap_or_default();
        drop(state);
        let Some(create) = gipa(instance_handle, c"vkCreateDevice".as_ptr()) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let create: vk::PFN_vkCreateDevice = core::mem::transmute(create);

        let wanted = [
            ash::khr::external_memory::NAME,
            ash::khr::external_memory_fd::NAME,
            ash::ext::external_memory_dma_buf::NAME,
            ash::khr::image_format_list::NAME,
            ash::ext::image_drm_format_modifier::NAME,
            ash::khr::external_semaphore::NAME,
            ash::khr::external_semaphore_fd::NAME,
        ];
        let (names, mut capable) = with_extensions(
            (*info).pp_enabled_extension_names,
            (*info).enabled_extension_count,
            &wanted,
            |name| available.iter().any(|e| e.extension_name_as_c_str() == Ok(name)),
        );
        let mut more = *info;
        more.pp_enabled_extension_names = names.as_ptr();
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
        let mut state = STATE.lock();
        let Some(instance) = state.instances.iter().find(|i| i.key == k) else {
            return result;
        };
        let load = |name: &CStr| -> *const c_void {
            match gdpa(device, name.as_ptr()) {
                Some(f) => f as *const c_void,
                None => null(),
            }
        };
        let gpu = Gpu::new(instance, physical, device, load, set_loader_data, capable);
        let data = DeviceData { key: key(device.as_raw()), gdpa, gpu, queues: Vec::new(), swapchains: Vec::new() };
        state.devices.push(data);
        result
    }
}

unsafe extern "system" fn destroy_device(device: vk::Device, allocator: *const vk::AllocationCallbacks<'_>) {
    if device == vk::Device::null() {
        return;
    }
    // SAFETY: a valid device
    let k = unsafe { key(device.as_raw()) };
    let mut state = STATE.lock();
    let Some(at) = state.devices.iter().position(|d| d.key == k) else { return };
    let data = state.devices.swap_remove(at);
    if state.capture.as_ref().is_some_and(|c| c.device == device)
        && let Some(capture) = state.capture.take()
    {
        capture.destroy(&data.gpu);
    }
    drop(state);
    // SAFETY: forwarding the call
    unsafe { (data.gpu.device.fp_v1_0().destroy_device)(device, allocator) };
}

/// Remembers which queue family a queue belongs to: its command pool must match.
fn remember_queue(device: vk::Device, queue: vk::Queue, family: u32) {
    // SAFETY: a valid device
    let k = unsafe { key(device.as_raw()) };
    let mut state = STATE.lock();
    if let Some(d) = state.devices.iter_mut().find(|d| d.key == k)
        && !d.queues.iter().any(|q| q.0 == queue)
    {
        d.queues.push((queue, family));
    }
}

/// The next layer's device functions.
fn device_functions(device: vk::Device) -> Option<ash::Device> {
    // SAFETY: a valid device
    let k = unsafe { key(device.as_raw()) };
    STATE.lock().devices.iter().find(|d| d.key == k).map(|d| d.gpu.device.clone())
}

unsafe extern "system" fn get_device_queue(device: vk::Device, family: u32, index: u32, out: *mut vk::Queue) {
    let Some(next) = device_functions(device) else { return };
    // SAFETY: forwarding the call, then reading what it wrote
    unsafe {
        (next.fp_v1_0().get_device_queue)(device, family, index, out);
        remember_queue(device, *out, family);
    }
}

unsafe extern "system" fn get_device_queue2(
    device: vk::Device,
    info: *const vk::DeviceQueueInfo2<'_>,
    out: *mut vk::Queue,
) {
    let Some(next) = device_functions(device) else { return };
    // SAFETY: forwarding the call, then reading what it wrote
    unsafe {
        (next.fp_v1_1().get_device_queue2)(device, info, out);
        if *out != vk::Queue::null() {
            remember_queue(device, *out, (*info).queue_family_index);
        }
    }
}

unsafe extern "system" fn create_swapchain(
    device: vk::Device,
    info: *const vk::SwapchainCreateInfoKHR<'_>,
    allocator: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::SwapchainKHR,
) -> vk::Result {
    // SAFETY: a valid device and create info
    unsafe {
        let k = key(device.as_raw());
        let state = STATE.lock();
        let Some(data) = state.devices.iter().find(|d| d.key == k) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let fns = data.gpu.swapchain.clone();
        drop(state);
        // the copy reads the swapchain's images
        let mut more = *info;
        more.image_usage |= vk::ImageUsageFlags::TRANSFER_SRC;
        let mut readable = true;
        let mut result = (fns.create_swapchain_khr)(device, &more, allocator, out);
        if result != vk::Result::SUCCESS {
            readable = false;
            result = (fns.create_swapchain_khr)(device, info, allocator, out);
        }
        if result != vk::Result::SUCCESS || !readable {
            return result;
        }
        let swapchain = *out;
        let mut count = 0;
        let mut images = Vec::new();
        if (fns.get_swapchain_images_khr)(device, swapchain, &mut count, null_mut()) == vk::Result::SUCCESS {
            images.resize(count as usize, vk::Image::null());
            let _ = (fns.get_swapchain_images_khr)(device, swapchain, &mut count, images.as_mut_ptr());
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
    allocator: *const vk::AllocationCallbacks<'_>,
) {
    // SAFETY: a valid device
    let k = unsafe { key(device.as_raw()) };
    let mut state = STATE.lock();
    let Some(at) = state.devices.iter().position(|d| d.key == k) else { return };
    state.devices[at].swapchains.retain(|s| s.handle != swapchain);
    if state.target == swapchain {
        state.target = vk::SwapchainKHR::null();
    }
    if state.capture.as_ref().is_some_and(|c| c.swapchain == swapchain)
        && let Some(capture) = state.capture.take()
    {
        capture.destroy(&state.devices[at].gpu);
    }
    let fns = state.devices[at].gpu.swapchain.clone();
    drop(state);
    // SAFETY: forwarding the call
    unsafe { (fns.destroy_swapchain_khr)(device, swapchain, allocator) };
}

unsafe extern "system" fn queue_present(queue: vk::Queue, info: *const vk::PresentInfoKHR<'_>) -> vk::Result {
    // SAFETY: a valid queue and present info
    unsafe {
        let k = key(queue.as_raw());
        let mut state = STATE.lock();
        let Some(at) = state.devices.iter().position(|d| d.key == k) else {
            return vk::Result::ERROR_DEVICE_LOST;
        };
        let next = state.devices[at].gpu.swapchain.queue_present_khr;
        let signal = state.before_present(at, queue, &*info);
        drop(state);
        match signal {
            Some(semaphore) => {
                // the present now waits for the copy, which waits for what the app's present waited for
                let mut more = *info;
                more.p_wait_semaphores = &semaphore;
                more.wait_semaphore_count = 1;
                next(queue, &more)
            }
            None => next(queue, info),
        }
    }
}

impl State {
    /// Copies the frame Nightcap asked for. Returns the semaphore the present must now wait on, if the
    /// app's own wait semaphores were consumed by the copy.
    ///
    /// # Safety
    /// Called within `vkQueuePresentKHR` on `queue`, with its present info.
    unsafe fn before_present(
        &mut self,
        at: usize,
        queue: vk::Queue,
        info: &vk::PresentInfoKHR<'_>,
    ) -> Option<vk::Semaphore> {
        let State { devices, link, target, capture, .. } = self;
        let device = &devices[at];
        if !device.gpu.capable {
            return None;
        }
        // SAFETY: the present info's arrays have swapchain_count elements
        let (presented, indices) = unsafe {
            (
                core::slice::from_raw_parts(info.p_swapchains, info.swapchain_count as usize),
                core::slice::from_raw_parts(info.p_image_indices, info.swapchain_count as usize),
            )
        };
        let area = |s: &Swapchain| u64::from(s.extent.width) * u64::from(s.extent.height);
        let current = device.swapchains.iter().find(|s| s.handle == *target).map_or(0, area);
        // the largest window that is showing frames; small popouts and helper windows don't count
        let larger = device
            .swapchains
            .iter()
            .filter(|s| presented.contains(&s.handle))
            .filter(|s| s.extent.width >= 320 && s.extent.height >= 240 && area(s) > current)
            .max_by_key(|s| area(s));
        if let Some(s) = larger {
            *target = s.handle;
        }
        let index = presented.iter().position(|&s| s == *target)?;
        if !link.poll(&device.gpu.uuid) || !link.requested {
            return None;
        }
        let swapchain = device.swapchains.iter().find(|s| s.handle == *target)?;
        if capture.as_ref().is_none_or(|c| c.swapchain != swapchain.handle) {
            if let Some(old) = capture.take()
                && let Some(owner) = devices.iter().find(|d| d.gpu.device.handle() == old.device)
            {
                old.destroy(&owner.gpu);
            }
            let family = device.queues.iter().find(|q| q.0 == queue).map(|q| q.1)?;
            *capture = Capture::new(&device.gpu, swapchain, family);
            link.texture_sent = false;
        }
        let capture = capture.as_mut()?;
        let image = indices[index] as usize;
        // SAFETY: the present info's wait semaphores
        let waits = unsafe {
            if info.wait_semaphore_count == 0 {
                &[]
            } else {
                core::slice::from_raw_parts(info.p_wait_semaphores, info.wait_semaphore_count as usize)
            }
        };
        let source = *swapchain.images.get(image)?;
        // SAFETY: we are inside the present of this image on this queue
        unsafe { capture.copy(&device.gpu, queue, source, image, waits, link) }
    }
}
