//! The GPU half of the capture: the game's dmabuf imported through EGL into a GL texture, blitted into a
//! plain one (CUDA can't register the imported one), and copied with CUDA into the encoder's frames. Every
//! library is loaded at runtime: nothing of the GPU stack is needed to build.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::{null, null_mut};

use anyhow::{Context as _, Result, bail};
use ffmpeg_next as ffmpeg;
use ffmpeg_next::ffi;

use super::protocol::Msg;

type EglDisplay = *mut c_void;
type EglDevice = *mut c_void;
type EglImage = *mut c_void;

const EGL_NONE: isize = 0x3038;
const EGL_EXTENSIONS: i32 = 0x3055;
const EGL_PLATFORM_DEVICE_EXT: u32 = 0x313F;
const EGL_OPENGL_API: u32 = 0x30A2;
const EGL_CONTEXT_PRIORITY_LEVEL_IMG: i32 = 0x3100;
const EGL_CONTEXT_PRIORITY_HIGH_IMG: i32 = 0x3101;
const EGL_CONTEXT_PRIORITY_REALTIME_NV: i32 = 0x3357;
const EGL_WIDTH: isize = 0x3057;
const EGL_HEIGHT: isize = 0x3056;
const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
const EGL_LINUX_DRM_FOURCC_EXT: isize = 0x3271;
const EGL_DMA_BUF_PLANE0_FD_EXT: isize = 0x3272;
const EGL_DMA_BUF_PLANE0_OFFSET_EXT: isize = 0x3273;
const EGL_DMA_BUF_PLANE0_PITCH_EXT: isize = 0x3274;
const EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT: isize = 0x3443;
const EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT: isize = 0x3444;

const GL_DEVICE_UUID_EXT: u32 = 0x9597;
const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_RGBA8: i32 = 0x8058;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_READ_FRAMEBUFFER: u32 = 0x8CA8;
const GL_DRAW_FRAMEBUFFER: u32 = 0x8CA9;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
const GL_NEAREST: u32 = 0x2600;

const CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY: u32 = 1;
const CU_MEMORYTYPE_DEVICE: u32 = 2;
const CU_MEMORYTYPE_ARRAY: u32 = 3;

/// # Safety
/// `T` is the function pointer type of `p`.
unsafe fn function<T: Copy>(p: *mut c_void, name: &CStr) -> Result<T> {
    if p.is_null() {
        bail!("no {}", name.to_string_lossy());
    }
    // SAFETY: a data pointer to a function, converted to its type
    Ok(unsafe { std::mem::transmute_copy(&p) })
}

/// A shared library, never unloaded; a lookup of its symbols.
fn library(name: &CStr) -> Result<impl Fn(&CStr) -> *mut c_void> {
    // SAFETY: a NUL-terminated name
    let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
    if handle.is_null() {
        bail!("can't load {}", name.to_string_lossy());
    }
    // SAFETY: the handle stays loaded
    Ok(move |symbol: &CStr| unsafe { libc::dlsym(handle, symbol.as_ptr()) })
}

macro_rules! functions {
    ($name:ident { $($field:ident: $symbol:literal fn($($arg:ty),*) $(-> $ret:ty)?;)* }) => {
        struct $name { $($field: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)* }
        impl $name {
            fn load(get: impl Fn(&CStr) -> *mut c_void) -> Result<$name> {
                // SAFETY: the types are those of the named functions
                unsafe { Ok($name { $($field: function(get($symbol), $symbol)?,)* }) }
            }
        }
    };
}

functions!(Egl {
    query_devices: c"eglQueryDevicesEXT" fn(i32, *mut EglDevice, *mut i32) -> u32;
    query_device_string: c"eglQueryDeviceStringEXT" fn(EglDevice, i32) -> *const c_char;
    get_platform_display: c"eglGetPlatformDisplayEXT" fn(u32, EglDevice, *const i32) -> EglDisplay;
    initialize: c"eglInitialize" fn(EglDisplay, *mut i32, *mut i32) -> u32;
    terminate: c"eglTerminate" fn(EglDisplay) -> u32;
    bind_api: c"eglBindAPI" fn(u32) -> u32;
    create_context: c"eglCreateContext" fn(EglDisplay, *const c_void, *const c_void, *const i32) -> *mut c_void;
    make_current: c"eglMakeCurrent" fn(EglDisplay, *const c_void, *const c_void, *const c_void) -> u32;
    create_image: c"eglCreateImage" fn(EglDisplay, *const c_void, u32, *const c_void, *const isize) -> EglImage;
    destroy_image: c"eglDestroyImage" fn(EglDisplay, EglImage) -> u32;
});

functions!(Gl {
    get_unsigned_bytes: c"glGetUnsignedBytei_vEXT" fn(u32, u32, *mut u8);
    get_error: c"glGetError" fn() -> u32;
    gen_textures: c"glGenTextures" fn(i32, *mut u32);
    delete_textures: c"glDeleteTextures" fn(i32, *const u32);
    bind_texture: c"glBindTexture" fn(u32, u32);
    tex_image: c"glTexImage2D" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void);
    image_target_texture: c"glEGLImageTargetTexture2DOES" fn(u32, EglImage);
    gen_framebuffers: c"glGenFramebuffers" fn(i32, *mut u32);
    delete_framebuffers: c"glDeleteFramebuffers" fn(i32, *const u32);
    bind_framebuffer: c"glBindFramebuffer" fn(u32, u32);
    framebuffer_texture: c"glFramebufferTexture2D" fn(u32, u32, u32, u32, i32);
    blit: c"glBlitFramebuffer" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32);
    finish: c"glFinish" fn();
});

#[repr(C)]
struct CuMemcpy2d {
    src_x: usize,
    src_y: usize,
    src_type: u32,
    src_host: *const c_void,
    src_device: u64,
    src_array: *mut c_void,
    src_pitch: usize,
    dst_x: usize,
    dst_y: usize,
    dst_type: u32,
    dst_host: *mut c_void,
    dst_device: u64,
    dst_array: *mut c_void,
    dst_pitch: usize,
    width_bytes: usize,
    height: usize,
}

functions!(Cuda {
    push: c"cuCtxPushCurrent_v2" fn(*mut c_void) -> i32;
    pop: c"cuCtxPopCurrent_v2" fn(*mut *mut c_void) -> i32;
    register_image: c"cuGraphicsGLRegisterImage" fn(*mut *mut c_void, u32, u32, u32) -> i32;
    unregister: c"cuGraphicsUnregisterResource" fn(*mut c_void) -> i32;
    map: c"cuGraphicsMapResources" fn(u32, *mut *mut c_void, *mut c_void) -> i32;
    unmap: c"cuGraphicsUnmapResources" fn(u32, *mut *mut c_void, *mut c_void) -> i32;
    mapped_array: c"cuGraphicsSubResourceGetMappedArray" fn(*mut *mut c_void, *mut c_void, u32, u32) -> i32;
    copy: c"cuMemcpy2D_v2" fn(*const CuMemcpy2d) -> i32;
});

/// The start of FFmpeg's `AVCUDADeviceContext`.
#[repr(C)]
struct CudaDeviceContext {
    cuda_ctx: *mut c_void,
}

fn cu(result: i32, what: &str) -> Result<()> {
    if result != 0 {
        bail!("CUDA failed {what} ({result})");
    }
    Ok(())
}

/// A GL context on the game's GPU and FFmpeg's CUDA device on it.
pub struct Gpu {
    egl: Egl,
    gl: Gl,
    cuda: Cuda,
    display: EglDisplay,
    device: *mut ffi::AVBufferRef,
}

impl Gpu {
    /// On the NVIDIA GPU the game renders on (`uuid`).
    pub fn new(uuid: &[u8; 16]) -> Result<Gpu> {
        let egl_library = library(c"libEGL.so.1")?;
        // SAFETY: the type of eglGetProcAddress
        let proc_address: unsafe extern "C" fn(*const c_char) -> *mut c_void =
            unsafe { function(egl_library(c"eglGetProcAddress"), c"eglGetProcAddress")? };
        // SAFETY: a NUL-terminated name
        let get = |name: &CStr| unsafe { proc_address(name.as_ptr()) };
        let egl = Egl::load(get)?;
        let (display, gl) = open_display(&egl, get, uuid)?;
        let cuda = Cuda::load(library(c"libcuda.so.1")?)?;
        let mut device = null_mut();
        // SAFETY: FFmpeg fills in the device
        let r = unsafe {
            ffi::av_hwdevice_ctx_create(&mut device, ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA, null(), null_mut(), 0)
        };
        if r < 0 {
            bail!("no CUDA device: {}", ffmpeg::Error::from(r));
        }
        Ok(Gpu { egl, gl, cuda, display, device })
    }

    /// Runs `f` with FFmpeg's CUDA context current on this thread.
    fn with_cuda<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        // SAFETY: the device context is FFmpeg's CUDA one
        unsafe {
            let hw = (*(*self.device).data.cast::<ffi::AVHWDeviceContext>()).hwctx.cast::<CudaDeviceContext>();
            cu((self.cuda.push)((*hw).cuda_ctx), "taking the context")?;
        }
        let out = f();
        let mut popped = null_mut();
        // SAFETY: pops the context pushed above
        unsafe { (self.cuda.pop)(&mut popped) };
        out
    }

    /// Takes the game's shared image (`texture` describes it, `fd` is its dmabuf) and makes the encoder
    /// frames of its size.
    pub fn import(&self, texture: &Msg, fd: i32) -> Result<Image<'_>> {
        let (width, height) = (texture.width as i32, texture.height as i32);
        let mut image = Image {
            gpu: self,
            width: texture.width,
            height: texture.height,
            egl_image: null_mut(),
            textures: [0; 2],
            framebuffers: [0; 2],
            resource: null_mut(),
            frames: null_mut(),
        };
        // SAFETY: the GL context is current on this thread; the objects are freed by Image's drop
        unsafe {
            (self.gl.gen_textures)(1, &mut image.textures[1]);
            (self.gl.gen_framebuffers)(2, image.framebuffers.as_mut_ptr());
            let plain = image.textures[1];
            (self.gl.bind_texture)(GL_TEXTURE_2D, plain);
            (self.gl.tex_image)(GL_TEXTURE_2D, 0, GL_RGBA8, width, height, 0, GL_RGBA, GL_UNSIGNED_BYTE, null());
            let draw = image.framebuffers[1];
            (self.gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, draw);
            (self.gl.framebuffer_texture)(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, plain, 0);
        }
        image.bind_source(texture, fd)?;
        self.with_cuda(|| {
            // SAFETY: a plain 2D texture of this context
            let r = unsafe {
                (self.cuda.register_image)(
                    &mut image.resource,
                    image.textures[1],
                    GL_TEXTURE_2D,
                    CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY,
                )
            };
            cu(r, "registering the texture")
        })?;
        // SAFETY: FFmpeg allocates and initialises the frames context
        unsafe {
            image.frames = ffi::av_hwframe_ctx_alloc(self.device);
            if image.frames.is_null() {
                bail!("no CUDA frames");
            }
            let frames = (*image.frames).data.cast::<ffi::AVHWFramesContext>();
            (*frames).format = ffi::AVPixelFormat::AV_PIX_FMT_CUDA;
            // GL_RGBA8 holds R, G, B, A bytes; the blit already swizzled a BGRA source
            (*frames).sw_format = ffi::AVPixelFormat::AV_PIX_FMT_RGB0;
            (*frames).width = width;
            (*frames).height = height;
            if ffi::av_hwframe_ctx_init(image.frames) < 0 {
                bail!("can't make CUDA frames of {width}x{height}");
            }
        }
        Ok(image)
    }

    /// Releases the CUDA device and the GL context. The process should then leave with `_exit`: the default
    /// teardown order deadlocks in the NVIDIA driver.
    pub fn close(mut self) {
        // SAFETY: our device and display
        unsafe {
            ffi::av_buffer_unref(&mut self.device);
            (self.egl.make_current)(self.display, null(), null(), null());
            (self.egl.terminate)(self.display);
        }
    }
}

fn open_display(egl: &Egl, get: impl Fn(&CStr) -> *mut c_void, uuid: &[u8; 16]) -> Result<(EglDisplay, Gl)> {
    let mut devices = [null_mut(); 8];
    let mut count = 0;
    // SAFETY: room for `devices.len()` devices
    if unsafe { (egl.query_devices)(devices.len() as i32, devices.as_mut_ptr(), &mut count) } == 0 {
        bail!("EGL lists no GPUs");
    }
    for &device in &devices[..count as usize] {
        // SAFETY: a device EGL listed
        unsafe {
            let extensions = (egl.query_device_string)(device, EGL_EXTENSIONS);
            if extensions.is_null() || !CStr::from_ptr(extensions).to_string_lossy().contains("EGL_NV_device_cuda") {
                continue;
            }
            let display = (egl.get_platform_display)(EGL_PLATFORM_DEVICE_EXT, device, null());
            if display.is_null() || (egl.initialize)(display, null_mut(), null_mut()) == 0 {
                continue;
            }
            (egl.bind_api)(EGL_OPENGL_API);
            let context = create_context(egl, display);
            if context.is_null() || (egl.make_current)(display, null(), null(), context) == 0 {
                continue;
            }
            let gl = Gl::load(&get)?;
            let mut ours = [0; 16];
            (gl.get_unsigned_bytes)(GL_DEVICE_UUID_EXT, 0, ours.as_mut_ptr());
            if &ours == uuid {
                return Ok((display, gl));
            }
            (egl.make_current)(display, null(), null(), null());
        }
    }
    bail!("the game doesn't render on an NVIDIA GPU that Nightcap can use");
}

/// A GL context that goes ahead of the game's work on the GPU, as far as the driver grants it: every frame
/// waits for its blit, and a game that keeps the GPU busy otherwise holds that up for over 100 ms.
///
/// # Safety
/// `display` is initialised, with the OpenGL API bound.
unsafe fn create_context(egl: &Egl, display: EglDisplay) -> *mut c_void {
    for level in [EGL_CONTEXT_PRIORITY_REALTIME_NV, EGL_CONTEXT_PRIORITY_HIGH_IMG] {
        let attributes = [EGL_CONTEXT_PRIORITY_LEVEL_IMG, level, EGL_NONE as i32];
        // SAFETY: an attribute list ending in EGL_NONE
        let context = unsafe { (egl.create_context)(display, null(), null(), attributes.as_ptr()) };
        if !context.is_null() {
            log::info!("GPU priority {level:#x}");
            return context;
        }
    }
    // SAFETY: no attributes
    unsafe { (egl.create_context)(display, null(), null(), null()) }
}

/// The game's shared image on the GPU, and the encoder frames of its size.
pub struct Image<'a> {
    gpu: &'a Gpu,
    pub width: u32,
    pub height: u32,
    egl_image: EglImage,
    /// The imported texture, and the plain one the frames are copied from.
    textures: [u32; 2],
    framebuffers: [u32; 2],
    resource: *mut c_void,
    frames: *mut ffi::AVBufferRef,
}

impl Image<'_> {
    /// The `AVHWFramesContext` the encoder takes frames from.
    pub fn frames_context(&self) -> *mut ffi::AVBufferRef {
        self.frames
    }

    /// Replaces the shared image with another of the same size (the game made its swapchain anew). The last
    /// taken content stays.
    pub fn replace(&mut self, texture: &Msg, fd: i32) -> Result<()> {
        // SAFETY: our texture and image; zero names and null handles are ignored
        unsafe {
            (self.gpu.gl.delete_textures)(1, &self.textures[0]);
            if !self.egl_image.is_null() {
                (self.gpu.egl.destroy_image)(self.gpu.display, self.egl_image);
                self.egl_image = null_mut();
            }
        }
        self.bind_source(texture, fd)
    }

    /// Imports the dmabuf as the texture `take` reads.
    fn bind_source(&mut self, texture: &Msg, fd: i32) -> Result<()> {
        let gpu = self.gpu;
        let attributes = [
            EGL_WIDTH,
            texture.width as isize,
            EGL_HEIGHT,
            texture.height as isize,
            EGL_LINUX_DRM_FOURCC_EXT,
            texture.fourcc as isize,
            EGL_DMA_BUF_PLANE0_FD_EXT,
            fd as isize,
            EGL_DMA_BUF_PLANE0_OFFSET_EXT,
            texture.offset as isize,
            EGL_DMA_BUF_PLANE0_PITCH_EXT,
            texture.stride as isize,
            EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT,
            (texture.modifier & 0xffff_ffff) as isize,
            EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT,
            (texture.modifier >> 32) as isize,
            EGL_NONE,
        ];
        // SAFETY: the GL context is current on this thread; the objects are freed by Image's drop
        unsafe {
            self.egl_image =
                (gpu.egl.create_image)(gpu.display, null(), EGL_LINUX_DMA_BUF_EXT, null(), attributes.as_ptr());
            if self.egl_image.is_null() {
                bail!("EGL can't import the game's image");
            }
            (gpu.gl.gen_textures)(1, &mut self.textures[0]);
            let source = self.textures[0];
            (gpu.gl.bind_texture)(GL_TEXTURE_2D, source);
            (gpu.gl.image_target_texture)(GL_TEXTURE_2D, self.egl_image);
            (gpu.gl.bind_framebuffer)(GL_READ_FRAMEBUFFER, self.framebuffers[0]);
            (gpu.gl.framebuffer_texture)(GL_READ_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, source, 0);
            let error = (gpu.gl.get_error)();
            if error != 0 {
                bail!("GL can't use the game's image (error {error:#x})");
            }
        }
        Ok(())
    }

    /// Takes the shared image's current content; the game may write it again afterwards.
    pub fn take(&self) {
        let (w, h) = (self.width as i32, self.height as i32);
        // SAFETY: the framebuffers are bound and complete
        unsafe {
            (self.gpu.gl.blit)(0, 0, w, h, 0, 0, w, h, GL_COLOR_BUFFER_BIT, GL_NEAREST);
            (self.gpu.gl.finish)();
        }
    }

    /// The last taken content as an encoder frame.
    pub fn frame(&mut self) -> Result<ffmpeg::frame::Video> {
        let mut frame = ffmpeg::frame::Video::empty();
        // SAFETY: an initialised frames context and an empty frame; the first plane is then a CUDA pointer
        // with `linesize[0]` pitch
        let (destination, pitch) = unsafe {
            if ffi::av_hwframe_get_buffer(self.frames, frame.as_mut_ptr(), 0) < 0 {
                bail!("out of CUDA frames");
            }
            ((*frame.as_ptr()).data[0] as u64, (*frame.as_ptr()).linesize[0] as usize)
        };
        let (gpu, resource) = (self.gpu, &mut self.resource);
        let (width, height) = (self.width as usize, self.height as usize);
        gpu.with_cuda(|| {
            // SAFETY: a registered resource, mapped for the copy
            unsafe {
                cu((gpu.cuda.map)(1, resource, null_mut()), "mapping the texture")?;
                let mut array = null_mut();
                let mut r = (gpu.cuda.mapped_array)(&mut array, *resource, 0, 0);
                if r == 0 {
                    r = (gpu.cuda.copy)(&CuMemcpy2d {
                        src_x: 0,
                        src_y: 0,
                        src_type: CU_MEMORYTYPE_ARRAY,
                        src_host: null(),
                        src_device: 0,
                        src_array: array,
                        src_pitch: 0,
                        dst_x: 0,
                        dst_y: 0,
                        dst_type: CU_MEMORYTYPE_DEVICE,
                        dst_host: null_mut(),
                        dst_device: destination,
                        dst_array: null_mut(),
                        dst_pitch: pitch,
                        width_bytes: width * 4,
                        height,
                    });
                }
                (gpu.cuda.unmap)(1, resource, null_mut());
                cu(r, "copying the frame")
            }
        })
        .context("copying the frame")?;
        Ok(frame)
    }
}

impl Drop for Image<'_> {
    fn drop(&mut self) {
        let gpu = self.gpu;
        if !self.resource.is_null() {
            let resource = self.resource;
            let _ = gpu.with_cuda(|| {
                // SAFETY: registered in import
                cu(unsafe { (gpu.cuda.unregister)(resource) }, "unregistering the texture")
            });
        }
        // SAFETY: our objects; zero names and null handles are ignored
        unsafe {
            ffi::av_buffer_unref(&mut self.frames);
            (gpu.gl.delete_framebuffers)(2, self.framebuffers.as_ptr());
            (gpu.gl.delete_textures)(2, self.textures.as_ptr());
            if !self.egl_image.is_null() {
                (gpu.egl.destroy_image)(gpu.display, self.egl_image);
            }
        }
    }
}
