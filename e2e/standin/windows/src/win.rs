//! The Windows stand-in itself (see main.rs).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{CloseHandle, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetClientRect, GetWindowThreadProcessId, IsWindow, IsWindowVisible,
};
use windows::core::{HSTRING, Interface, PCWSTR, Ref};

const RATE: u64 = 48000;
const TRACKS: [&str; 4] = ["game", "mic", "voice", "other"]; // streams 2..5
const STEAM_KEY: &str = r"Software\Valve\Steam";

static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);

fn log(msg: &str) {
    let t = T0.get_or_init(Instant::now).elapsed().as_secs_f64();
    let line = format!("[standin {t:8.3}] {msg}\n");
    eprint!("{line}");
    if let Some(f) = LOG.lock().unwrap().as_mut() {
        let _ = f.write_all(line.as_bytes());
        let _ = f.flush();
    }
}

struct Args {
    fps: u32,
    encoder: String,
    game_exe: String,
    voice: Vec<String>,
    other: Vec<String>,
    root: PathBuf,
}

fn parse_args() -> Args {
    let a: Vec<String> = std::env::args().collect();
    let get = |n: &str| a.iter().position(|x| x == n).and_then(|i| a.get(i + 1).cloned());
    let list = |s: String| s.split(',').filter(|x| !x.is_empty()).map(|x| x.to_lowercase()).collect();
    Args {
        fps: get("--fps").map_or(30, |s| s.parse().expect("--fps")),
        encoder: get("--encoder").unwrap_or_else(|| "libx264".into()),
        game_exe: get("--game-exe").unwrap_or_else(|| "fakegame.exe".into()).to_lowercase(),
        voice: list(get("--voice").unwrap_or_else(|| "Discord.exe,Vesktop.exe".into())),
        other: list(get("--other").unwrap_or_else(|| "fakemusic.exe".into())),
        root: get("--root").map(PathBuf::from).unwrap_or_else(|| local_appdata().join("Nightcap")),
    }
}

fn env_dir(var: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(var).unwrap_or_else(|| panic!("{var} isn't set")))
}
fn local_appdata() -> PathBuf {
    env_dir("LOCALAPPDATA")
}

// --- clocks -----------------------------------------------------------------------------------

/// QPC now, in 100 ns units: the clock WGC frames and WASAPI packets are stamped with.
fn qpc_100ns() -> u64 {
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        QueryPerformanceCounter(&mut c).unwrap();
        QueryPerformanceFrequency(&mut f).unwrap();
    }
    (c as i128 * 10_000_000 / f as i128) as u64
}

fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64()
}

/// (YYYYMMDD_HHMMSS, ISO 8601 with ms) of a Unix time, in UTC.
fn utc_names(t: f64) -> (String, String) {
    let secs = t.floor() as i64;
    let ms = ((t - t.floor()) * 1000.0) as i64;
    let (days, sod) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Howard Hinnant's civil_from_days
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    let (hh, mm, ss) = (sod / 3600, sod % 3600 / 60, sod % 60);
    (
        format!("{y:04}{m:02}{d:02}_{hh:02}{mm:02}{ss:02}"),
        format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{ms:03}Z"),
    )
}

// --- Steam, processes, windows ----------------------------------------------------------------

fn reg_dword(sub: &str, name: &str) -> Option<u32> {
    let (mut v, mut n) = (0u32, 4u32);
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(sub),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as _),
            Some(&mut n),
        )
    };
    r.is_ok().then_some(v)
}

fn reg_string(sub: &str, name: &str) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut n = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(sub),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as _),
            Some(&mut n),
        )
    };
    r.is_ok().then(|| String::from_utf16_lossy(&buf[..(n as usize / 2).saturating_sub(1)]))
}

/// Every process: pid -> (lowercase exe name, parent pid).
fn processes() -> HashMap<u32, (String, u32)> {
    let mut out = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            out.insert(
                e.th32ProcessID,
                (String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase(), e.th32ParentProcessID),
            );
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

fn pids_named(procs: &HashMap<u32, (String, u32)>, names: &[String]) -> Vec<u32> {
    let mut v: Vec<u32> = procs.iter().filter(|(_, (n, _))| names.contains(n)).map(|(p, _)| *p).collect();
    v.sort();
    v
}

/// A visible top-level window of a process named `exe`.
/// The game's window: visible, of the game's process, and at least 64×64 (a game makes small helper
/// windows too, sometimes before its real one; one run captured a 6×6 one).
fn find_window(exe: &str) -> Option<(HWND, u32)> {
    let procs = processes();
    let mut prev: Option<HWND> = None;
    loop {
        let h = unsafe { FindWindowExW(None, prev, PCWSTR::null(), PCWSTR::null()) }.ok()?;
        if h.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        let mut rc = RECT::default();
        let big = unsafe { GetClientRect(h, &mut rc) }.is_ok() && rc.right - rc.left >= 64 && rc.bottom - rc.top >= 64;
        if big && unsafe { IsWindowVisible(h) }.as_bool() && procs.get(&pid).is_some_and(|(n, _)| n == exe) {
            return Some((h, pid));
        }
        prev = Some(h);
    }
}

// --- video: WGC -> raw frames -> ffmpeg -------------------------------------------------------

struct Latest {
    data: Vec<u8>,
    width: u32,
    height: u32,
    seq: u64,
}

fn d3d_device() -> windows::core::Result<ID3D11Device> {
    let mut last = None;
    for ty in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut dev = None;
        // No VIDEO_SUPPORT flag: the VM's basic display adapter has none, and WGC doesn't need it
        let r = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE(ty.0),
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                None,
            )
        };
        match r {
            Ok(()) => return Ok(dev.unwrap()),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap())
}

struct Video {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    stop: Arc<AtomicBool>,
    writer: Option<std::thread::JoinHandle<(u64, u64, u64)>>, // (start qpc, frames written, dropped)
    ffmpeg: Child,
    meta: (u32, u32),
}

impl Video {
    fn start(
        hwnd: HWND,
        args: &Args,
        out: &Path,
        drop: Option<(f64, f64)>,
        ffmpeg: &Path,
        logs: &Path,
    ) -> windows::core::Result<Video> {
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd)? };
        let size = item.Size()?;
        let (w, h) = ((size.Width as u32) & !1, (size.Height as u32) & !1); // yuv420p wants even sizes
        log(&format!("capturing window '{}' {}x{}", item.DisplayName()?, size.Width, size.Height));
        let dev = d3d_device()?;
        let ctx = unsafe { dev.GetImmediateContext()? };
        let d3d: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dev.cast::<IDXGIDevice>()?)? }.cast()?;
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
        let latest = Arc::new(Mutex::new(Latest { data: vec![0; (w * h * 4) as usize], width: w, height: h, seq: 0 }));
        let staging: Mutex<Option<(ID3D11Texture2D, u32, u32)>> = Mutex::new(None);
        let l2 = latest.clone();
        pool.FrameArrived(&TypedEventHandler::new(move |p: Ref<Direct3D11CaptureFramePool>, _| {
            let frame = p.ok()?.TryGetNextFrame()?;
            let tex: ID3D11Texture2D =
                unsafe { frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()? };
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { tex.GetDesc(&mut desc) };
            let mut st = staging.lock().unwrap();
            if st.as_ref().is_none_or(|s| (s.1, s.2) != (desc.Width, desc.Height)) {
                let sd = D3D11_TEXTURE2D_DESC {
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                    ..desc
                };
                let mut s = None;
                unsafe { dev.CreateTexture2D(&sd, None, Some(&mut s))? };
                *st = Some((s.unwrap(), desc.Width, desc.Height));
            }
            let (stex, sw, sh) = st.as_ref().unwrap().clone();
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                ctx.CopyResource(&stex, &tex);
                ctx.Map(&stex, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            }
            let pitch = map.RowPitch as usize;
            let src = unsafe { std::slice::from_raw_parts(map.pData as *const u8, pitch * sh as usize) };
            let mut l = l2.lock().unwrap();
            let (lw, lh) = (l.width as usize, l.height as usize);
            // Copy what fits of this frame into the fixed output size (a resize would restart Nightcap's Recording)
            let (cw, ch) = ((sw as usize).min(lw), (sh as usize).min(lh));
            for y in 0..ch {
                l.data[y * lw * 4..y * lw * 4 + cw * 4].copy_from_slice(&src[y * pitch..y * pitch + cw * 4]);
            }
            l.seq += 1;
            unsafe { ctx.Unmap(&stex, 0) };
            Ok(())
        }))?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(false);

        session.StartCapture()?;
        let fps = args.fps;
        let mut ff = Command::new(ffmpeg)
            .args([
                "-nostdin",
                "-hide_banner",
                "-v",
                "warning",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "bgra",
                "-s",
                &format!("{w}x{h}"),
                "-r",
                &fps.to_string(),
                "-i",
                "-",
                "-c:v",
                &args.encoder,
            ])
            .args(if args.encoder == "libx264" { vec!["-preset", "veryfast"] } else { vec![] })
            .args(["-bf", "0", "-g", &(fps * 3).to_string(), "-pix_fmt", "yuv420p", "-y"])
            .arg(out)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(logs.join("ffmpeg-video.log")).unwrap())
            .spawn()
            .expect("ffmpeg.exe");
        let mut stdin = ff.stdin.take().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        // A constant frame rate: every 1/fps write whatever the window last showed
        let writer = std::thread::spawn(move || {
            let period = 10_000_000 / fps as u64;
            let (mut start, mut written, mut dropped, mut slot) = (0u64, 0u64, 0u64, 0u64);
            let mut buf = Vec::new();
            while !stop2.load(Ordering::Relaxed) {
                if start == 0 {
                    if latest.lock().unwrap().seq == 0 {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    start = qpc_100ns();
                }
                let due = start + slot * period;
                let now = qpc_100ns();
                if now < due {
                    std::thread::sleep(Duration::from_micros((due - now) / 10));
                    continue;
                }
                if now > due + 2 * period {
                    // fell behind (the encoder or the host): skip slots rather than burst
                    let behind = (now - due) / period;
                    slot += behind;
                    dropped += behind;
                    continue;
                }
                let at = (slot * period) as f64 / 1e7;
                slot += 1;
                if drop.is_some_and(|(a, l)| at >= a && at < a + l) {
                    continue;
                }
                buf.clear();
                buf.extend_from_slice(&latest.lock().unwrap().data);
                if stdin.write_all(&buf).is_err() {
                    break;
                }
                written += 1;
            }
            drop_stdin(stdin);
            (start, written, dropped)
        });
        Ok(Video { session, pool, stop, writer: Some(writer), ffmpeg: ff, meta: (w, h) })
    }

    /// Stop; returns (QPC of the first frame, frames written, slots skipped).
    fn stop(mut self) -> (u64, u64, u64) {
        self.stop.store(true, Ordering::Relaxed);
        let writer = self.writer.take().unwrap();
        // The writer blocks while ffmpeg doesn't read; killing ffmpeg unblocks it
        let t = Instant::now();
        while !writer.is_finished() && t.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(50));
        }
        if !writer.is_finished() {
            log("video: ffmpeg stopped reading frames for 30 s: killed");
            let _ = self.ffmpeg.kill();
        }
        let r = writer.join().unwrap();
        let _ = self.session.Close();
        let _ = self.pool.Close();
        wait_or_kill(&mut self.ffmpeg, "video ffmpeg", Duration::from_secs(60));
        r
    }
}

fn drop_stdin(s: ChildStdin) {
    drop(s)
}

/// Waits for a helper to exit; past `limit` it is killed, logged, and reported as failed, so a stuck
/// helper fails the Recording instead of leaving the stand-in finishing forever.
fn wait_or_kill(child: &mut Child, what: &str, limit: Duration) -> bool {
    let t = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if t.elapsed() < limit => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                log(&format!("{what} didn't exit within {} s: killed", limit.as_secs()));
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

// --- audio: one wasrec per Track --------------------------------------------------------------

struct Track {
    name: &'static str,
    child: Child,
    wav: PathBuf,
}

fn start_track(name: &'static str, wasrec: &Path, how: &[String], scratch: &Path) -> Option<Track> {
    let wav = scratch.join(format!("{name}.wav"));
    let child = Command::new(wasrec)
        .args(how)
        .arg(&wav)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(scratch.join(format!("wasrec-{name}.log"))).ok()?)
        .spawn()
        .ok()?;
    log(&format!("{name} track: wasrec {}", how.join(" ")));
    Some(Track { name, child, wav })
}

// --- one Recording ----------------------------------------------------------------------------

struct Recording {
    appid: u32,
    scratch: PathBuf,
    video: Video,
    tracks: Vec<Track>,
    hwnd: HWND,
}

struct Ctx {
    args: Args,
    exe_dir: PathBuf,
    breaks: HashMap<String, String>,
    expect: f64,
}

impl Recording {
    fn start(ctx: &Ctx, appid: u32) -> Option<Recording> {
        // The game's window: Nightcap will follow the launch's process tree; the stand-in goes by name
        let deadline = Instant::now() + Duration::from_secs(60);
        let (hwnd, game_pid) = loop {
            if let Some(w) = find_window(&ctx.args.game_exe) {
                break w;
            }
            if Instant::now() > deadline || reg_dword(STEAM_KEY, "RunningAppID").unwrap_or(0) == 0 {
                log(&format!("no window of {} appeared", ctx.args.game_exe));
                return None;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let (name, _) = utc_names(unix_now());
        let scratch = local_appdata().join("nightcap-standin").join(format!("{name}_{appid}"));
        std::fs::create_dir_all(&scratch).ok()?;
        let drop = ctx.breaks.contains_key("drop-frames").then_some((ctx.expect * 0.75, 1.0));
        let video = match Video::start(
            hwnd,
            &ctx.args,
            &scratch.join("video.mkv"),
            drop,
            &ctx.exe_dir.join("ffmpeg.exe"),
            &scratch,
        ) {
            Ok(v) => v,
            Err(e) => {
                log(&format!("video capture failed: {e}"));
                return None;
            }
        };
        let procs = processes();
        let wasrec = ctx.exe_dir.join("wasrec.exe");
        let mut tracks = Vec::new();
        for t in TRACKS {
            if ctx.breaks.get("drop-track").is_some_and(|d| d == t) {
                log(&format!("{t} track: not recorded (drop-track)"));
                continue;
            }
            let how: Option<Vec<String>> = match t {
                "game" => Some(vec!["loopback".into(), game_pid.to_string()]),
                "mic" => Some(vec!["rec".into(), "default".into()]),
                "voice" => pids_named(&procs, &ctx.args.voice).first().map(|p| vec!["loopback".into(), p.to_string()]),
                _ => pids_named(&procs, &ctx.args.other).first().map(|p| vec!["loopback".into(), p.to_string()]),
            };
            match how {
                Some(h) => tracks.extend(start_track(t, &wasrec, &h, &scratch)),
                None => log(&format!("{t} track: no source running, silence")),
            }
        }
        log(&format!("recording appid {appid} (game pid {game_pid}) into {}", scratch.display()));
        Some(Recording { appid, scratch, video, tracks, hwnd })
    }

    fn stop(self, ctx: &Ctx) -> Option<PathBuf> {
        let (vw, vh) = self.video.meta;
        let (v_qpc, frames, skipped) = self.video.stop();
        let mut starts: HashMap<&str, u64> = HashMap::new();
        for mut t in self.tracks {
            drop(t.child.stdin.take()); // wasrec stops when its stdin closes
            wait_or_kill(&mut t.child, &format!("{} track's wasrec", t.name), Duration::from_secs(15));
            let meta = PathBuf::from(format!("{}.json", t.wav.display()));
            match std::fs::read_to_string(&meta).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
                Some(m) if m["first_qpc_100ns"].as_u64().unwrap_or(0) > 0 => {
                    starts.insert(t.name, m["first_qpc_100ns"].as_u64().unwrap());
                }
                _ => log(&format!("{} track: nothing captured, silence", t.name)),
            }
        }
        if frames == 0 || v_qpc == 0 {
            log("no video frames: no Recording");
            return None;
        }
        let fps = ctx.args.fps as u64;
        let n = frames * RATE / fps; // audio samples to match the video
        // The folder is named by the UTC time of the first frame
        let first_unix = unix_now() - (qpc_100ns() as f64 - v_qpc as f64) / 1e7;
        let (mut stamp, mut iso) = utc_names(first_unix);
        let mut folder = ctx.args.root.join("video").join(format!("bg_{}_{stamp}", self.appid));
        while folder.exists() {
            std::thread::sleep(Duration::from_secs(1));
            (stamp, iso) = utc_names(unix_now());
            folder = ctx.args.root.join("video").join(format!("bg_{}_{stamp}", self.appid));
        }
        std::fs::create_dir_all(&folder).ok()?;
        let mut inputs: Vec<String> =
            vec!["-r".into(), fps.to_string(), "-i".into(), self.scratch.join("video.mkv").display().to_string()];
        let mut graph = Vec::new();
        let mut offsets = serde_json::Map::new();
        let mut input = 1;
        for (k, t) in TRACKS.iter().enumerate() {
            match starts.get(t) {
                Some(&q) => {
                    let d = (q as f64 - v_qpc as f64) / 1e7; // > 0: the Track starts after the first frame
                    offsets.insert(t.to_string(), json!(d));
                    let shift = if d > 0.0 {
                        format!("adelay=delays={}S:all=1", (d * RATE as f64).round() as i64)
                    } else {
                        format!("atrim=start_sample={}", (-d * RATE as f64).round() as i64)
                    };
                    inputs.extend(["-i".into(), self.scratch.join(format!("{t}.wav")).display().to_string()]);
                    graph.push(format!(
                        "[{input}:a]aformat=sample_rates={RATE}:channel_layouts=stereo,\
                                        asetpts=PTS-STARTPTS,{shift},asetpts=PTS-STARTPTS,apad=whole_len={n},\
                                        atrim=end_sample={n},asplit[t{k}][x{k}]"
                    ));
                    input += 1;
                }
                None => {
                    offsets.insert(t.to_string(), Value::Null);
                    graph.push(format!("anullsrc=r={RATE}:cl=stereo,atrim=end_sample={n},asplit[t{k}][x{k}]"));
                }
            }
        }
        graph.push("[x0][x1][x2][x3]amix=inputs=4:normalize=0[mix]".to_string());
        log(&format!("muxing {frames} frames at {fps} fps ({skipped} slots skipped); Track offsets (s): {offsets:?}"));
        let adaptation: Vec<String> =
            (0..6).map(|k| format!("id={k},streams={}", if k == 0 { "v".into() } else { k.to_string() })).collect();
        let mut mux = Command::new(ctx.exe_dir.join("ffmpeg.exe"))
            .args(["-nostdin", "-hide_banner", "-v", "warning"])
            .args(&inputs)
            .args([
                "-filter_complex",
                &graph.join(";"),
                "-map",
                "0:v",
                "-map",
                "[mix]",
                "-map",
                "[t0]",
                "-map",
                "[t1]",
                "-map",
                "[t2]",
                "-map",
                "[t3]",
                "-c:v",
                "copy",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
                "-ar",
                "48000",
                "-ac",
                "2",
                "-f",
                "dash",
                "-seg_duration",
                "3",
                "-use_template",
                "1",
                "-use_timeline",
                "0",
                "-init_seg_name",
                "init-stream$RepresentationID$.m4s",
                "-media_seg_name",
                "chunk-stream$RepresentationID$-$Number%05d$.m4s",
                "-adaptation_sets",
                &adaptation.join(" "),
            ])
            // The dash muxer finds the segments' folder by '/' only: with '\' they land in the cwd
            .arg(folder.join("session.mpd").display().to_string().replace('\\', "/"))
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(self.scratch.join("ffmpeg-mux.log")).ok()?)
            .spawn()
            .ok()?;
        // A minute of footage muxes in seconds; allow for a starved VM and long runs
        let limit = Duration::from_secs(120 + frames / fps);
        if !wait_or_kill(&mut mux, "ffmpeg mux", limit) {
            log(&format!("ffmpeg mux failed; see {}", self.scratch.join("ffmpeg-mux.log").display()));
            return None;
        }
        let name = reg_string(&format!(r"{STEAM_KEY}\Apps\{}", self.appid), "Name")
            .unwrap_or_else(|| format!("App {}", self.appid));
        let info = json!({
            "format": 1, "nightcap": "standin", "appid": self.appid, "game": name, "start": iso,
            "streams": {"0": "video", "1": "Mix", "2": "Game", "3": "Mic", "4": "Voice", "5": "Other"},
        });
        let tmp = folder.join("nightcap.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&info).unwrap() + "\n").ok()?;
        std::fs::rename(&tmp, folder.join("nightcap.json")).ok()?;
        let mux = json!({"video": {"first_qpc_100ns": v_qpc, "frames": frames, "fps": fps, "skipped": skipped,
                                   "width": vw, "height": vh}, "audio_first_qpc_100ns": starts, "offsets": offsets});
        let _ = std::fs::write(self.scratch.join("mux.json"), serde_json::to_string_pretty(&mux).unwrap());
        log(&format!("finished {}", folder.display()));
        Some(folder)
    }
}

// --- the daemon -------------------------------------------------------------------------------

struct Status {
    path: PathBuf,
    data: Value,
}

impl Status {
    fn set(&mut self, f: impl FnOnce(&mut Value)) {
        f(&mut self.data);
        let tmp = self.path.with_extension("tmp");
        // The harness reads the file while we write, and Windows refuses to replace an open file. A
        // state is only written when it changes, so a dropped one would be lost for good: try again.
        let t = Instant::now();
        loop {
            let r = std::fs::write(&tmp, serde_json::to_string_pretty(&self.data).unwrap())
                .and_then(|()| std::fs::rename(&tmp, &self.path));
            match r {
                Ok(()) => return,
                Err(_) if t.elapsed() < Duration::from_secs(30) => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => return log(&format!("can't write {}: {e}", self.path.display())),
            }
        }
    }
}

pub fn main() -> i32 {
    T0.get_or_init(Instant::now);
    let args = parse_args();
    let state = local_appdata().join("nightcap-standin");
    std::fs::create_dir_all(&state).unwrap();
    *LOG.lock().unwrap() = std::fs::File::create(state.join("standin.log")).ok();
    let stop_file = state.join("stop");
    let _ = std::fs::remove_file(&stop_file);
    let breaks: HashMap<String, String> = std::env::var("NIGHTCAP_STANDIN_BREAK")
        .unwrap_or_default()
        .split(',')
        .filter(|b| !b.is_empty())
        .map(|b| {
            let (k, v) = b.split_once(':').unwrap_or((b, ""));
            (k.to_string(), v.to_string())
        })
        .collect();
    if !breaks.is_empty() {
        log(&format!("broken on purpose: {breaks:?}"));
    }
    let expect = std::env::var("NIGHTCAP_STANDIN_EXPECT").ok().and_then(|s| s.parse().ok()).unwrap_or(60.0);
    let exe_dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    // Run the helpers once, so a virus scan of a fresh ffmpeg.exe doesn't delay the first Recording
    for (exe, arg) in [("ffmpeg.exe", "-version"), ("wasrec.exe", "")] {
        let _ = Command::new(exe_dir.join(exe))
            .arg(arg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    std::fs::create_dir_all(args.root.join("video")).unwrap();
    let pointer = env_dir("APPDATA").join("Nightcap");
    std::fs::create_dir_all(&pointer).unwrap();
    std::fs::write(pointer.join("root"), format!("{}\n", args.root.display())).unwrap();
    let mut status = Status {
        path: state.join("status.json"),
        data: json!({"pid": std::process::id(), "state": "idle", "appid": null, "finished": []}),
    };
    status.set(|_| {});
    log(&format!("root {}; waiting for a game", args.root.display()));
    let ctx = Ctx { args, exe_dir, breaks, expect };
    let mut rec: Option<Recording> = None;
    let finish = |rec: Recording, status: &mut Status| {
        status.set(|d| d["state"] = json!("finishing"));
        let folder = rec.stop(&ctx);
        status.set(|d| {
            if let Some(f) = folder {
                d["finished"].as_array_mut().unwrap().push(json!(f.display().to_string()));
            }
            d["state"] = json!("idle");
            d["appid"] = Value::Null;
        });
    };
    loop {
        if stop_file.exists() {
            if let Some(r) = rec.take() {
                log("stopping during a Recording: finishing it");
                finish(r, &mut status);
            }
            break;
        }
        let running = reg_dword(STEAM_KEY, "RunningAppID").unwrap_or(0);
        match rec.take() {
            None if running != 0 => {
                rec = Recording::start(&ctx, running);
                if rec.is_some() {
                    status.set(|d| {
                        d["state"] = json!("recording");
                        d["appid"] = json!(running);
                    });
                } else {
                    // don't retry this launch in a tight loop
                    while reg_dword(STEAM_KEY, "RunningAppID").unwrap_or(0) != 0 && !stop_file.exists() {
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
            }
            Some(r) if running == 0 || !unsafe { IsWindow(Some(r.hwnd)) }.as_bool() => {
                log(&format!("appid {} stopped", r.appid));
                finish(r, &mut status);
            }
            other => rec = other,
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    status.set(|d| d["state"] = json!("stopped"));
    log("stopped");
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    /// The harness reads status.json with `Get-Content`, which shares it for reading and writing but
    /// not for deleting, so it can't be replaced while the read lasts. The state must still arrive:
    /// nothing writes it again.
    #[test]
    fn status_survives_a_reader_holding_the_file() {
        let dir = std::env::temp_dir().join(format!("nc-standin-status-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut status = Status { path: dir.join("status.json"), data: json!({"state": "finishing"}) };
        status.set(|_| {});
        let reader = std::fs::OpenOptions::new().read(true).share_mode(3).open(&status.path).unwrap();
        let read = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            drop(reader);
        });
        status.set(|d| d["state"] = json!("idle"));
        read.join().unwrap();
        let written: Value = serde_json::from_str(&std::fs::read_to_string(&status.path).unwrap()).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(written["state"], "idle");
    }
}
