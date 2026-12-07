//! Add-ons: small apps that draw their UI in an ordinary window, which
//! UFOverlay shows as a panel. See docs/ADDONS.md for the author's side.
//!
//! * A window whose class name starts with `UFOverlay.Addon.` is an add-on.
//!   It is listed even though it hides from the taskbar, never gets focus,
//!   and gets *posted* mouse messages instead of real input: the PC cursor
//!   never moves, the game keeps focus, and the window may sit outside every
//!   monitor (where SendInput can't reach).
//! * Add-ons live in `addons\` next to ufoverlay.exe, either as `Name.exe` or
//!   as `Name\Name.exe` (for ones that ship extra files). Each one is off
//!   until the user turns it on in Settings → Add-ons; then UFOverlay starts
//!   it with itself and stops it on exit.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::System::JobObjects::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS_PREFIX: &str = "UFOverlay.Addon.";

pub fn is_addon(hwnd: HWND) -> bool {
    let mut cls = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut cls) };
    n > 0 && String::from_utf16_lossy(&cls[..n as usize]).starts_with(CLASS_PREFIX)
}

// ---------------------------------------------------------------- input
//
// Each hand has its own pointer on add-ons; none of this touches the real
// mouse. An add-on that sets the window property `UFOverlay.Pointer` (any
// non-zero value) gets both hands as `UFOverlay.Pointer` messages (see
// docs/ADDONS.md). Any other add-on gets plain mouse messages, from one hand
// at a time.

/// Lives behind a `windows` feature we don't otherwise need.
const WM_MOUSELEAVE: u32 = 0x02A3;
const MK_LBUTTON: u8 = 0x1;
const MK_RBUTTON: u8 = 0x2;

/// `UFOverlay.Pointer` events (wParam bits 4..8).
const EV_MOVE: usize = 1;
const EV_DOWN: usize = 2;
const EV_UP: usize = 3;
const EV_WHEEL: usize = 4;
const EV_LEAVE: usize = 5;

fn pointer_msg() -> u32 {
    static MSG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MSG.get_or_init(|| unsafe { RegisterWindowMessageW(windows::core::w!("UFOverlay.Pointer")) })
}

/// The add-on asked for both hands.
fn wants_pointers(hwnd: HWND) -> bool {
    unsafe { !GetPropW(hwnd, windows::core::w!("UFOverlay.Pointer")).is_invalid() }
}

#[derive(Clone, Copy, Default)]
struct Ptr {
    /// The add-on this hand drives, if any.
    hwnd: Option<HWND>,
    /// It gets `UFOverlay.Pointer` messages rather than mouse messages.
    multi: bool,
    /// Client position last sent.
    pos: (i32, i32),
    /// Held buttons (MK_LBUTTON / MK_RBUTTON).
    held: u8,
}

#[derive(Default)]
pub struct Pointers {
    p: [Ptr; 2],
}

fn client(hwnd: HWND, sx: f32, sy: f32) -> (i32, i32) {
    let mut p = POINT { x: sx.round() as i32, y: sy.round() as i32 };
    unsafe {
        let _ = ScreenToClient(hwnd, &mut p);
    }
    (p.x, p.y)
}

fn xy_lparam((x, y): (i32, i32)) -> LPARAM {
    LPARAM(((y as u16 as isize) << 16) | x as u16 as isize)
}

fn post(hwnd: HWND, msg: u32, wp: usize, lp: LPARAM) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), msg, WPARAM(wp), lp);
    }
}

impl Pointers {
    /// Pointer event for hand `h`. wParam bits: 0..4 hand, 4..8 event,
    /// 8..12 held buttons, 12..16 the button that changed, 16..32 wheel delta.
    fn send_ptr(&self, h: usize, ev: usize, button: u8, wheel: i32) {
        let p = &self.p[h];
        let Some(hwnd) = p.hwnd else { return };
        let wp = h | (ev << 4) | ((p.held as usize) << 8) | ((button as usize) << 12) | ((wheel as i16 as u16 as usize) << 16);
        post(hwnd, pointer_msg(), wp, xy_lparam(p.pos));
    }

    /// Hand `h` stops driving its add-on, which hears that the pointer left
    /// (unless another hand still drives it with mouse messages).
    pub fn leave(&mut self, h: usize) {
        let p = self.p[h];
        let Some(hwnd) = p.hwnd else { return };
        if p.multi {
            self.send_ptr(h, EV_LEAVE, 0, 0);
        } else if self.p[1 - h].hwnd != Some(hwnd) {
            post(hwnd, WM_MOUSELEAVE, 0, LPARAM(0));
        }
        self.p[h] = Ptr::default();
    }

    /// Hand `h` points at add-on `hwnd`, screen (sx, sy). `pressing`: it is
    /// clicking this frame; `may_move`: not holding still for a click.
    /// Returns whether this hand drives the add-on (may click / scroll).
    pub fn aim(&mut self, h: usize, hwnd: HWND, sx: f32, sy: f32, pressing: bool, may_move: bool) -> bool {
        if self.p[h].hwnd != Some(hwnd) {
            if self.p[h].held != 0 {
                return false; // a held button stays with its add-on
            }
            let multi = wants_pointers(hwnd);
            let o = 1 - h;
            if !multi && self.p[o].hwnd == Some(hwnd) {
                // Mouse messages carry no hand: the other hand keeps this
                // add-on unless this one clicks while the other isn't holding.
                if !pressing || self.p[o].held != 0 {
                    self.leave(h);
                    return false;
                }
                self.p[o] = Ptr::default();
            }
            self.leave(h);
            self.p[h] = Ptr { hwnd: Some(hwnd), multi, pos: (i32::MIN, i32::MIN), held: 0 };
        }
        let pos = client(hwnd, sx, sy);
        if may_move && pos != self.p[h].pos {
            self.p[h].pos = pos;
            if self.p[h].multi {
                self.send_ptr(h, EV_MOVE, 0, 0);
            } else {
                post(hwnd, WM_MOUSEMOVE, self.p[h].held as usize, xy_lparam(pos));
            }
        }
        true
    }

    /// Press / release at screen (sx, sy), or where the pointer is if None.
    pub fn button(&mut self, h: usize, at: Option<(f32, f32)>, right: bool, down: bool) {
        let Some(hwnd) = self.p[h].hwnd else { return };
        if let Some((x, y)) = at {
            self.p[h].pos = client(hwnd, x, y);
        }
        let bit = if right { MK_RBUTTON } else { MK_LBUTTON };
        if down {
            self.p[h].held |= bit;
        } else {
            self.p[h].held &= !bit;
        }
        if self.p[h].multi {
            self.send_ptr(h, if down { EV_DOWN } else { EV_UP }, bit, 0);
        } else {
            let msg = match (right, down) {
                (true, true) => WM_RBUTTONDOWN,
                (true, false) => WM_RBUTTONUP,
                (false, true) => WM_LBUTTONDOWN,
                (false, false) => WM_LBUTTONUP,
            };
            post(hwnd, msg, self.p[h].held as usize, xy_lparam(self.p[h].pos));
        }
    }

    /// Wheel by `delta` (120 = one notch; usually less, the stick scrolls smoothly).
    pub fn wheel(&mut self, h: usize, delta: i32) {
        let p = self.p[h];
        let Some(hwnd) = p.hwnd else { return };
        if delta == 0 {
            return;
        }
        if p.multi {
            self.send_ptr(h, EV_WHEEL, 0, delta);
        } else {
            // WM_MOUSEWHEEL: delta in the high word, *screen* coordinates in lParam.
            let mut s = POINT { x: p.pos.0, y: p.pos.1 };
            unsafe {
                let _ = ClientToScreen(hwnd, &mut s);
            }
            post(hwnd, WM_MOUSEWHEEL, ((delta as i16 as u16 as usize) << 16) | p.held as usize, xy_lparam((s.x, s.y)));
        }
    }

    /// Hand `h` holds a button down on an add-on.
    pub fn holding(&self, h: usize) -> bool {
        self.p[h].held != 0
    }
}

// ------------------------------------------------------------- installed

pub struct Installed {
    /// File name without `.exe`; also the key in `ufoverlay.ini`.
    pub name: String,
    pub exe: PathBuf,
}

pub fn folder(exe_dir: &Path) -> PathBuf {
    exe_dir.join("addons")
}

/// `addons\Name.exe` and `addons\Name\Name.exe`, sorted by name.
pub fn installed(exe_dir: &Path) -> Vec<Installed> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(folder(exe_dir)) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        let exe = if p.is_dir() {
            match p.file_name() {
                Some(n) => p.join(n).with_extension("exe"),
                None => continue,
            }
        } else {
            p
        };
        let is_exe = exe.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe"));
        if !is_exe || !exe.is_file() {
            continue;
        }
        if let Some(name) = exe.file_stem().map(|s| s.to_string_lossy().into_owned()) {
            out.push(Installed { name, exe });
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

// --------------------------------------------------------------- launcher

/// Starts and stops the add-ons the user turned on. Every child is in a job
/// that dies with UFOverlay, so a crash or End Task leaves none behind.
pub struct Launcher {
    job: Option<HANDLE>,
    running: Vec<(String, Child)>,
    /// Asked to close; killed if still there at the deadline.
    closing: Vec<(Child, Instant)>,
}

const CLOSE_GRACE: Duration = Duration::from_secs(2);

impl Launcher {
    pub fn new() -> Self {
        let job = unsafe {
            CreateJobObjectW(None, None).ok().inspect(|&j| {
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let _ = SetInformationJobObject(
                    j,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of_val(&info) as u32,
                );
            })
        };
        Self { job, running: Vec::new(), closing: Vec::new() }
    }

    pub fn is_running(&self, name: &str) -> bool {
        self.running.iter().any(|(n, _)| n == name)
    }

    /// Make the running set match `enabled` (names from `installed`).
    pub fn sync(&mut self, exe_dir: &Path, enabled: &[String]) {
        self.reap();
        let wanted: Vec<Installed> = installed(exe_dir).into_iter().filter(|a| enabled.contains(&a.name)).collect();
        // Stop the ones no longer wanted.
        let mut k = 0;
        while k < self.running.len() {
            if wanted.iter().any(|a| a.name == self.running[k].0) {
                k += 1;
            } else {
                let (name, child) = self.running.remove(k);
                crate::log_line(&format!("addon: stopping {name}"));
                self.close(child);
            }
        }
        // Start the missing ones.
        for a in wanted {
            if self.is_running(&a.name) {
                continue;
            }
            const CREATE_NO_WINDOW: u32 = 0x0800_0000; // no console for console-subsystem add-ons
            let spawned = {
                use std::os::windows::process::CommandExt;
                Command::new(&a.exe)
                    .current_dir(a.exe.parent().unwrap_or(exe_dir))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
            };
            match spawned {
                Ok(child) => {
                    if let Some(job) = self.job {
                        use std::os::windows::io::AsRawHandle;
                        unsafe {
                            let _ = AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()));
                        }
                    }
                    crate::log_line(&format!("addon: started {} (pid {})", a.name, child.id()));
                    self.running.push((a.name, child));
                }
                Err(e) => crate::log_line(&format!("addon: could not start {}: {e}", a.name)),
            }
        }
    }

    /// Forget add-ons that exited on their own; kill ones that ignored WM_CLOSE.
    pub fn reap(&mut self) {
        self.running.retain_mut(|(name, c)| match c.try_wait() {
            Ok(None) => true,
            r => {
                crate::log_line(&format!("addon: {name} exited ({r:?})"));
                false
            }
        });
        let now = Instant::now();
        self.closing.retain_mut(|(c, deadline)| {
            if !matches!(c.try_wait(), Ok(None)) {
                return false;
            }
            if now >= *deadline {
                let _ = c.kill();
                return false;
            }
            true
        });
    }

    /// Ask politely (WM_CLOSE to its windows), kill later if it stays.
    fn close(&mut self, child: Child) {
        post_close(child.id());
        self.closing.push((child, Instant::now() + CLOSE_GRACE));
    }

    /// On exit: ask every add-on to close, wait briefly, then kill the rest.
    pub fn stop_all(&mut self) {
        for (_, c) in std::mem::take(&mut self.running) {
            self.close(c);
        }
        let until = Instant::now() + Duration::from_millis(800);
        while !self.closing.is_empty() && Instant::now() < until {
            self.reap();
            std::thread::sleep(Duration::from_millis(40));
        }
        for (mut c, _) in self.closing.drain(..) {
            let _ = c.kill();
        }
    }
}

/// WM_CLOSE to every top-level window of process `pid`.
fn post_close(pid: u32) {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        let mut owner = 0u32;
        unsafe {
            GetWindowThreadProcessId(h, Some(&mut owner));
            if owner == lp.0 as u32 {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(pid as isize));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_flat_and_foldered_addons() {
        let root = std::env::temp_dir().join(format!("ufo_addons_{}", std::process::id()));
        let dir = folder(&root);
        std::fs::create_dir_all(dir.join("Deck")).unwrap();
        std::fs::create_dir_all(dir.join("Empty")).unwrap();
        std::fs::write(dir.join("mic.exe"), b"").unwrap();
        std::fs::write(dir.join("readme.txt"), b"").unwrap();
        std::fs::write(dir.join("Deck").join("Deck.exe"), b"").unwrap();
        std::fs::write(dir.join("Deck").join("helper.exe"), b"").unwrap();
        let names: Vec<String> = installed(&root).into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["Deck", "mic"]);
        let _ = std::fs::remove_dir_all(root);
    }
}
