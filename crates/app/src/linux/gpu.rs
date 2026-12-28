//! The GPU half of the capture: the game's dmabuf imported through EGL into a GL texture, drawn as BT.709
//! NV12 into two plain ones (`colour`; CUDA can't register the imported one), and copied with CUDA into the
//! encoder's frames. CUDA has the two planes through EGL images, which it needs no mapping for: of every
//! `cuGraphicsMapResources` and unmap of its GL interop the driver keeps some 65 bytes for as long as the process
//! lives, at 60 a second 15 MB an hour. That interop is what is left where CUDA refuses the images. Every library
//! is loaded at runtime: nothing of the GPU stack is needed to build.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::{null, null_mut};

use anyhow::{Context as _, Result, bail};
use ffmpeg_next as ffmpeg;
use ffmpeg_next::ffi;

use super::protocol::{Msg, SLOTS};
use crate::colour::{self, Source};
use crate::encode::{self, Codec, VideoEncoder, VideoSettings};
use crate::probe::Probe;

type EglDisplay = *mut c_void;
type EglDevice = *mut c_void;
type EglImage = *mut c_void;

const EGL_NONE: isize = 0x3038;
const EGL_EXTENSIONS: i32 = 0x3055;
const EGL_PLATFORM_DEVICE_EXT: u32 = 0x313F;
const EGL_OPENGL_API: u32 = 0x30A2;
const EGL_GL_TEXTURE_2D: u32 = 0x30B1;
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
const GL_R8: i32 = 0x8229;
const GL_RED: u32 = 0x1903;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_DRAW_FRAMEBUFFER: u32 = 0x8CA9;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
const GL_NEAREST: i32 = 0x2600;
const GL_TRIANGLES: u32 = 0x0004;
const GL_VERTEX_SHADER: u32 = 0x8B31;
const GL_FRAGMENT_SHADER: u32 = 0x8B30;
const GL_COMPILE_STATUS: u32 = 0x8B81;
const GL_LINK_STATUS: u32 = 0x8B82;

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
    current_context: c"eglGetCurrentContext" fn() -> *mut c_void;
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
    tex_parameter: c"glTexParameteri" fn(u32, u32, i32);
    viewport: c"glViewport" fn(i32, i32, i32, i32);
    draw_arrays: c"glDrawArrays" fn(u32, i32, i32);
    finish: c"glFinish" fn();
    create_shader: c"glCreateShader" fn(u32) -> u32;
    shader_source: c"glShaderSource" fn(u32, i32, *const *const c_char, *const i32);
    compile_shader: c"glCompileShader" fn(u32);
    get_shader: c"glGetShaderiv" fn(u32, u32, *mut i32);
    shader_log: c"glGetShaderInfoLog" fn(u32, i32, *mut i32, *mut c_char);
    delete_shader: c"glDeleteShader" fn(u32);
    create_program: c"glCreateProgram" fn() -> u32;
    attach_shader: c"glAttachShader" fn(u32, u32);
    link_program: c"glLinkProgram" fn(u32);
    get_program: c"glGetProgramiv" fn(u32, u32, *mut i32);
    use_program: c"glUseProgram" fn(u32);
    uniform_location: c"glGetUniformLocation" fn(u32, *const c_char) -> i32;
    uniform_int: c"glUniform1i" fn(i32, i32);
    uniform_float: c"glUniform1f" fn(i32, f32);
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
    register_image: c"cuGraphicsEGLRegisterImage" fn(*mut *mut c_void, EglImage, u32) -> i32;
    register_texture: c"cuGraphicsGLRegisterImage" fn(*mut *mut c_void, u32, u32, u32) -> i32;
    map: c"cuGraphicsMapResources" fn(u32, *mut *mut c_void, *mut c_void) -> i32;
    unmap: c"cuGraphicsUnmapResources" fn(u32, *mut *mut c_void, *mut c_void) -> i32;
    mapped_array: c"cuGraphicsSubResourceGetMappedArray" fn(*mut *mut c_void, *mut c_void, u32, u32) -> i32;
    unregister: c"cuGraphicsUnregisterResource" fn(*mut c_void) -> i32;
    egl_frame: c"cuGraphicsResourceGetMappedEglFrame" fn(*mut CuEglFrame, *mut c_void, u32, u32) -> i32;
    copy: c"cuMemcpy2D_v2" fn(*const CuMemcpy2d) -> i32;
    synchronize: c"cuCtxSynchronize" fn() -> i32;
});

/// Room for CUDA's `CUeglFrame`, which starts with the arrays of a frame made of them.
#[repr(C)]
struct CuEglFrame {
    arrays: [*mut c_void; 3],
    rest: [u64; 61],
}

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

const VERTEX: &str = "#version 330
void main() {
    // one triangle over the whole target
    gl_Position = vec4(float((gl_VertexID & 1) << 2) - 1.0, float((gl_VertexID & 2) << 1) - 1.0, 0.0, 1.0);
}
";
const GLSL_HEAD: &str = "#version 330
#define float2 vec2
#define float3 vec3
#define lerp mix
#define saturate(x) clamp(x, 0.0, 1.0)
uniform sampler2D source;
uniform int mode;
uniform float paper_white;
out vec4 result;
";
const LUMA_MAIN: &str = "
void main() {
    result = vec4(luma(to_sdr(texelFetch(source, ivec2(gl_FragCoord.xy), 0).rgb, mode, paper_white)));
}
";
/// The chroma plane is one of bytes as wide as the luma's, U in the even columns and V in the odd ones: CUDA
/// takes no two-channel EGL image.
const CHROMA_MAIN: &str = "
void main() {
    ivec2 pixel = ivec2(gl_FragCoord.xy);
    ivec2 at = ivec2(pixel.x & ~1, 2 * pixel.y);
    vec3 sum = vec3(0.0);
    for (int i = 0; i < 4; i++)
        sum += to_sdr(texelFetch(source, at + ivec2(i & 1, i >> 1), 0).rgb, mode, paper_white);
    result = vec4(chroma(sum / 4.0)[pixel.x & 1]);
}
";

/// A program that draws one plane, and where its `mode` goes.
#[derive(Clone, Copy)]
struct Program {
    name: u32,
    mode: i32,
}

fn compile(gl: &Gl, kind: u32, source: &str) -> Result<u32> {
    let source = std::ffi::CString::new(source)?;
    // SAFETY: the GL context is current on this thread; the source is NUL-terminated
    unsafe {
        let shader = (gl.create_shader)(kind);
        (gl.shader_source)(shader, 1, &source.as_ptr(), null());
        (gl.compile_shader)(shader);
        let mut done = 0;
        (gl.get_shader)(shader, GL_COMPILE_STATUS, &mut done);
        if done == 0 {
            let mut log = [0 as c_char; 1024];
            (gl.shader_log)(shader, log.len() as i32, null_mut(), log.as_mut_ptr());
            bail!("GL can't compile a shader: {}", CStr::from_ptr(log.as_ptr()).to_string_lossy());
        }
        Ok(shader)
    }
}

fn program(gl: &Gl, main: &str) -> Result<Program> {
    let fragment = format!("{GLSL_HEAD}{}{main}", colour::SHADER);
    let shaders = [compile(gl, GL_VERTEX_SHADER, VERTEX)?, compile(gl, GL_FRAGMENT_SHADER, &fragment)?];
    // SAFETY: the GL context is current on this thread
    unsafe {
        let name = (gl.create_program)();
        for shader in shaders {
            (gl.attach_shader)(name, shader);
            (gl.delete_shader)(shader);
        }
        (gl.link_program)(name);
        let mut done = 0;
        (gl.get_program)(name, GL_LINK_STATUS, &mut done);
        if done == 0 {
            bail!("GL can't link a shader");
        }
        (gl.use_program)(name);
        (gl.uniform_float)((gl.uniform_location)(name, c"paper_white".as_ptr()), colour::PAPER_WHITE_NITS);
        Ok(Program { name, mode: (gl.uniform_location)(name, c"mode".as_ptr()) })
    }
}

/// What the first NVIDIA GPU encodes. A few frames go through each of NVENC's encoders.
pub fn probe() -> Probe {
    let gpu = gpu_name().map_err(|e| log::info!("no NVIDIA GPU: {e:#}")).ok();
    let encodes = |codec, name| try_codec(codec).map_err(|e| log::info!("no {name} here: {e:#}")).is_ok();
    Probe { gpu, hevc: encodes(Codec::Hevc, "HEVC"), av1: encodes(Codec::Av1, "AV1") }
}

functions!(CudaDevices {
    init: c"cuInit" fn(u32) -> i32;
    device: c"cuDeviceGet" fn(*mut i32, i32) -> i32;
    name: c"cuDeviceGetName" fn(*mut c_char, i32, i32) -> i32;
});

/// The name of the GPU that FFmpeg's CUDA device is on: the first one.
fn gpu_name() -> Result<String> {
    let cuda = CudaDevices::load(library(c"libcuda.so.1")?)?;
    let (mut device, mut name) = (0, [0 as c_char; 256]);
    // SAFETY: out parameters; the name is NUL-terminated within its length
    unsafe {
        cu((cuda.init)(0), "to start")?;
        cu((cuda.device)(&mut device, 0), "to find a GPU")?;
        cu((cuda.name)(name.as_mut_ptr(), name.len() as i32, device), "to name the GPU")?;
        Ok(CStr::from_ptr(name.as_ptr()).to_string_lossy().into_owned())
    }
}

fn try_codec(codec: Codec) -> Result<()> {
    ffmpeg::init()?;
    let (mut device, settings) = (null_mut(), VideoSettings::probe(codec));
    // SAFETY: FFmpeg fills in the device and the frames, which live until the process ends
    unsafe {
        let kind = ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA;
        if ffi::av_hwdevice_ctx_create(&mut device, kind, null(), null_mut(), 0) < 0 {
            bail!("no CUDA device");
        }
        let frames = ffi::av_hwframe_ctx_alloc(device);
        if frames.is_null() {
            bail!("no CUDA frames");
        }
        let context = (*frames).data.cast::<ffi::AVHWFramesContext>();
        (*context).format = ffi::AVPixelFormat::AV_PIX_FMT_CUDA;
        (*context).sw_format = ffi::AVPixelFormat::AV_PIX_FMT_NV12;
        (*context).width = settings.width as i32;
        (*context).height = settings.height as i32;
        if ffi::av_hwframe_ctx_init(frames) < 0 {
            bail!("can't make CUDA frames");
        }
        let mut encoder = VideoEncoder::open_nvenc(settings, ffmpeg::format::Pixel::CUDA, frames)?;
        encode::encode_a_few(&mut encoder, || {
            let mut frame = ffmpeg::frame::Video::empty();
            if ffi::av_hwframe_get_buffer(frames, frame.as_mut_ptr(), 0) < 0 {
                bail!("no free CUDA frame");
            }
            Ok(frame)
        })
    }
}

/// A GL context on the game's GPU and FFmpeg's CUDA device on it.
pub struct Gpu {
    egl: Egl,
    gl: Gl,
    cuda: Cuda,
    display: EglDisplay,
    device: *mut ffi::AVBufferRef,
    /// Draws the luma plane, and the chroma plane.
    programs: [Program; 2],
    /// Whether to try the EGL images; a test turns it off for the GL interop.
    egl_interop: bool,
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
        let programs = [program(&gl, LUMA_MAIN)?, program(&gl, CHROMA_MAIN)?];
        let cuda = Cuda::load(library(c"libcuda.so.1")?)?;
        let mut device = null_mut();
        // SAFETY: FFmpeg fills in the device
        let r = unsafe {
            ffi::av_hwdevice_ctx_create(&mut device, ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA, null(), null_mut(), 0)
        };
        if r < 0 {
            bail!("no CUDA device: {}", ffmpeg::Error::from(r));
        }
        Ok(Gpu { egl, gl, cuda, display, device, programs, egl_interop: true })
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

    /// Makes what the frames of the game's shared images of this size need: the planes to draw them into,
    /// and the encoder frames (of even size, for the chroma's half resolution). The images themselves are
    /// bound slot by slot.
    pub fn image(&self, width: u32, height: u32) -> Result<Image<'_>> {
        let (width, height) = (width as i32 & !1, height as i32 & !1);
        let mut image = Image {
            gpu: self,
            width: width as u32,
            height: height as u32,
            sources: [None; SLOTS],
            planes: [0; 2],
            framebuffers: [0; 2],
            egl_planes: [null_mut(); 2],
            resources: [null_mut(); 2],
            arrays: None,
            frames: null_mut(),
        };
        // SAFETY: the GL context is current on this thread; the objects are freed by Image's drop
        unsafe {
            (self.gl.gen_textures)(2, image.planes.as_mut_ptr());
            (self.gl.gen_framebuffers)(2, image.framebuffers.as_mut_ptr());
            for (plane, h) in [height, height / 2].into_iter().enumerate() {
                (self.gl.bind_texture)(GL_TEXTURE_2D, image.planes[plane]);
                (self.gl.tex_image)(GL_TEXTURE_2D, 0, GL_R8, width, h, 0, GL_RED, GL_UNSIGNED_BYTE, null());
                // without mipmaps the default filter leaves the texture incomplete
                (self.gl.tex_parameter)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
                (self.gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, image.framebuffers[plane]);
                let target = image.planes[plane];
                (self.gl.framebuffer_texture)(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, target, 0);
            }
        }
        self.share_planes(&mut image)?;
        // SAFETY: FFmpeg allocates and initialises the frames context
        unsafe {
            image.frames = ffi::av_hwframe_ctx_alloc(self.device);
            if image.frames.is_null() {
                bail!("no CUDA frames");
            }
            let frames = (*image.frames).data.cast::<ffi::AVHWFramesContext>();
            (*frames).format = ffi::AVPixelFormat::AV_PIX_FMT_CUDA;
            (*frames).sw_format = ffi::AVPixelFormat::AV_PIX_FMT_NV12;
            (*frames).width = width;
            (*frames).height = height;
            if ffi::av_hwframe_ctx_init(image.frames) < 0 {
                bail!("can't make CUDA frames of {width}x{height}");
            }
        }
        Ok(image)
    }

    /// Gives CUDA the image's two planes.
    fn share_planes(&self, image: &mut Image<'_>) -> Result<()> {
        if self.egl_interop {
            match self.share_through_egl(image) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    log::warn!("CUDA takes no EGL image ({e:#}): recording through its GL interop");
                    image.unshare();
                }
            }
        }
        self.with_cuda(|| {
            for (resource, &plane) in image.resources.iter_mut().zip(&image.planes) {
                // SAFETY: a plain 2D texture of this context
                let r = unsafe {
                    (self.cuda.register_texture)(resource, plane, GL_TEXTURE_2D, CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY)
                };
                cu(r, "registering a texture")?;
            }
            Ok(())
        })
    }

    fn share_through_egl(&self, image: &mut Image<'_>) -> Result<()> {
        // SAFETY: the GL context is current on this thread; its textures are complete
        unsafe {
            let context = (self.egl.current_context)();
            for (egl_plane, &plane) in image.egl_planes.iter_mut().zip(&image.planes) {
                let name = plane as usize as *const c_void;
                *egl_plane = (self.egl.create_image)(self.display, context, EGL_GL_TEXTURE_2D, name, null());
                if egl_plane.is_null() {
                    bail!("EGL can't share a plane");
                }
            }
        }
        let mut arrays = [null_mut(); 2];
        self.with_cuda(|| {
            for ((resource, array), plane) in image.resources.iter_mut().zip(&mut arrays).zip(image.egl_planes) {
                // SAFETY: an EGL image of this display; `frame` has room for CUDA's
                unsafe {
                    let r = (self.cuda.register_image)(resource, plane, CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY);
                    cu(r, "registering a plane")?;
                    let mut frame = CuEglFrame { arrays: [null_mut(); 3], rest: [0; 61] };
                    cu((self.cuda.egl_frame)(&mut frame, *resource, 0, 0), "looking into a plane")?;
                    *array = frame.arrays[0];
                }
            }
            Ok(())
        })?;
        image.arrays = Some(arrays);
        Ok(())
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

/// One shared image of the ring, imported.
#[derive(Clone, Copy)]
struct Shared {
    egl_image: EglImage,
    texture: u32,
    /// How the game's values are to be read.
    source: Source,
}

/// The game's shared images on the GPU, the planes the latest taken one is drawn into, and the encoder frames
/// of their size.
pub struct Image<'a> {
    gpu: &'a Gpu,
    pub width: u32,
    pub height: u32,
    sources: [Option<Shared>; SLOTS],
    /// The luma and chroma planes the frames are copied from.
    planes: [u32; 2],
    framebuffers: [u32; 2],
    /// The planes as EGL images, and CUDA's registrations of the planes.
    egl_planes: [EglImage; 2],
    resources: [*mut c_void; 2],
    /// The arrays behind the EGL images; None with the GL interop, which maps them for each copy.
    arrays: Option<[*mut c_void; 2]>,
    frames: *mut ffi::AVBufferRef,
}

impl Image<'_> {
    /// The `AVHWFramesContext` the encoder takes frames from.
    pub fn frames_context(&self) -> *mut ffi::AVBufferRef {
        self.frames
    }

    /// Imports the dmabuf `texture` describes as the image of its slot, in place of the one there. The last
    /// taken content stays.
    pub fn bind(&mut self, texture: &Msg, fd: i32) -> Result<()> {
        let gpu = self.gpu;
        let Some(slot) = self.sources.get_mut(texture.slot as usize) else {
            bail!("no slot {}", texture.slot);
        };
        if let Some(old) = slot.take() {
            release(gpu, &old);
        }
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
            let egl_image =
                (gpu.egl.create_image)(gpu.display, null(), EGL_LINUX_DMA_BUF_EXT, null(), attributes.as_ptr());
            if egl_image.is_null() {
                bail!("EGL can't import the game's image");
            }
            let shared =
                slot.insert(Shared { egl_image, texture: 0, source: Source::from_vulkan(texture.color_space) });
            (gpu.gl.gen_textures)(1, &mut shared.texture);
            (gpu.gl.bind_texture)(GL_TEXTURE_2D, shared.texture);
            (gpu.gl.image_target_texture)(GL_TEXTURE_2D, egl_image);
            // without mipmaps the default filter leaves the texture incomplete
            (gpu.gl.tex_parameter)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            (gpu.gl.tex_parameter)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
            let error = (gpu.gl.get_error)();
            if error != 0 {
                bail!("GL can't use the game's image (error {error:#x})");
            }
        }
        Ok(())
    }

    /// Takes the current content of the image in `slot`; the game may write it again afterwards.
    pub fn take(&self, slot: usize) -> Result<()> {
        let Some(shared) = self.sources.get(slot).copied().flatten() else {
            bail!("a frame before its image");
        };
        let (w, h) = (self.width as i32, self.height as i32);
        let gl = &self.gpu.gl;
        // SAFETY: the programs are linked, the framebuffers bound here are complete
        unsafe {
            (gl.bind_texture)(GL_TEXTURE_2D, shared.texture);
            for (plane, h) in [h, h / 2].into_iter().enumerate() {
                let program = self.gpu.programs[plane];
                (gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, self.framebuffers[plane]);
                (gl.viewport)(0, 0, w, h);
                (gl.use_program)(program.name);
                (gl.uniform_int)(program.mode, shared.source.mode());
                (gl.draw_arrays)(GL_TRIANGLES, 0, 3);
            }
            (gl.finish)();
        }
        Ok(())
    }

    /// The last taken content as an encoder frame.
    pub fn frame(&self) -> Result<ffmpeg::frame::Video> {
        let mut frame = ffmpeg::frame::Video::empty();
        // SAFETY: an initialised frames context and an empty frame; its two planes are then CUDA pointers
        // with `linesize` pitches
        let planes = unsafe {
            if ffi::av_hwframe_get_buffer(self.frames, frame.as_mut_ptr(), 0) < 0 {
                bail!("out of CUDA frames");
            }
            let raw = &*frame.as_ptr();
            [0, 1].map(|p| (raw.data[p] as u64, raw.linesize[p] as usize))
        };
        let (gpu, shared, mut resources) = (self.gpu, self.arrays, self.resources);
        let (width, height) = (self.width as usize, self.height as usize);
        gpu.with_cuda(|| {
            // SAFETY: registered planes, which GL has finished drawing (`take`), mapped for the copy where they
            // have to be, into a frame of their size
            unsafe {
                let mut arrays = shared.unwrap_or([null_mut(); 2]);
                let mut r = 0;
                if shared.is_none() {
                    cu((gpu.cuda.map)(2, resources.as_mut_ptr(), null_mut()), "mapping the textures")?;
                    for (array, &resource) in arrays.iter_mut().zip(&resources) {
                        if r == 0 {
                            r = (gpu.cuda.mapped_array)(array, resource, 0, 0);
                        }
                    }
                }
                // the chroma plane is half as high
                for ((array, (destination, pitch)), rows) in arrays.into_iter().zip(planes).zip([height, height / 2]) {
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
                            width_bytes: width,
                            height: rows,
                        });
                    }
                }
                // a copy within the GPU may still be under way, and GL draws the planes again next
                if r == 0 {
                    r = (gpu.cuda.synchronize)();
                }
                if shared.is_none() {
                    (gpu.cuda.unmap)(2, resources.as_mut_ptr(), null_mut());
                }
                cu(r, "copying the frame")
            }
        })
        .context("copying the frame")?;
        Ok(frame)
    }
}

impl Image<'_> {
    /// Takes the planes back from CUDA.
    fn unshare(&mut self) {
        let gpu = self.gpu;
        for resource in self.resources.iter_mut().filter(|r| !r.is_null()) {
            let _ = gpu.with_cuda(|| {
                // SAFETY: registered when the image was made
                cu(unsafe { (gpu.cuda.unregister)(*resource) }, "unregistering a plane")
            });
            *resource = null_mut();
        }
        for plane in self.egl_planes.iter_mut().filter(|p| !p.is_null()) {
            // SAFETY: our image of this display
            unsafe { (gpu.egl.destroy_image)(gpu.display, *plane) };
            *plane = null_mut();
        }
        self.arrays = None;
    }
}

impl Drop for Image<'_> {
    fn drop(&mut self) {
        self.unshare();
        let gpu = self.gpu;
        for shared in self.sources.iter().flatten() {
            release(gpu, shared);
        }
        // SAFETY: our objects; zero names and null handles are ignored
        unsafe {
            ffi::av_buffer_unref(&mut self.frames);
            (gpu.gl.delete_framebuffers)(2, self.framebuffers.as_ptr());
            (gpu.gl.delete_textures)(2, self.planes.as_ptr());
        }
    }
}

fn release(gpu: &Gpu, shared: &Shared) {
    // SAFETY: our objects; a zero name is ignored
    unsafe {
        (gpu.gl.delete_textures)(1, &shared.texture);
        (gpu.egl.destroy_image)(gpu.display, shared.egl_image);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GL_COLOR_BUFFER_BIT: u32 = 0x4000;

    /// The GPU CUDA lists first, which is FFmpeg's.
    fn first_gpu() -> [u8; 16] {
        let cuda = library(c"libcuda.so.1").unwrap();
        // SAFETY: the types of cuInit and cuDeviceGetUuid; out parameters of their sizes
        unsafe {
            let init: unsafe extern "C" fn(u32) -> i32 = function(cuda(c"cuInit"), c"cuInit").unwrap();
            let uuid_of: unsafe extern "C" fn(*mut u8, i32) -> i32 =
                function(cuda(c"cuDeviceGetUuid"), c"cuDeviceGetUuid").unwrap();
            let mut uuid = [0; 16];
            assert_eq!((init(0), uuid_of(uuid.as_mut_ptr(), 0)), (0, 0));
            uuid
        }
    }

    /// What a frame's two planes start with.
    fn first_bytes(frame: &ffmpeg::frame::Video) -> [u8; 2] {
        let mut host = ffmpeg::frame::Video::empty();
        // SAFETY: a CUDA frame into an empty one, which FFmpeg allocates
        assert_eq!(unsafe { ffi::av_hwframe_transfer_data(host.as_mut_ptr(), frame.as_ptr(), 0) }, 0);
        [host.data(0)[0], host.data(1)[0]]
    }

    /// Needs an NVIDIA GPU: `cargo test -p nightcap --lib linux::gpu -- --ignored`, with FFmpeg's libraries in
    /// `LD_LIBRARY_PATH`.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn frames_show_the_planes_and_keep_no_memory() {
        ffmpeg::init().unwrap();
        let mut gpu = Gpu::new(&first_gpu()).unwrap();
        // the GL interop keeps memory, the driver's doing; its frames are as good
        gpu.egl_interop = false;
        drawn_planes_show_in_frames(&gpu, &gpu.image(640, 360).unwrap());
        gpu.egl_interop = true;
        let image = gpu.image(640, 360).unwrap();
        assert!(image.arrays.is_some(), "CUDA refused the EGL images");
        drawn_planes_show_in_frames(&gpu, &image);
        let live = || {
            // SAFETY: only reads the allocator's counters
            let info = unsafe { libc::mallinfo2() };
            (info.uordblks + info.hblkhd) as i64
        };
        let frames = |n| (0..n).for_each(|_| drop(image.frame().unwrap()));
        frames(1_000);
        let warm = live();
        frames(30_000);
        let grown = live() - warm;
        assert!(grown < 256 * 1024, "30000 frames keep {} kB more", grown / 1024);
    }

    fn drawn_planes_show_in_frames(gpu: &Gpu, image: &Image<'_>) {
        let gl = library(c"libGL.so.1").unwrap();
        // SAFETY: the types of glClearColor and glClear
        let (colour, clear): (unsafe extern "C" fn(f32, f32, f32, f32), unsafe extern "C" fn(u32)) = unsafe {
            (function(gl(c"glClearColor"), c"glClearColor").unwrap(), function(gl(c"glClear"), c"glClear").unwrap())
        };
        // a plane drawn again shows in the next frame
        for bytes in [[10, 20], [200, 100]] {
            for (plane, byte) in bytes.into_iter().enumerate() {
                // SAFETY: the context is current on this thread
                unsafe {
                    (gpu.gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, image.framebuffers[plane]);
                    colour(f32::from(byte) / 255.0, 0.0, 0.0, 1.0);
                    clear(GL_COLOR_BUFFER_BIT);
                    (gpu.gl.finish)();
                }
            }
            assert_eq!(first_bytes(&image.frame().unwrap()), bytes);
        }
    }
}
