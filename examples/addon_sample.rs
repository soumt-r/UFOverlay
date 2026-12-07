//! A sample UFOverlay add-on: an ordinary desktop window, drawn in the ReUI
//! style (dark theme, PanelTile grid) with Direct2D + DirectWrite. No web
//! runtime, nothing to install: both ship with Windows.
//!
//! It sits off-screen (outside every monitor) and is hidden from the taskbar
//! and Alt+Tab, so only UFOverlay shows it. UFOverlay recognises it by its
//! window class prefix `UFOverlay.Addon.` and clicks it with posted mouse
//! messages instead of moving the real cursor. See docs/ADDONS.md.
//!
//!   cargo run --example addon_sample              (off-screen)
//!   cargo run --example addon_sample -- --onscreen
//!   cargo run --example addon_sample -- --mouse-only   (one hand, mouse messages)
//!
//! To have UFOverlay start it, build it (`cargo build --release --example
//! addon_sample`), copy the exe into the `addons` folder next to
//! ufoverlay.exe and switch it on under Settings > Add-ons.
//!
//! Every click / wheel it receives is printed, so it can be checked without
//! a headset.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::core::{w, Interface, BOOL, PCWSTR};
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

// ---- ReUI tokens (dark theme), from the ReUI design system's tokens.json
const BG_WINDOW: u32 = 0x0b0b0c;
const SURFACE_1: u32 = 0x18181a;
const SURFACE_2: u32 = 0x1f1f22;
const SURFACE_3: u32 = 0x27272b;
const HAIRLINE: (u32, f32) = (0xffffff, 0x0f as f32 / 255.0);
const TEXT_PRIMARY: u32 = 0xf5f5f7;
const TEXT_SECONDARY: u32 = 0x9a9aa0;
const ACCENT: u32 = 0xf5f5f7;
const ON_ACCENT: u32 = 0x0b0b0c;
const ON_ACCENT_SECONDARY: u32 = 0x55555a;
const FOCUS_RING: u32 = 0xf5f5f7;
const SPACE_2: f32 = 8.0;
const SPACE_3: f32 = 12.0;
const SPACE_4: f32 = 16.0;
const RADIUS_MD: f32 = 14.0;
const TILE_COL: f32 = 235.0;
const TILE_ROW: f32 = 112.0;
const TILE_GAP: f32 = 12.0;
const FLASH: Duration = Duration::from_millis(160);
const WM_MOUSELEAVE: u32 = 0x02A3;

// Window: padding space-4, a header line, then a 2 x 2 tile grid.
const HEADER: f32 = 24.0;
const GRID_TOP: f32 = SPACE_4 + HEADER + SPACE_3;
const W: i32 = (SPACE_4 * 2.0 + TILE_COL * 2.0 + TILE_GAP) as i32; // 514
const H: i32 = (GRID_TOP + TILE_ROW * 2.0 + TILE_GAP + SPACE_4) as i32; // 304

#[derive(Clone, Copy)]
enum Kind {
    /// Stays lit while on. (title, glyph off, glyph on, meta off, meta on)
    Toggle(&'static str, char, char, &'static str, &'static str),
    /// Lights for a moment when pressed. (title, glyph, meta)
    Button(&'static str, char, &'static str),
}

// Segoe Fluent Icons / Segoe MDL2 Assets code points.
const TILES: [Kind; 4] = [
    Kind::Toggle("음소거", '\u{E720}', '\u{EC54}', "꺼짐", "켜짐"),
    Kind::Toggle("녹화", '\u{E7C8}', '\u{E7C8}', "꺼짐", "녹화 중"),
    Kind::Button("장면 전환", '\u{E8AB}', "다음 장면으로"),
    Kind::Button("클립 저장", '\u{E74E}', "마지막 30초"),
];

struct Gfx {
    rt: ID2D1DeviceContext,
    swap: IDXGISwapChain1,
    brush: ID2D1SolidColorBrush,
    headline: IDWriteTextFormat,
    callout: IDWriteTextFormat,
    icon: IDWriteTextFormat,
}

#[derive(Default)]
struct State {
    on: [bool; 4],
    flash: [Option<Instant>; 4],
    /// Per pointer (mouse, left hand, right hand): the tile under it / held down.
    hover: [Option<usize>; POINTERS],
    pressed: [Option<usize>; POINTERS],
    clicks: u32,
    wheel: i32,
    dirty: bool,
    moves: u32,
    hover_changes: u32,
    gfx: Option<Gfx>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
}

fn tile_rect(i: usize) -> D2D_RECT_F {
    let (col, row) = ((i % 2) as f32, (i / 2) as f32);
    let left = SPACE_4 + col * (TILE_COL + TILE_GAP);
    let top = GRID_TOP + row * (TILE_ROW + TILE_GAP);
    D2D_RECT_F { left, top, right: left + TILE_COL, bottom: top + TILE_ROW }
}

fn hit(x: i32, y: i32) -> Option<usize> {
    let (x, y) = (x as f32, y as f32);
    (0..TILES.len()).find(|&i| {
        let r = tile_rect(i);
        x >= r.left && x < r.right && y >= r.top && y < r.bottom
    })
}

fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32)
}

fn rgb(c: u32) -> D2D1_COLOR_F {
    rgba(c, 1.0)
}

fn rgba(c: u32, a: f32) -> D2D1_COLOR_F {
    let f = |s: u32| ((c >> s) & 0xff) as f32 / 255.0;
    D2D1_COLOR_F { r: f(16), g: f(8), b: f(0), a }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// First installed family of `names`, so the add-on uses Pretendard (ReUI's
/// face) when present and Segoe UI otherwise. Hangul falls back by itself.
unsafe fn pick_family(dw: &IDWriteFactory, names: &[PCWSTR]) -> PCWSTR {
    let mut coll = None;
    if unsafe { dw.GetSystemFontCollection(&mut coll, false) }.is_ok() {
        if let Some(coll) = coll {
            for &n in names {
                let (mut idx, mut found) = (0u32, BOOL(0));
                if unsafe { coll.FindFamilyName(n, &mut idx, &mut found) }.is_ok() && found.as_bool() {
                    return n;
                }
            }
        }
    }
    *names.last().unwrap()
}

unsafe fn text_format(dw: &IDWriteFactory, family: PCWSTR, weight: i32, size: f32) -> IDWriteTextFormat {
    unsafe {
        let f = dw
            .CreateTextFormat(
                family,
                None,
                DWRITE_FONT_WEIGHT(weight),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("ko-kr"),
            )
            .expect("CreateTextFormat");
        let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        f
    }
}

unsafe fn make_gfx(hwnd: HWND) -> Gfx {
    unsafe {
        // A flip-model swap chain hands whole frames to DWM, so the window has
        // content even where no monitor is (an HWND render target only paints
        // the visible part).
        let mut dev = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            None,
        )
        .expect("D3D11CreateDevice");
        let dev: ID3D11Device = dev.unwrap();
        let dxgi_factory: IDXGIFactory2 = CreateDXGIFactory1().expect("CreateDXGIFactory1");
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: W as u32,
            Height: H as u32,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let swap = dxgi_factory.CreateSwapChainForHwnd(&dev, hwnd, &desc, None, None).expect("CreateSwapChainForHwnd");
        let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).expect("D2D1CreateFactory");
        let rt = d2d
            .CreateDevice(&dev.cast::<IDXGIDevice>().unwrap())
            .and_then(|d| d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE))
            .expect("D2D device context");
        let surface: IDXGISurface = swap.GetBuffer(0).expect("GetBuffer");
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let target = rt.CreateBitmapFromDxgiSurface(&surface, Some(&props)).expect("target bitmap");
        rt.SetTarget(&target);
        rt.SetDpi(96.0, 96.0); // 1 unit = 1 px, like the ReUI canvas
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE); // no colour fringes in VR
        let brush = rt.CreateSolidColorBrush(&rgb(TEXT_PRIMARY), None).expect("brush");
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).expect("DWriteCreateFactory");
        let sans = pick_family(&dw, &[w!("Pretendard JP"), w!("Pretendard"), w!("Segoe UI")]);
        let icons = pick_family(&dw, &[w!("Segoe Fluent Icons"), w!("Segoe MDL2 Assets")]);
        Gfx {
            headline: text_format(&dw, sans, 600, 15.0),
            callout: text_format(&dw, sans, 400, 13.0),
            icon: text_format(&dw, icons, 400, 24.0),
            rt,
            swap,
            brush,
        }
    }
}

unsafe fn text(g: &Gfx, s: &str, fmt: &IDWriteTextFormat, r: D2D_RECT_F, color: D2D1_COLOR_F) {
    unsafe {
        g.brush.SetColor(&color);
        g.rt.DrawText(&wide(s), fmt, &r, &g.brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
    }
}

unsafe fn draw(st: &State, g: &Gfx) {
    let rt = &g.rt;
    let now = Instant::now();
    unsafe {
        rt.BeginDraw();
        rt.Clear(Some(&rgb(BG_WINDOW)));

        // Header: name on the left, counters on the right (callout, secondary).
        let head = D2D_RECT_F { left: SPACE_4, top: SPACE_4, right: W as f32 - SPACE_4, bottom: SPACE_4 + HEADER };
        text(g, "Addon Sample", &g.headline, head, rgb(TEXT_PRIMARY));
        let counters = format!("클릭 {} · 휠 {}", st.clicks, st.wheel / 120);
        let _ = g.callout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING);
        text(g, &counters, &g.callout, head, rgb(TEXT_SECONDARY));
        let _ = g.callout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);

        for (i, kind) in TILES.iter().enumerate() {
            let r = tile_rect(i);
            let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: RADIUS_MD, radiusY: RADIUS_MD };
            let flashing = st.flash[i].is_some_and(|t| now < t + FLASH);
            let lit = st.on[i] || flashing;
            let hover = st.hover.contains(&Some(i));

            // Surface: accent when lit, else surface-1 / -2 (laser over) / -3 (pressed).
            let surface = if lit {
                ACCENT
            } else if st.pressed.contains(&Some(i)) {
                SURFACE_3
            } else if hover {
                SURFACE_2
            } else {
                SURFACE_1
            };
            g.brush.SetColor(&rgb(surface));
            rt.FillRoundedRectangle(&rr, &g.brush);
            if !lit {
                let inset = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: r.left + 0.5, top: r.top + 0.5, right: r.right - 0.5, bottom: r.bottom - 0.5 },
                    radiusX: RADIUS_MD - 0.5,
                    radiusY: RADIUS_MD - 0.5,
                };
                g.brush.SetColor(&rgba(HAIRLINE.0, HAIRLINE.1));
                rt.DrawRoundedRectangle(&inset, &g.brush, 1.0, None);
            }
            // Focus ring: 2px, 2px gap, on whatever the laser is over.
            if hover {
                let o = 3.0; // gap 2 + half the stroke
                let ring = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: r.left - o, top: r.top - o, right: r.right + o, bottom: r.bottom + o },
                    radiusX: RADIUS_MD + o,
                    radiusY: RADIUS_MD + o,
                };
                g.brush.SetColor(&rgb(FOCUS_RING));
                rt.DrawRoundedRectangle(&ring, &g.brush, 2.0, None);
            }

            let (title, glyph, meta) = match *kind {
                Kind::Toggle(t, g_off, g_on, m_off, m_on) => (t, if st.on[i] { g_on } else { g_off }, if st.on[i] { m_on } else { m_off }),
                Kind::Button(t, gl, m) => (t, gl, m),
            };
            let (c_main, c_meta, c_icon) = if lit {
                (rgb(ON_ACCENT), rgb(ON_ACCENT_SECONDARY), rgb(ON_ACCENT))
            } else {
                (rgb(TEXT_PRIMARY), rgb(TEXT_SECONDARY), rgb(if hover { TEXT_PRIMARY } else { TEXT_SECONDARY }))
            };
            // Icon 24 at the top left; title (headline) and meta (callout) at the bottom.
            let (l, rgt) = (r.left + SPACE_4, r.right - SPACE_4);
            let icon_r = D2D_RECT_F { left: l, top: r.top + SPACE_4, right: rgt, bottom: r.top + SPACE_4 + 24.0 };
            text(g, &glyph.to_string(), &g.icon, icon_r, c_icon);
            let meta_r = D2D_RECT_F { left: l, top: r.bottom - SPACE_4 - 18.0, right: rgt, bottom: r.bottom - SPACE_4 };
            let title_r = D2D_RECT_F { left: l, top: meta_r.top - 20.0 - SPACE_2 / 4.0, right: rgt, bottom: meta_r.top - SPACE_2 / 4.0 };
            text(g, title, &g.headline, title_r, c_main);
            text(g, meta, &g.callout, meta_r, c_meta);
        }
        let _ = rt.EndDraw(None, None);
        // Don't wait for vblank: the message thread must stay free for input.
        let _ = g.swap.Present(0, DXGI_PRESENT(0));
    }
}

/// Ask for a frame. Drawn once the message queue is empty (see main), so a
/// burst of input costs one frame, not one per message.
fn redraw(_hwnd: HWND) {
    ST.with_borrow_mut(|st| st.dirty = true);
}

/// Draw now, without waiting for WM_PAINT: Windows sends no WM_PAINT for the
/// parts of a window outside every monitor, and add-ons live off-screen.
fn draw_now(hwnd: HWND) {
    ST.with_borrow_mut(|st| {
        st.dirty = false;
        if st.gfx.is_none() {
            st.gfx = Some(unsafe { make_gfx(hwnd) });
        }
        unsafe { draw(st, st.gfx.as_ref().unwrap()) };
    });
}

/// Milliseconds since start, for the log.
fn ms() -> u128 {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis()
}

fn label(i: usize) -> &'static str {
    match TILES[i] {
        Kind::Toggle(t, ..) | Kind::Button(t, ..) => t,
    }
}

/// Who is pointing: 0 = the mouse, 1 = left hand, 2 = right hand.
const POINTERS: usize = 3;

/// `UFOverlay.Pointer`: UFOverlay sends each hand as its own pointer to
/// add-ons that set the window property of the same name. wParam bits:
/// 0..4 hand (0 left, 1 right), 4..8 event, 8..12 held buttons (1 trigger,
/// 2 right click), 12..16 the button that changed, 16..32 wheel delta.
/// lParam: client x, y like WM_MOUSEMOVE.
fn pointer_msg() -> u32 {
    static MSG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MSG.get_or_init(|| unsafe { RegisterWindowMessageW(w!("UFOverlay.Pointer")) })
}
const EV_MOVE: usize = 1;
const EV_DOWN: usize = 2;
const EV_UP: usize = 3;
const EV_WHEEL: usize = 4;
const EV_LEAVE: usize = 5;

fn who(p: usize) -> &'static str {
    ["mouse", "left", "right"][p]
}

fn on_down(hwnd: HWND, p: usize, x: i32, y: i32, right: bool) {
    ST.with_borrow_mut(|st| {
        st.clicks += 1;
        let t = hit(x, y);
        st.pressed[p] = t;
        // Act on press: in VR the trigger pull is the moment people
        // expect a response; waiting for release reads as lag.
        if let Some(i) = t {
            match TILES[i] {
                Kind::Toggle(..) => st.on[i] = !st.on[i],
                Kind::Button(..) => {
                    st.flash[i] = Some(Instant::now());
                    unsafe { SetTimer(Some(hwnd), i + 1, FLASH.as_millis() as u32, None) };
                }
            }
        }
        println!(
            "[{:>7}] {} {} down at ({x},{y}) -> {} {}",
            ms(),
            who(p),
            if right { "right" } else { "left" },
            t.map_or("-", label),
            t.map_or("", |i| if st.on[i] { "on" } else { "" }),
        );
    });
    redraw(hwnd);
}

fn on_up(hwnd: HWND, p: usize, x: i32, y: i32) {
    ST.with_borrow_mut(|st| st.pressed[p] = None);
    println!("[{:>7}] {} up at ({x},{y})", ms(), who(p));
    redraw(hwnd);
}

fn on_move(hwnd: HWND, p: usize, x: i32, y: i32) {
    let changed = ST.with_borrow_mut(|st| {
        st.moves += 1;
        let h = hit(x, y);
        let changed = std::mem::replace(&mut st.hover[p], h) != h;
        if changed {
            st.hover_changes += 1;
            println!("[{:>7}] {} hover {} at ({x},{y})", ms(), who(p), h.map_or("-", label));
        }
        changed
    });
    if changed {
        redraw(hwnd);
    }
}

fn on_leave(hwnd: HWND, p: usize) {
    ST.with_borrow_mut(|st| {
        st.hover[p] = None;
        st.pressed[p] = None;
        println!("[{:>7}] {} leave (moves so far {}, hover changes {})", ms(), who(p), st.moves, st.hover_changes);
    });
    redraw(hwnd);
}

fn on_wheel(hwnd: HWND, d: i32) {
    // UFOverlay sends smooth, sub-notch deltas: add them up, a notch is 120.
    let notch_changed = ST.with_borrow_mut(|st| {
        let before = st.wheel / 120;
        st.wheel += d;
        before != st.wheel / 120
    });
    // Only redraw when what's shown changes (the notch count).
    if notch_changed {
        println!("[{:>7}] wheel notch -> {}", ms(), ST.with_borrow(|st| st.wheel / 120));
        redraw(hwnd);
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe { BeginPaint(hwnd, &mut ps) };
            draw_now(hwnd);
            let _ = unsafe { EndPaint(hwnd, &ps) };
            LRESULT(0)
        }
        // Plain mouse messages: from the PC mouse, or from UFOverlay for
        // add-ons that don't ask for both hands.
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            let (x, y) = xy(lp);
            on_down(hwnd, 0, x, y, msg == WM_RBUTTONDOWN);
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            let (x, y) = xy(lp);
            on_up(hwnd, 0, x, y);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            on_move(hwnd, 0, x, y);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            on_leave(hwnd, 0);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            on_wheel(hwnd, ((wp.0 >> 16) & 0xffff) as i16 as i32);
            LRESULT(0)
        }
        WM_TIMER => {
            let _ = unsafe { KillTimer(Some(hwnd), wp.0) };
            redraw(hwnd);
            LRESULT(0)
        }
        // Never take focus from the game, even if something activates us.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        m if m == pointer_msg() => {
            let p = 1 + (wp.0 & 0xf).min(1);
            let (x, y) = xy(lp);
            match (wp.0 >> 4) & 0xf {
                EV_MOVE => on_move(hwnd, p, x, y),
                EV_DOWN => on_down(hwnd, p, x, y, (wp.0 >> 12) & 0xf == 2),
                EV_UP => on_up(hwnd, p, x, y),
                EV_WHEEL => on_wheel(hwnd, ((wp.0 >> 16) & 0xffff) as i16 as i32),
                EV_LEAVE => on_leave(hwnd, p),
                _ => {}
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let onscreen = args.iter().any(|a| a == "--onscreen");
    // --overhang N: leave N px of the window on the desktop's right edge.
    let overhang: Option<i32> = args.iter().position(|a| a == "--overhang").and_then(|i| args.get(i + 1)?.parse().ok());
    unsafe {
        // Real pixels, so the capture is 1:1 and sharp (no DPI stretching).
        let _ =
            windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let inst = GetModuleHandleW(None).unwrap();
        let class = w!("UFOverlay.Addon.Sample");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: inst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        // Just past the right edge of the whole virtual desktop.
        let right = GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let (x, y) = match (onscreen, overhang) {
            (true, _) => (100, 100),
            (_, Some(n)) => (right - n, 100),
            _ => (right + 200, GetSystemMetrics(SM_YVIRTUALSCREEN) + 100),
        };
        let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(ex, class, w!("Addon Sample"), WS_POPUP | WS_VISIBLE, x, y, W, H, None, None, Some(inst.into()), None)
            .expect("CreateWindowExW");
        // Ask UFOverlay for both hands as separate pointers (UFOverlay.Pointer
        // messages). Without this it sends plain mouse messages, one hand at a time.
        if !args.iter().any(|a| a == "--mouse-only") {
            let _ = SetPropW(hwnd, w!("UFOverlay.Pointer"), Some(windows::Win32::Foundation::HANDLE(1 as _)));
        }
        println!("addon_sample window at ({x},{y}) {W}x{H}, hwnd {:?}", hwnd.0);
        ms(); // start the log clock
        draw_now(hwnd); // first frame, even if no WM_PAINT ever comes
        let mut msg = MSG::default();
        'run: while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            // Handle everything already queued, then draw at most once.
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'run;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if ST.with_borrow(|st| st.dirty) {
                draw_now(hwnd);
            }
        }
    }
}
