//! The functions of the next layer (or the driver), loaded per instance and device.

use alloc::vec::Vec;
use core::ffi::CStr;

use vulkanalia_sys as vk;

/// A function of the next layer by name.
///
/// # Safety
/// `T` must be the function pointer type of the function `name` names.
pub unsafe fn function<T: Copy>(get: &impl Fn(&CStr) -> vk::PFN_vkVoidFunction, name: &CStr) -> Option<T> {
    // SAFETY: a function pointer converted to the named function's type
    get(name).map(|f| unsafe { core::mem::transmute_copy(&f) })
}

/// A struct of next-layer functions, all of which must exist.
macro_rules! functions {
    ($(#[$doc:meta])* $name:ident { $($field:ident: $pfn:ident = $symbol:literal,)* }) => {
        $(#[$doc])*
        #[derive(Clone, Copy)]
        pub struct $name { $(pub $field: vk::$pfn,)* }

        impl $name {
            pub fn load(get: &impl Fn(&core::ffi::CStr) -> vk::PFN_vkVoidFunction) -> Option<$name> {
                // SAFETY: each field has the type of the function it names
                unsafe { Some($name { $($field: $crate::next::function(get, $symbol)?,)* }) }
            }
        }
    };
}
pub(crate) use functions;

functions!(Destroyers {
    destroy_device: PFN_vkDestroyDevice = c"vkDestroyDevice",
    get_device_queue: PFN_vkGetDeviceQueue = c"vkGetDeviceQueue",
});

functions!(SwapchainFunctions {
    create: PFN_vkCreateSwapchainKHR = c"vkCreateSwapchainKHR",
    destroy: PFN_vkDestroySwapchainKHR = c"vkDestroySwapchainKHR",
    images: PFN_vkGetSwapchainImagesKHR = c"vkGetSwapchainImagesKHR",
    present: PFN_vkQueuePresentKHR = c"vkQueuePresentKHR",
});

pub struct InstanceData {
    /// The loader's dispatch table pointer, shared by the instance and its physical devices.
    pub key: usize,
    pub gipa: vk::PFN_vkGetInstanceProcAddr,
    pub instance: vk::Instance,
    pub destroy: vk::PFN_vkDestroyInstance,
    pub extensions: vk::PFN_vkEnumerateDeviceExtensionProperties,
    pub memory: vk::PFN_vkGetPhysicalDeviceMemoryProperties,
    pub properties2: Option<vk::PFN_vkGetPhysicalDeviceProperties2>,
    pub format_properties2: Option<vk::PFN_vkGetPhysicalDeviceFormatProperties2>,
    pub image_format_properties2: Option<vk::PFN_vkGetPhysicalDeviceImageFormatProperties2>,
}

pub struct Swapchain {
    pub handle: vk::SwapchainKHR,
    pub format: vk::Format,
    pub extent: vk::Extent2D,
    pub color_space: vk::ColorSpaceKHR,
    pub images: Vec<vk::Image>,
}

pub struct DeviceData {
    pub key: usize,
    pub device: vk::Device,
    pub gdpa: vk::PFN_vkGetDeviceProcAddr,
    pub destroyers: Destroyers,
    pub get_device_queue2: Option<vk::PFN_vkGetDeviceQueue2>,
    pub swapchain: Option<SwapchainFunctions>,
    /// Set when the device can share images with Nightcap.
    pub gpu: Option<crate::capture::Gpu>,
    pub queues: Vec<(vk::Queue, u32)>,
    pub swapchains: Vec<Swapchain>,
}
