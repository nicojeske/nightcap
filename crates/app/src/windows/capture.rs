//! Windows.Graphics.Capture of the Game window: border and cursor off, into a D3D11 device without the
//! video-support flag (the VM's basic display adapter has none, and WGC doesn't need it). The newest frame
//! is kept in a texture of our own: BGRA of an SDR display, FP16 (scRGB) of an HDR one.

use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context as _, Result};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{Interface, Ref};

use super::display;
use crate::colour::{PAPER_WHITE_NITS, Source};

/// The newest frame of the window.
#[derive(Default)]
pub struct Latest {
    /// Of the window's size; None until the first frame.
    pub texture: Option<ID3D11Texture2D>,
    pub width: u32,
    pub height: u32,
}

pub struct WindowCapture {
    /// How the pictures' values are to be read, and SDR's white in them, in nits.
    pub source: Source,
    pub paper_white: f32,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    latest: Arc<Mutex<Latest>>,
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
}

impl WindowCapture {
    pub fn start(window: isize) -> Result<WindowCapture> {
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        // SAFETY: a window handle; one that is gone makes the call fail
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(HWND(window as *mut _)) }
            .context("Windows can't capture the Game window")?;
        let (device, context) = d3d_device().context("no Direct3D 11 device")?;
        // the capture's thread copies while the worker's encodes
        // SAFETY: a documented interface of the context
        let _ = unsafe { context.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true) };
        let winrt = winrt_device(&device)?;
        let first = item.Size()?;
        let (format, source, paper_white) = match display::hdr_white(window) {
            Some(white) => {
                log::info!("the window is on an HDR display (SDR white at {white:.0} nits): tone mapping");
                (DirectXPixelFormat::R16G16B16A16Float, Source::Scrgb, white)
            }
            None => (DirectXPixelFormat::B8G8R8A8UIntNormalized, Source::Sdr, PAPER_WHITE_NITS),
        };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, format, 2, first)?;
        // the size of the pool's frames
        let size = Mutex::new(first);

        let latest = Arc::new(Mutex::new(Latest::default()));
        let (shared, device2, context2) = (latest.clone(), device.clone(), context.clone());
        pool.FrameArrived(&TypedEventHandler::new(move |pool: Ref<Direct3D11CaptureFramePool>, _| {
            let pool = pool.ok()?;
            let frame = pool.TryGetNextFrame()?;
            let content: SizeInt32 = frame.ContentSize()?;
            let mut size = size.lock().unwrap_or_else(|e| e.into_inner());
            if (content.Width, content.Height) != (size.Width, size.Height) && content.Width > 0 && content.Height > 0 {
                // the window has another size: this frame is cut off or padded, the next ones fit
                *size = content;
                drop(frame);
                return pool.Recreate(&winrt_device(&device2)?, format, 2, content);
            }
            // SAFETY: the surface is a D3D11 texture
            let surface: ID3D11Texture2D =
                unsafe { frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()? };
            let mut latest = shared.lock().unwrap_or_else(|e| e.into_inner());
            if latest.texture.is_none() || (latest.width, latest.height) != (size.Width as u32, size.Height as u32) {
                latest.texture = Some(own_texture(&device2, &surface)?);
                (latest.width, latest.height) = (size.Width as u32, size.Height as u32);
            }
            if let Some(texture) = &latest.texture {
                // SAFETY: two textures of one device, the same size and format
                unsafe { context2.CopyResource(texture, &surface) };
            }
            Ok(())
        }))?;
        let session = pool.CreateCaptureSession(&item)?;
        // both need Windows 11 and 10 2004; older systems keep their border or cursor
        if let Err(e) = session.SetIsBorderRequired(false) {
            log::warn!("the capture border stays: {e}");
        }
        if let Err(e) = session.SetIsCursorCaptureEnabled(false) {
            log::warn!("the cursor is recorded: {e}");
        }
        session.StartCapture()?;
        Ok(WindowCapture { source, paper_white, device, context, latest, session, pool })
    }

    /// The newest frame. While it is held no new one comes in.
    pub fn latest(&self) -> MutexGuard<'_, Latest> {
        self.latest.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// The device as the Windows Runtime takes it.
fn winrt_device(device: &ID3D11Device) -> windows::core::Result<IDirect3DDevice> {
    // SAFETY: the device is ours
    unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?) }?.cast()
}

pub fn d3d_device() -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut last = windows::core::Error::empty();
    // WARP where there is no GPU at all
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let (mut device, mut context) = (None, None);
        // SAFETY: out parameters
        let made = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        match (made, device, context) {
            (Ok(()), Some(device), Some(context)) => return Ok((device, context)),
            (Err(e), ..) => last = e,
            _ => {}
        }
    }
    Err(last)
}

/// A texture like `surface` that stays ours.
fn own_texture(device: &ID3D11Device, surface: &ID3D11Texture2D) -> windows::core::Result<ID3D11Texture2D> {
    let mut description = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: an out parameter
    unsafe { surface.GetDesc(&mut description) };
    let description = D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_DEFAULT,
        // the converter's shader reads it
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
        ..description
    };
    let mut texture = None;
    // SAFETY: a valid description and an out parameter
    unsafe { device.CreateTexture2D(&description, None, Some(&mut texture))? };
    texture.ok_or_else(windows::core::Error::empty)
}
