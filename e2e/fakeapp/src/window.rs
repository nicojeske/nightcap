//! The game role's window: draws `frame::layout` with wgpu (Vulkan on Linux, so Nightcap's
//! layer sees it; DX12 on Windows, WARP in the VM) at a fixed frame rate, and logs frame times.
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

use crate::colour;
use crate::contract::CONTRACT;
use crate::frame::{self, Rect};

pub struct Config {
    pub title: String,
    pub size: (u32, u32),
    /// 0: as fast as it goes.
    pub fps: f64,
    pub frame_log: Option<PathBuf>,
    pub t0: Instant,
    pub until: Option<Instant>,
    pub stop: Arc<AtomicBool>,
    pub backend: Option<wgpu::Backends>,
    pub script: Script,
    pub hdr: bool,
    pub patches: bool,
    pub noise: bool,
}

/// What the window does besides showing the game, for the checks of which window is recorded.
#[derive(Default, Clone)]
pub struct Script {
    /// A title bar and borders, as a windowed game has.
    pub windowed: bool,
    /// A small helper window first, which stays; the game window opens this long after.
    pub helper_s: Option<f64>,
    /// No picture to record for this long: on Linux a window nothing is presented to with Vulkan (as a game
    /// that renders otherwise has; on X11, because a Wayland window with nothing drawn isn't shown), on Windows
    /// black frames.
    pub no_picture_s: Option<f64>,
    /// Minimized, with nothing drawn, from here for this long.
    pub minimize_at_s: Option<f64>,
    pub minimize_for_s: f64,
    /// The window takes another size here, as a game whose resolution is changed does.
    pub resize_at_s: Option<f64>,
    pub resize_to: (u32, u32),
    /// The window closes here; the process goes on.
    pub drop_window_at_s: Option<f64>,
    /// A launcher: at this time it starts the game (`then`) and stays until that ends.
    pub launch_at_s: Option<f64>,
    pub then: Vec<std::ffi::OsString>,
}

/// A rectangle as the GPU draws it: in frame-relative units, the surface values of its colour, and for noise
/// the frame's seed (else 0).
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct Quad {
    area: [f32; 4],
    color: [f32; 3],
    noise: f32,
}

fn quads(cfg: &Config, frame: u32, rects: &[Rect]) -> Vec<Quad> {
    let cell = |[c0, r0, c1, r1]: [u32; 4]| {
        let [cols, rows] = CONTRACT.video.grid.map(|v| v as f32);
        [c0 as f32 / cols, r0 as f32 / rows, c1 as f32 / cols, r1 as f32 / rows]
    };
    let mut out: Vec<Quad> = rects
        .iter()
        .map(|r| Quad { area: [r.x0, r.y0, r.x1, r.y1], color: colour::grey(r.luma, cfg.hdr), noise: 0.0 })
        .collect();
    let v = &CONTRACT.video;
    if cfg.patches {
        let [top, bottom] = v.patches.rows;
        out.extend(v.patches.items.iter().map(|p| Quad {
            area: cell([p.col, top, p.col + v.patches.width, bottom]),
            color: colour::patch(p.linear, cfg.hdr),
            noise: 0.0,
        }));
    }
    if cfg.noise {
        out.push(Quad { area: cell(v.noise.cells), color: [0.0; 3], noise: (frame % 1000 + 1) as f32 });
    }
    out
}

const SHADER: &str = r#"
struct Quad { @location(0) area: vec4<f32>, @location(1) color: vec3<f32>, @location(2) noise: f32 };
struct Out { @builtin(position) pos: vec4<f32>, @location(0) color: vec3<f32>, @location(1) noise: f32 };
@vertex fn vs(@builtin(vertex_index) i: u32, quad: Quad) -> Out {
    let corner = array<vec2<f32>, 6>(vec2(0., 0.), vec2(1., 0.), vec2(0., 1.), vec2(0., 1.), vec2(1., 0.), vec2(1., 1.))[i];
    let p = mix(quad.area.xy, quad.area.zw, corner);
    return Out(vec4(p.x * 2. - 1., 1. - p.y * 2., 0., 1.), quad.color, quad.noise);
}
@fragment fn fs(o: Out) -> @location(0) vec4<f32> {
    if o.noise == 0. { return vec4(o.color, 1.); }
    var h = u32(o.pos.x) * 374761393u + u32(o.pos.y) * 668265263u + u32(o.noise) * 2246822519u;
    h = (h ^ (h >> 13u)) * 1274126177u;
    let v = f32((h ^ (h >> 16u)) & 255u) / 255.;
    return vec4(v, v, v, 1.);
}
"#;

const MAX_RECTS: u64 = 1024;

struct Gpu {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    rects: wgpu::Buffer,
}

impl Gpu {
    fn new(window: Arc<Window>, backends: wgpu::Backends, hdr: bool) -> Result<Self> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        desc.backends = backends;
        let instance = wgpu::Instance::new(desc);
        let surface = instance.create_surface(window.clone())?;
        let adapter = [false, true]
            .into_iter()
            .find_map(|fallback| {
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    force_fallback_adapter: fallback,
                    compatible_surface: Some(&surface),
                    ..Default::default()
                }))
                .ok()
            })
            .ok_or_else(|| anyhow!("no GPU adapter for {backends:?}"))?;
        let info = adapter.get_info();
        eprintln!("fakeapp: adapter {} ({:?}, {:?})", info.name, info.backend, info.device_type);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;

        let caps = surface.get_capabilities(&adapter);
        let format = if hdr {
            let format = wgpu::TextureFormat::Rgb10a2Unorm;
            if !caps.color_spaces(format).contains(wgpu::SurfaceColorSpaces::BT2100_PQ) {
                return Err(anyhow!("the surface can't present HDR10 (PQ)"));
            }
            format
        } else {
            caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0])
        };
        let present_mode = [wgpu::PresentMode::Immediate, wgpu::PresentMode::Mailbox]
            .into_iter()
            .find(|m| caps.present_modes.contains(m))
            .unwrap_or(wgpu::PresentMode::Fifo);
        eprintln!("fakeapp: surface {format:?}, {present_mode:?}");
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            color_space: if hdr { wgpu::SurfaceColorSpace::Bt2100Pq } else { Default::default() },
        };
        surface.configure(&device, &config);

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Quad>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x3, 2 => Float32],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let rects = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: MAX_RECTS * size_of::<Quad>() as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Ok(Self { window, surface, config, device, queue, pipeline, rects })
    }

    fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width > 0 && size.height > 0 {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(&self.device, &self.config);
        }
    }

    /// Draws and presents one frame. False when the surface had no texture to give.
    fn draw(&mut self, rects: &[Quad]) -> bool {
        let tex = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return false;
            }
            _ => return false,
        };
        let n = rects.len().min(MAX_RECTS as usize);
        self.queue.write_buffer(&self.rects, 0, bytemuck::cast_slice(&rects[..n]));
        let view = tex.texture.create_view(&Default::default());
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, self.rects.slice(..));
            pass.draw(0..6, 0..n as u32);
        }
        self.queue.submit([enc.finish()]);
        self.window.pre_present_notify();
        self.queue.present(tex);
        true
    }
}

/// The size of the helper window: too small to be a Game window.
const HELPER: (u32, u32) = (200, 150);

struct App {
    cfg: Config,
    gpu: Option<Gpu>,
    helper: Option<Gpu>,
    /// The game window has been opened (and may be closed again).
    opened: bool,
    /// The window nothing is drawn to yet, where no Vulkan layer sees one.
    bare: Option<Arc<Window>>,
    minimized: bool,
    launched: Option<std::process::Child>,
    resized: bool,
    error: Option<anyhow::Error>,
    frame: u32,
    next: Instant,
    log: Option<BufWriter<File>>,
    last_flush: Instant,
}

impl App {
    fn fail(&mut self, el: &ActiveEventLoop, e: anyhow::Error) {
        self.error = Some(e);
        el.exit();
    }

    fn window(&self, el: &ActiveEventLoop, size: (u32, u32), decorated: bool) -> Result<Arc<Window>> {
        let attrs = Window::default_attributes()
            .with_title(&self.cfg.title)
            .with_inner_size(PhysicalSize::new(size.0, size.1))
            .with_resizable(false)
            // borderless, like most games: the window is exactly `size`
            .with_decorations(decorated);
        Ok(Arc::new(el.create_window(attrs).context("create window")?))
    }

    fn open(&self, el: &ActiveEventLoop, size: (u32, u32), decorated: bool) -> Result<Gpu> {
        let window = self.window(el, size, decorated)?;
        let gpu = Gpu::new(window, self.cfg.backend.unwrap_or(default_backends()), self.cfg.hdr)?;
        let s = gpu.window.inner_size();
        eprintln!("fakeapp: window {}x{}", s.width, s.height);
        Ok(gpu)
    }

    fn open_game(&mut self, el: &ActiveEventLoop) -> Result<()> {
        let gpu = self.open(el, self.cfg.size, self.cfg.script.windowed)?;
        // a game comes to the front
        gpu.window.focus_window();
        self.gpu = Some(gpu);
        self.opened = true;
        self.next = Instant::now();
        Ok(())
    }

    /// Does what the script says at this time. True while the game window draws nothing.
    fn play_script(&mut self, el: &ActiveEventLoop, elapsed: f64) -> Result<bool> {
        let script = self.cfg.script.clone();
        let waiting = cfg!(target_os = "linux") && script.no_picture_s.is_some_and(|s| elapsed < s);
        if !self.opened && !waiting && script.helper_s.is_none_or(|s| elapsed >= s) {
            self.bare = None;
            self.open_game(el)?;
        }
        if let (Some(at), Some(gpu)) = (script.resize_at_s, self.gpu.as_mut())
            && elapsed >= at
            && !std::mem::replace(&mut self.resized, true)
        {
            let (width, height) = script.resize_to;
            eprintln!("fakeapp: the window is {width}x{height} now");
            // where the size applies at once, no Resized event comes for it
            if let Some(size) = gpu.window.request_inner_size(PhysicalSize::new(width, height)) {
                gpu.resize(size);
            }
        }
        if script.drop_window_at_s.is_some_and(|at| elapsed >= at) && self.gpu.take().is_some() {
            eprintln!("fakeapp: closed the game window");
        }
        if let (Some(at), Some(gpu)) = (script.minimize_at_s, self.gpu.as_ref()) {
            let minimized = elapsed >= at && elapsed < at + script.minimize_for_s;
            if minimized != self.minimized {
                eprintln!("fakeapp: {}", if minimized { "minimized" } else { "restored" });
                gpu.window.set_minimized(minimized);
                self.minimized = minimized;
                self.next = Instant::now();
            }
        }
        if script.launch_at_s.is_some_and(|at| elapsed >= at) && self.launched.is_none() {
            eprintln!("fakeapp: the launcher starts the game");
            let exe = std::env::current_exe()?;
            let child = std::process::Command::new(exe).args(&script.then).spawn().context("start the game")?;
            self.launched = Some(child);
        }
        Ok(self.minimized || self.gpu.is_none())
    }

    fn tick(&mut self, el: &ActiveEventLoop) -> Result<()> {
        let now = Instant::now();
        let game_over = match self.launched.as_mut() {
            Some(child) => child.try_wait()?.is_some(),
            None => false,
        };
        // a launcher stays as long as its game runs
        let time_up = self.launched.is_none() && self.cfg.until.is_some_and(|u| now >= u);
        if self.cfg.stop.load(Ordering::Relaxed) || time_up || game_over {
            el.exit();
            return Ok(());
        }
        let elapsed = now.duration_since(self.cfg.t0).as_secs_f64();
        let still = self.play_script(el, elapsed)?;
        if let Some(helper) = self.helper.as_mut() {
            helper.draw(&quads(&self.cfg, 0, &frame::layout(0, 0)));
        }
        let Some(gpu) = self.gpu.as_mut().filter(|_| !still) else {
            std::thread::sleep(Duration::from_millis(20));
            return Ok(());
        };
        if self.cfg.fps > 0.0 {
            if now < self.next {
                std::thread::sleep(self.next - now);
            }
            let period = Duration::from_secs_f64(1.0 / self.cfg.fps);
            self.next += period;
            // Fell behind by more than a frame: don't burst to catch up.
            if Instant::now() > self.next + period {
                self.next = Instant::now() + period;
            }
        }
        let start = Instant::now();
        let t = start.duration_since(self.cfg.t0);
        let time_ms = t.as_millis() as u64;
        // on Windows, "no picture" is a black one
        let black = cfg!(windows) && self.cfg.script.no_picture_s.is_some_and(|s| t.as_secs_f64() < s);
        let rects = if black { vec![] } else { frame::layout(self.frame, time_ms) };
        if gpu.draw(&quads(&self.cfg, self.frame, &rects)) {
            let work = start.elapsed();
            if let Some(log) = self.log.as_mut() {
                writeln!(log, "{},{},{}", self.frame, t.as_micros(), work.as_micros())?;
                if self.last_flush.elapsed() > Duration::from_secs(1) {
                    log.flush()?;
                    self.last_flush = Instant::now();
                }
            }
            self.frame += 1;
        }
        Ok(())
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.opened || self.helper.is_some() || self.bare.is_some() {
            return;
        }
        let made = if self.cfg.script.helper_s.is_some() {
            self.open(el, HELPER, false).map(|helper| self.helper = Some(helper))
        } else if cfg!(target_os = "linux") && self.cfg.script.no_picture_s.is_some() {
            self.window(el, self.cfg.size, false).map(|window| self.bare = Some(window))
        } else {
            self.open_game(el)
        };
        if let Err(e) = made {
            self.fail(el, e);
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(size) => {
                if let Some(gpu) = self.gpu.as_mut().filter(|gpu| gpu.window.id() == id) {
                    gpu.resize(size);
                }
            }
            _ => {}
        }
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        // With two windows, NVIDIA's driver crashes while tearing the surfaces down: the process ends anyway
        if self.helper.is_some() {
            std::mem::forget(self.helper.take());
            std::mem::forget(self.gpu.take());
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if let Err(e) = self.tick(el) {
            self.fail(el, e);
        }
    }
}

fn default_backends() -> wgpu::Backends {
    if cfg!(windows) { wgpu::Backends::DX12 } else { wgpu::Backends::VULKAN }
}

/// Runs the window until `until`, a stop request or the window closing. Returns frames shown.
pub fn run(cfg: Config) -> Result<u32> {
    let log = match &cfg.frame_log {
        Some(p) => {
            let mut w = BufWriter::new(File::create(p).with_context(|| format!("create {}", p.display()))?);
            writeln!(w, "frame,t_us,work_us")?;
            Some(w)
        }
        None => None,
    };
    let mut builder = EventLoop::builder();
    // A window nothing is drawn to is only there on X11, where its process shows too. Asked of winit, because
    // Steam's runtime container names a Wayland display whatever the environment said
    #[cfg(target_os = "linux")]
    if cfg.script.no_picture_s.is_some() {
        winit::platform::x11::EventLoopBuilderExtX11::with_x11(&mut builder);
    }
    let event_loop = builder.build()?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut app = App {
        cfg,
        gpu: None,
        helper: None,
        opened: false,
        bare: None,
        minimized: false,
        launched: None,
        resized: false,
        error: None,
        frame: 0,
        next: Instant::now(),
        log,
        last_flush: Instant::now(),
    };
    event_loop.run_app(&mut app)?;
    if let Some(log) = app.log.as_mut() {
        log.flush()?;
    }
    match app.error {
        Some(e) => Err(e),
        None => Ok(app.frame),
    }
}
