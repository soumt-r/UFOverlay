//! Experiment: can Windows.Graphics.Capture see a window that is off-screen
//! and hidden from the taskbar? Grabs one frame of the first window whose
//! title contains the given text and saves it as a BMP.
//!
//!   cargo run --example capture_probe -- "Addon Sample" out.bmp

use std::sync::mpsc;
use std::time::Duration;

use windows::core::{IInspectable, Interface};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::*;

fn find(needle: &str) -> Option<HWND> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        let st = unsafe { &mut *(lp.0 as *mut (String, Option<HWND>)) };
        let mut buf = [0u16; 256];
        let n = unsafe { GetWindowTextW(h, &mut buf) };
        if n > 0 && String::from_utf16_lossy(&buf[..n as usize]).contains(&st.0) {
            st.1 = Some(h);
            return false.into();
        }
        true.into()
    }
    let mut st = (needle.to_string(), None);
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut st as *mut _ as isize));
    }
    st.1
}

fn main() -> windows::core::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let needle = args.get(1).cloned().unwrap_or_else(|| "Addon Test".into());
    let out = args.get(2).cloned().unwrap_or_else(|| "probe.bmp".into());
    let hwnd = find(&needle).expect("window not found");
    let mut r = Default::default();
    unsafe { GetWindowRect(hwnd, &mut r)? };
    let ex = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    println!("window {:?} rect {r:?} toolwindow {}", hwnd.0, ex & WS_EX_TOOLWINDOW.0 != 0);

    let mut device = None;
    let mut ctx = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )?;
    }
    let (device, ctx): (ID3D11Device, ID3D11DeviceContext) = (device.unwrap(), ctx.unwrap());
    let winrt: windows::Graphics::DirectX::Direct3D11::IDirect3DDevice =
        unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)? }.cast()?;

    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd)? };
    let size = item.Size()?;
    println!("capture item size {}x{}", size.Width, size.Height);
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 1, size)?;
    let (tx, rx) = mpsc::channel();
    pool.FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |p, _| {
        if let Some(p) = p.as_ref() {
            if let Ok(f) = p.TryGetNextFrame() {
                let _ = tx.send(f);
            }
        }
        Ok(())
    }))?;
    let session = pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsBorderRequired(false);
    session.StartCapture()?;
    let frame = match rx.recv_timeout(Duration::from_secs(3)) {
        Ok(f) => f,
        Err(_) => {
            println!("RESULT: no frame within 3 s");
            std::process::exit(2);
        }
    };
    let tex: ID3D11Texture2D = unsafe { frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()? };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { tex.GetDesc(&mut desc) };
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    desc.MiscFlags = 0;
    let mut staging = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut staging))? };
    let staging = staging.unwrap();
    unsafe { ctx.CopyResource(&staging, &tex) };
    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m))? };
    let (w, h) = (desc.Width as usize, desc.Height as usize);
    let mut px = Vec::with_capacity(w * h * 4);
    let mut nonblack = 0usize;
    for y in 0..h {
        let row = unsafe { std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), w * 4) };
        nonblack += row.chunks(4).filter(|p| p[0] as u32 + p[1] as u32 + p[2] as u32 > 30).count();
        px.extend_from_slice(row);
    }
    unsafe { ctx.Unmap(&staging, 0) };
    let _ = session.Close();
    println!("RESULT: frame {w}x{h}, {:.1}% non-black pixels", nonblack as f64 * 100.0 / (w * h) as f64);

    // 32-bit top-down BMP.
    let mut bmp = Vec::new();
    let data = (w * h * 4) as u32;
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(54 + data).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&54u32.to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&(w as i32).to_le_bytes());
    bmp.extend_from_slice(&(-(h as i32)).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&32u16.to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&data.to_le_bytes());
    bmp.extend_from_slice(&[0; 16]);
    bmp.extend_from_slice(&px);
    std::fs::write(&out, bmp).expect("write bmp");
    println!("saved {out}");
    Ok(())
}
