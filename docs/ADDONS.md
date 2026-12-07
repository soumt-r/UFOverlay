# Writing a UFOverlay add-on

An add-on is a small Windows program that draws its UI in an ordinary
window. UFOverlay shows that window as a panel in VR and clicks it for you.
There is no plugin API and no SDK to link: any language that can open a
Win32 window works (Rust, C++, C#, ...).

[`examples/addon_sample.rs`](../examples/addon_sample.rs) is a complete
add-on in about 500 lines of Rust: a dark, black-and-white tile panel drawn
with Direct2D.

## What makes a window an add-on

**Its window class name starts with `UFOverlay.Addon.`**, for example
`UFOverlay.Addon.UfoDeck`. That's all UFOverlay checks. For such a window it:

- lists it under **Add-ons** in the menu, even if it is a tool window hidden
  from the taskbar and Alt+Tab;
- sends it mouse input as **posted messages** instead of moving the real
  cursor, so the PC mouse stays put and the game keeps focus;
- never brings it to the foreground;
- sizes its panel from the window size (about 0.6 mm per pixel), not like a
  desktop window.

## Where to put the window

Put it **outside every monitor**, e.g. just past the right edge of the virtual
desktop. UFOverlay can still capture it, and it stays out of the way on the
PC screen:

```rust
let right = GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN);
let y = GetSystemMetrics(SM_YVIRTUALSCREEN) + 100;
CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, title,
                WS_POPUP | WS_VISIBLE, right + 200, y, w, h, ...);
```

Keep it **visible** (`WS_VISIBLE`, not minimized). A hidden or minimized
window has nothing to capture.

## Drawing off-screen

Windows sends no `WM_PAINT` to the part of a window that is off every
monitor, and GDI / `ID2D1HwndRenderTarget` only draw the visible part. So:

- **Draw into a DXGI flip-model swap chain** (`CreateSwapChainForHwnd`,
  `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`, 2 buffers) and `Present` it. This is what
  the capture reads, on-screen or off. WPF, WinUI, Direct2D-on-DXGI and most
  game engines already work this way.
- **Draw the first frame yourself** right after creating the window; don't
  wait for a `WM_PAINT` that never comes. After that, redraw whenever your
  state changes.
- **`Present(0, ...)`**, not `Present(1, ...)`: waiting for vsync on the UI
  thread delays the next input message.

Make the process **per-monitor DPI aware**
(`SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)` or a manifest) so the
capture is 1:1 and sharp.

## Input

UFOverlay posts these messages, with client coordinates in `lParam` as usual:

| Message | When |
|---|---|
| `WM_MOUSEMOVE` | the laser moves over the panel |
| `WM_LBUTTONDOWN` / `UP` | trigger |
| `WM_RBUTTONDOWN` / `UP` | right click (controller binding) |
| `WM_MOUSEWHEEL` | stick scroll; `lParam` is in **screen** coordinates |
| `WM_MOUSELEAVE` | the laser left the panel; drop hover and pressed state |

Tips:

- **Act on press** (`WM_LBUTTONDOWN`), not on release. In VR the trigger pull
  is when people expect a reaction; acting on release feels slow.
- **The wheel is smooth.** Deltas are usually much smaller than one notch
  (120). Add them up and act when the sum crosses 120, or scroll by pixels.
- **Coalesce redraws.** Mouse moves can arrive faster than you draw. Handle
  every queued message (`PeekMessage` loop), then draw once.
- **Return `MA_NOACTIVATE` from `WM_MOUSEACTIVATE`** and use
  `WS_EX_NOACTIVATE`, so nothing steals focus from the game.
- **Mouse messages come from one hand at a time.** If both hands point at
  the add-on, the one that got there first keeps it until the other clicks.
  For both hands at once, see below.
- **There is no keyboard input yet.** The VR keyboard types into the
  foreground window, which an add-on never is.

## Both hands at once

Mouse messages can't say which hand they come from. To get each hand as its
own pointer (two faders at once, a two-hand gesture), set a window property
named `UFOverlay.Pointer` to any non-zero value after creating the window:

```rust
SetPropW(hwnd, w!("UFOverlay.Pointer"), Some(HANDLE(1 as _)));
```

```csharp
SetProp(hwnd, "UFOverlay.Pointer", (IntPtr)1);   // [DllImport("user32")]
```

From then on UFOverlay sends that window **only** the registered message
`RegisterWindowMessage("UFOverlay.Pointer")` for VR input, never the mouse
messages above. Its `lParam` holds client x / y like `WM_MOUSEMOVE`, and its
`wParam` packs:

| Bits | Meaning |
|---|---|
| 0–3 | hand: 0 left, 1 right |
| 4–7 | event: 1 move, 2 down, 3 up, 4 wheel, 5 leave |
| 8–11 | buttons held after the event: 1 trigger, 2 right click |
| 12–15 | on down / up, the button that changed (1 or 2) |
| 16–31 | on wheel, the delta (signed; 120 = one notch) |

Each hand moves, presses and leaves on its own. A hand that presses keeps
sending to your window until it releases, even if the laser slides off.
The PC mouse still arrives as ordinary mouse messages, so handle both if
your add-on can also be used on the desktop. The sample does this: it keeps
hover and pressed state per pointer (mouse, left hand, right hand).

## Installing and starting

Add-ons live in the `addons` folder next to `ufoverlay.exe`
(Settings → Add-ons → **Open** creates it):

```
addons\
  UfoDeck.exe               a single exe, or
  UfoDeck\UfoDeck.exe       a folder named like its exe, for add-ons with extra files
```

Each add-on shows up in **Settings → Add-ons** with a switch, **off by
default**. When the user turns it on, UFOverlay starts it now and with every
launch, and stops it on exit:

- It runs with its own folder as the working directory, no console window,
  and stdin / stdout / stderr closed.
- To stop it, UFOverlay posts `WM_CLOSE` to its windows and waits up to two
  seconds before ending the process. Save anything you need on `WM_CLOSE`.
- It is in a job object, so it also ends if UFOverlay crashes.

An add-on started some other way (by hand, by another app) works too: as soon
as its window exists it is listed in the menu.

## Checking without a headset

`cargo run --example addon_sample -- --onscreen` puts the sample on screen
and prints every message it gets. Without `--onscreen` it sits off-screen like
a real add-on, and
[`examples/capture_probe.rs`](../examples/capture_probe.rs) can grab a frame
of it to check that off-screen drawing works.
