//! Native Win32 device shell (`--window`): frameless rounded device window + floating
//! side toolbar (AVD-style, apna design), per-monitor DPI aware.
//!
//! - gfxstream apna post thread device window ke screen area me child subwindow banakar
//!   frames present karta hai (`gfxstream_backend_setup_window`).
//! - Mouse -> multitouch, keys -> nav keys, toolbar buttons -> `UiEvent` (vCPU loop inhe
//!   virtio-input events me badalta hai).
//! - Status strip asli VMM signals dikhata hai (`UiShared`), koi fake "ready" nahi.
//! - APK drag-drop / Install button SDK ka `adb` use karta hai (`adb install -r`).
//! - Screenshot: screen area ka on-screen BitBlt (window size par) -> PNG + clipboard.
//!
//! gfxstream ka child subwindow mouse input kha leta, isliye timer par har child window
//! disable kiya jaata hai — disabled child par click parent (hum) ko milta hai.

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

pub type SetupWindowFn = unsafe extern "C" fn(*mut c_void, i32, i32, i32, i32, i32, i32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiEvent {
    /// Display (framebuffer) pixel coordinates.
    TouchDown { x: i32, y: i32 },
    TouchMove { x: i32, y: i32 },
    TouchUp,
    Key { code: u16, pressed: bool },
    Closed,
}

/// VMM -> UI live state.
#[derive(Debug, Default)]
pub struct UiShared {
    /// 0 = booting kernel, 1 = Android starting (input driver up), 2 = running (UI renderer connected).
    pub phase: AtomicU8,
    pub adb_clients: AtomicU32,
}

pub struct UiConfig {
    pub title: String,
    pub fb: (u32, u32),
    pub scale: f32,
    pub setup: Option<SetupWindowFn>,
    /// `(adb.exe, port)` for APK install; `None` = install disabled.
    pub adb: Option<(PathBuf, u16)>,
    pub shared: Arc<UiShared>,
}

// ---------------------------------------------------------------- Win32 FFI

type Hwnd = *mut c_void;
type Hdc = *mut c_void;
type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;
type EnumProc = unsafe extern "system" fn(Hwnd, isize) -> i32;

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    wnd_proc: WndProc,
    cls_extra: i32,
    wnd_extra: i32,
    instance: *mut c_void,
    icon: *mut c_void,
    cursor: *mut c_void,
    background: *mut c_void,
    menu_name: *const u16,
    class_name: *const u16,
    icon_sm: *mut c_void,
}

#[repr(C)]
struct Msg {
    hwnd: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: [i32; 2],
    private: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { left: x, top: y, right: x + w, bottom: y + h }
    }
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    fn w(&self) -> i32 {
        self.right - self.left
    }
    fn h(&self) -> i32 {
        self.bottom - self.top
    }
}

#[repr(C)]
struct PaintStruct {
    hdc: Hdc,
    erase: i32,
    rc: Rect,
    restore: i32,
    inc_update: i32,
    reserved: [u8; 32],
}

#[repr(C)]
struct TrackMouseEventS {
    cb_size: u32,
    flags: u32,
    hwnd: Hwnd,
    hover_time: u32,
}

/// `TOOLINFOW` v2 layout (comctl32 v5 compatible; no `lpReserved`).
#[repr(C)]
struct ToolInfoW {
    cb_size: u32,
    flags: u32,
    hwnd: Hwnd,
    id: usize,
    rect: Rect,
    hinst: *mut c_void,
    text: *const u16,
    lparam: isize,
}

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_ppm: i32,
    y_ppm: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct SystemTime {
    year: u16,
    month: u16,
    dow: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    ms: u16,
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(c: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex: u32, class: *const u16, title: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32,
        parent: Hwnd, menu: *mut c_void, inst: *mut c_void, param: *mut c_void,
    ) -> Hwnd;
    fn DefWindowProcW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
    fn GetMessageW(m: *mut Msg, h: Hwnd, min: u32, max: u32) -> i32;
    fn TranslateMessage(m: *const Msg) -> i32;
    fn DispatchMessageW(m: *const Msg) -> isize;
    fn PostQuitMessage(code: i32);
    fn PostMessageW(h: Hwnd, m: u32, w: usize, l: isize) -> i32;
    fn LoadCursorW(inst: *mut c_void, name: *const u16) -> *mut c_void;
    fn ShowWindow(h: Hwnd, cmd: i32) -> i32;
    fn SetCapture(h: Hwnd) -> Hwnd;
    fn ReleaseCapture() -> i32;
    fn SetTimer(h: Hwnd, id: usize, ms: u32, f: *mut c_void) -> usize;
    fn EnumChildWindows(parent: Hwnd, f: EnumProc, l: isize) -> i32;
    fn IsWindowEnabled(h: Hwnd) -> i32;
    fn EnableWindow(h: Hwnd, enable: i32) -> i32;
    fn DestroyWindow(h: Hwnd) -> i32;
    fn BeginPaint(h: Hwnd, ps: *mut PaintStruct) -> Hdc;
    fn EndPaint(h: Hwnd, ps: *const PaintStruct) -> i32;
    fn FillRect(dc: Hdc, r: *const Rect, brush: *mut c_void) -> i32;
    fn InvalidateRect(h: Hwnd, r: *const Rect, erase: i32) -> i32;
    fn GetClientRect(h: Hwnd, r: *mut Rect) -> i32;
    fn GetWindowRect(h: Hwnd, r: *mut Rect) -> i32;
    fn SetWindowPos(h: Hwnd, after: Hwnd, x: i32, y: i32, w: i32, cy: i32, flags: u32) -> i32;
    fn SetWindowRgn(h: Hwnd, rgn: *mut c_void, redraw: i32) -> i32;
    fn ClientToScreen(h: Hwnd, p: *mut [i32; 2]) -> i32;
    fn TrackMouseEvent(t: *mut TrackMouseEventS) -> i32;
    fn DrawTextW(dc: Hdc, s: *const u16, n: i32, r: *mut Rect, fmt: u32) -> i32;
    fn CreateIconFromResourceEx(bits: *const u8, size: u32, icon: i32, ver: u32, cx: i32, cy: i32, flags: u32) -> *mut c_void;
    fn DrawIconEx(dc: Hdc, x: i32, y: i32, icon: *mut c_void, cx: i32, cy: i32, step: u32, brush: *mut c_void, flags: u32) -> i32;
    fn DestroyIcon(icon: *mut c_void) -> i32;
    fn GetDC(h: Hwnd) -> Hdc;
    fn ReleaseDC(h: Hwnd, dc: Hdc) -> i32;
    fn GetDpiForWindow(h: Hwnd) -> u32;
    fn SetProcessDpiAwarenessContext(ctx: isize) -> i32;
    fn CreatePopupMenu() -> *mut c_void;
    fn AppendMenuW(m: *mut c_void, flags: u32, id: usize, s: *const u16) -> i32;
    fn TrackPopupMenu(m: *mut c_void, flags: u32, x: i32, y: i32, r: i32, h: Hwnd, rc: *const Rect) -> i32;
    fn DestroyMenu(m: *mut c_void) -> i32;
    fn SendMessageW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
    fn SetForegroundWindow(h: Hwnd) -> i32;
    fn OpenClipboard(h: Hwnd) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(fmt: u32, mem: *mut c_void) -> *mut c_void;
    fn CloseClipboard() -> i32;
    fn MessageBoxW(h: Hwnd, text: *const u16, caption: *const u16, ty: u32) -> i32;
    fn IsIconic(h: Hwnd) -> i32;
    fn SetLayeredWindowAttributes(h: Hwnd, key: u32, alpha: u8, flags: u32) -> i32;
    fn GetCursorPos(p: *mut [i32; 2]) -> i32;
    fn GetKeyState(vk: i32) -> i16;
    fn MonitorFromWindow(h: Hwnd, flags: u32) -> *mut c_void;
    fn GetMonitorInfoW(m: *mut c_void, mi: *mut MonitorInfo) -> i32;
}

#[repr(C)]
struct MonitorInfo {
    cb_size: u32,
    monitor: Rect,
    work: Rect,
    flags: u32,
}

/// Window jis monitor par hai uska work area (taskbar ke bina).
fn work_area(h: Hwnd) -> Rect {
    let mut mi = MonitorInfo { cb_size: std::mem::size_of::<MonitorInfo>() as u32, monitor: Rect::default(), work: Rect::default(), flags: 0 };
    // SAFETY: valid hwnd, out-struct with cb_size set.
    unsafe { GetMonitorInfoW(MonitorFromWindow(h, 2), &mut mi) };
    mi.work
}

#[link(name = "gdi32")]
extern "system" {
    fn GetStockObject(i: i32) -> *mut c_void;
    fn CreateSolidBrush(c: u32) -> *mut c_void;
    fn CreatePen(style: i32, w: i32, c: u32) -> *mut c_void;
    fn DeleteObject(o: *mut c_void) -> i32;
    fn SelectObject(dc: Hdc, o: *mut c_void) -> *mut c_void;
    fn RoundRect(dc: Hdc, l: i32, t: i32, r: i32, b: i32, w: i32, h: i32) -> i32;
    fn Ellipse(dc: Hdc, l: i32, t: i32, r: i32, b: i32) -> i32;
    fn SetBkMode(dc: Hdc, mode: i32) -> i32;
    fn SetTextColor(dc: Hdc, c: u32) -> u32;
    fn CreateFontW(
        h: i32, w: i32, esc: i32, orient: i32, weight: i32, italic: u32, underline: u32,
        strike: u32, charset: u32, outp: u32, clip: u32, quality: u32, pitch: u32, face: *const u16,
    ) -> *mut c_void;
    fn CreateRoundRectRgn(l: i32, t: i32, r: i32, b: i32, w: i32, h: i32) -> *mut c_void;
    fn CreateCompatibleDC(dc: Hdc) -> Hdc;
    fn CreateCompatibleBitmap(dc: Hdc, w: i32, h: i32) -> *mut c_void;
    fn DeleteDC(dc: Hdc) -> i32;
    fn BitBlt(dst: Hdc, x: i32, y: i32, w: i32, h: i32, src: Hdc, sx: i32, sy: i32, rop: u32) -> i32;
    fn CreateDIBSection(
        dc: Hdc, bmi: *const BitmapInfoHeader, usage: u32, bits: *mut *mut c_void, sec: *mut c_void, off: u32,
    ) -> *mut c_void;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn GetLocalTime(t: *mut SystemTime);
    fn GlobalAlloc(flags: u32, n: usize) -> *mut c_void;
    fn GlobalLock(h: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(h: *mut c_void) -> i32;
    fn GlobalFree(h: *mut c_void) -> *mut c_void;
}

#[link(name = "shell32")]
extern "system" {
    fn DragAcceptFiles(h: Hwnd, accept: i32);
    fn DragQueryFileW(drop: *mut c_void, i: u32, buf: *mut u16, n: u32) -> u32;
    fn DragFinish(drop: *mut c_void);
    fn ShellExecuteW(h: Hwnd, op: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> isize;
}

#[link(name = "comctl32")]
extern "system" {
    fn InitCommonControls();
}

const WM_DESTROY: u32 = 0x0002;
const WM_MOVE: u32 = 0x0003;
const WM_PAINT: u32 = 0x000F;
const WM_CLOSE: u32 = 0x0010;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_NCHITTEST: u32 = 0x0084;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_TIMER: u32 = 0x0113;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_DROPFILES: u32 = 0x0233;
const WM_DPICHANGED: u32 = 0x02E0;
const WM_SIZE: u32 = 0x0005;
const WM_APP_REFRESH: u32 = 0x8001;
const WS_POPUP: u32 = 0x8000_0000;
const WS_CLIPCHILDREN: u32 = 0x0200_0000;
const WS_MINIMIZEBOX: u32 = 0x0002_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const WS_EX_ACCEPTFILES: u32 = 0x0000_0010;
const WS_EX_TOPMOST: u32 = 0x0000_0008;
const WS_EX_LAYERED: u32 = 0x0008_0000;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
const WS_EX_APPWINDOW: u32 = 0x0004_0000;
const CS_DROPSHADOW: u32 = 0x0002_0000;
const HTCLIENT: isize = 1;
const HTCAPTION: isize = 2;
const IDC_ARROW: usize = 32512;
const SW_SHOW: i32 = 5;
const SW_MINIMIZE: i32 = 6;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
const HWND_TOPMOST: isize = -1;
const HWND_NOTOPMOST: isize = -2;
const TME_LEAVE: u32 = 0x0002;
const DT_CENTER: u32 = 0x01;
const DT_VCENTER: u32 = 0x04;
const DT_SINGLELINE: u32 = 0x20;
const DT_END_ELLIPSIS: u32 = 0x8000;
const TRANSPARENT: i32 = 1;
const NULL_BRUSH: i32 = 5;
const NULL_PEN: i32 = 8;
const SRCCOPY: u32 = 0x00CC_0020;
const CAPTUREBLT: u32 = 0x4000_0000;
const CF_DIB: u32 = 8;
const TPM_RETURNCMD: u32 = 0x0100;
const MF_STRING: u32 = 0;
const MF_CHECKED: u32 = 0x8;
const MF_SEPARATOR: u32 = 0x800;
const TTM_ADDTOOLW: u32 = 0x0432;
const TTF_SUBCLASS: u32 = 0x10;
const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: isize = -4;

// ---------------------------------------------------------------- theme + layout

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | ((g as u32) << 8) | ((b as u32) << 16)
}
// Sarvadrishti dark tokens (Control Center jaise): navy panel, blue accent.
const C_PANEL: u32 = rgb(0x0f, 0x16, 0x1f);
const C_LINE: u32 = rgb(0x1f, 0x2c, 0x3d);
const C_HOVER: u32 = rgb(0x10, 0x26, 0x3d);
const C_PRESS: u32 = rgb(0x1b, 0x3a, 0x5c);
const C_ICON: u32 = rgb(0xe6, 0xed, 0xf8);
const C_DIM: u32 = rgb(0x5f, 0x73, 0x91);
const C_ACCENT: u32 = rgb(0x3d, 0x9b, 0xff);
const C_SPLASH: u32 = rgb(0x0b, 0x10, 0x17);
/// Brand mark (taskbar icon + start-up screen).
const MARK_PNG: &[u8] = include_bytes!("../brand/mark-128.png");
const C_BLACK: u32 = rgb(0, 0, 0);

/// Logical (96-dpi) sizes. Phone mode: window = screen, koi bezel/status bar nahi.
const BEZEL: i32 = 0;
const STATUS_H: i32 = 0;
const CORNER: i32 = 30;
const TB_W: i32 = 48;
const TB_GAP: i32 = 12;
const BTN: i32 = 38;
const GRIP_H: i32 = 22;
/// Pill fade: ms jitna cursor bahar rahe phir hide.
const HIDE_DELAY_MS: u128 = 900;
const TOAST_H: i32 = 34;

const ZOOMS: [f32; 6] = [0.4, 0.5, 0.6, 0.75, 0.9, 1.0];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Grip,
    Minimize,
    Close,
    Power,
    VolUp,
    VolDown,
    Screenshot,
    Zoom,
    Back,
    Home,
    Recents,
    Install,
    More,
}

/// (action, MDL2 glyph, tooltip). `None` = separator.
const TOOLS: [Option<(Action, u16, &str)>; 13] = [
    Some((Action::Power, 0xE7E8, "Power (End)")),
    Some((Action::VolUp, 0xE995, "Volume up (PgUp)")),
    Some((Action::VolDown, 0xE993, "Volume down (PgDn)")),
    None,
    Some((Action::Screenshot, 0xE722, "Screenshot")),
    Some((Action::Zoom, 0xE71E, "Zoom (cycle size)")),
    None,
    Some((Action::Back, 0xE72B, "Back (Esc)")),
    Some((Action::Home, 0xE80F, "Home (Home)")),
    Some((Action::Recents, 0xE7C4, "Recents (F2)")),
    None,
    Some((Action::Install, 0xE896, "Install APK (or drop an .apk on the screen)")),
    Some((Action::More, 0xE712, "More")),
];

/// Pill button rects (physical px, pill client space): grip, tools, phir minimize + close.
fn toolbar_layout(dpi: f32) -> (Vec<(Action, Rect)>, i32) {
    let s = |v: i32| (v as f32 * dpi).round() as i32;
    let mut out = Vec::new();
    out.push((Action::Grip, Rect::new(0, 0, s(TB_W), s(GRIP_H))));
    let mut y = s(GRIP_H);
    let x = (s(TB_W) - s(BTN)) / 2;
    for t in TOOLS.iter() {
        match t {
            Some((a, _, _)) => {
                out.push((*a, Rect::new(x, y, s(BTN), s(BTN))));
                y += s(BTN) + s(2);
            }
            None => y += s(9),
        }
    }
    y += s(7);
    for a in [Action::Minimize, Action::Close] {
        out.push((a, Rect::new(x, y, s(BTN), s(BTN))));
        y += s(BTN) + s(2);
    }
    (out, y + s(6))
}

/// Device window geometry for a zoom + dpi: (window w, h, screen rect).
pub fn device_layout(fb: (u32, u32), zoom: f32, dpi: f32) -> (i32, i32, Rect) {
    let s = |v: i32| (v as f32 * dpi).round() as i32;
    let sw = (fb.0 as f32 * zoom * dpi).round() as i32;
    let sh = (fb.1 as f32 * zoom * dpi).round() as i32;
    let screen = Rect::new(s(BEZEL), s(BEZEL), sw, sh);
    (sw + 2 * s(BEZEL), sh + s(BEZEL) + s(STATUS_H), screen)
}

/// Sabse bada zoom (<= requested) jisme device window work area ki 92% height me fit ho.
pub fn fit_zoom_idx(fb: (u32, u32), requested: f32, dpi: f32, work_h: i32) -> usize {
    let mut best = 0;
    for (i, z) in ZOOMS.iter().enumerate() {
        if *z > requested + 1e-3 {
            break;
        }
        let (_, h, _) = device_layout(fb, *z, dpi);
        if h as f32 <= work_h as f32 * 0.92 {
            best = i;
        }
    }
    best
}

/// Host key -> Linux keycode (`Esc` Back, `Home` Home, `F2` Recents, `End` Power, `PgUp/PgDn` volume).
pub fn map_vk(vk: usize) -> Option<u16> {
    use sarvadrishti_virtio::virtio_input::*;
    Some(match vk {
        0x1B => KEY_BACK,
        0x24 => KEY_HOMEPAGE,
        0x71 => KEY_APPSELECT,
        0x23 => KEY_POWER,
        0x21 => KEY_VOLUMEUP,
        0x22 => KEY_VOLUMEDOWN,
        _ => return None,
    })
}

/// Screen-area pixel -> framebuffer pixel.
pub fn to_fb(cx: i32, cy: i32, screen: (i32, i32), fb: (u32, u32)) -> (i32, i32) {
    let x = (cx.clamp(0, screen.0 - 1) as i64 * fb.0 as i64 / screen.0 as i64) as i32;
    let y = (cy.clamp(0, screen.1 - 1) as i64 * fb.1 as i64 / screen.1 as i64) as i32;
    (x, y)
}

fn action_key(a: Action) -> Option<u16> {
    use sarvadrishti_virtio::virtio_input::*;
    Some(match a {
        Action::Power => KEY_POWER,
        Action::VolUp => KEY_VOLUMEUP,
        Action::VolDown => KEY_VOLUMEDOWN,
        Action::Back => KEY_BACK,
        Action::Home => KEY_HOMEPAGE,
        Action::Recents => KEY_APPSELECT,
        _ => return None,
    })
}

// ---------------------------------------------------------------- state

struct State {
    tx: Sender<UiEvent>,
    cfg_fb: (u32, u32),
    setup: Option<SetupWindowFn>,
    adb: Option<(PathBuf, u16)>,
    shared: Arc<UiShared>,
    dev: Hwnd,
    tb: Hwnd,
    dpi: f32,
    zoom_idx: usize,
    screen: Rect,
    down: bool,
    hover: Option<Action>,
    pressed: Option<Action>,
    topmost: bool,
    /// Transient message (from install thread etc.).
    note: Arc<Mutex<Option<String>>>,
    font_ui: *mut c_void,
    font_icon: *mut c_void,
    /// Toast popup (boot status + notices), device ke bottom par.
    toast: Hwnd,
    toast_text: String,
    /// Boot overlay ki clock: kab dikha, aur Android ready hone ka waqt (same clock).
    splash_since: std::time::Instant,
    splash_ready_ms: Option<u64>,
    /// Pill fade: current alpha (0 = hidden) + last time cursor device/pill par tha.
    pill_alpha: u8,
    last_hover: std::time::Instant,
    /// Grip drag: cursor se device window ke top-left ka offset.
    drag: Option<(i32, i32)>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

fn send(ev: UiEvent) {
    with_state(|st| {
        let _ = st.tx.send(ev);
    });
}

fn lparam_xy(l: isize) -> (i32, i32) {
    ((l & 0xFFFF) as i16 as i32, ((l >> 16) & 0xFFFF) as i16 as i32)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Toast text: transient note > boot phase > (running) kuch nahi.
fn toast_text(st: &State) -> String {
    if let Some(n) = st.note.lock().ok().and_then(|n| n.clone()) {
        return n;
    }
    // Boot overlay tab tak jab tak Android ready (+ burst) ya MAX_SHOW_MS na ho. "Starting" prefix se
    // `is_splash` pehchanta hai; asli stage text draw_splash khud `stage_label` se chunta hai.
    let ms = st.splash_since.elapsed().as_millis() as u64;
    if crate::splash::visible(ms, st.splash_ready_ms) {
        "Starting".into()
    } else {
        String::new()
    }
}

/// Har tick: Android ready hua to uska waqt note karo, aur overlay ko dobara paint karwao (animation).
fn splash_tick() {
    let Some((toast, shown)) = with_state(|st| {
        let ms = st.splash_since.elapsed().as_millis() as u64;
        if st.splash_ready_ms.is_none() && crate::record::android_ready() {
            st.splash_ready_ms = Some(ms);
        }
        (st.toast, st.toast_text.starts_with("Starting"))
    }) else {
        return;
    };
    if shown && !toast.is_null() {
        // SAFETY: own popup.
        unsafe {
            InvalidateRect(toast, std::ptr::null(), 0);
        }
    }
}

/// "adb :5556 (1 connected)" — More menu me dikhta hai.
fn adb_label(st: &State) -> Option<String> {
    let (_, p) = st.adb.as_ref()?;
    Some(match st.shared.adb_clients.load(Ordering::Relaxed) {
        0 => format!("adb 127.0.0.1:{p}"),
        n => format!("adb 127.0.0.1:{p}  ({n} connected)"),
    })
}

// ---------------------------------------------------------------- painting

unsafe fn fill(dc: Hdc, r: Rect, color: u32) {
    let b = CreateSolidBrush(color);
    FillRect(dc, &r, b);
    DeleteObject(b);
}

unsafe fn round_fill(dc: Hdc, r: Rect, radius: i32, color: u32, edge: Option<u32>) {
    let b = CreateSolidBrush(color);
    let p = match edge {
        Some(c) => CreatePen(0, 1, c),
        None => GetStockObject(NULL_PEN),
    };
    let ob = SelectObject(dc, b);
    let op = SelectObject(dc, p);
    RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
    SelectObject(dc, ob);
    SelectObject(dc, op);
    DeleteObject(b);
    if edge.is_some() {
        DeleteObject(p);
    }
}

/// DrawTextW ke liye UTF-16 text. Khaali string par `None`: khaali `Vec` ka pointer dangling
/// (`0x2`) hota hai, aur DrawTextW count 0 hone par bhi pehla char padhta hai — isi se window
/// banate waqt `0xC0000005 read at 0x2` (callback me `0xC000041D`) crash hota tha.
fn draw_text_utf16(s: &str) -> Option<Vec<u16>> {
    (!s.is_empty()).then(|| s.encode_utf16().collect())
}

/// Safe DrawTextW: khaali text par kuch nahi karta (0 lautata hai).
unsafe fn draw_text(dc: Hdc, s: &str, r: &mut Rect, flags: u32) -> i32 {
    match draw_text_utf16(s) {
        Some(w) => DrawTextW(dc, w.as_ptr(), w.len() as i32, r, flags),
        None => 0,
    }
}

unsafe fn text(dc: Hdc, s: &str, mut r: Rect, color: u32, font: *mut c_void, flags: u32) {
    let of = SelectObject(dc, font);
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, color);
    draw_text(dc, s, &mut r, flags);
    SelectObject(dc, of);
}

/// Double-buffered paint helper.
unsafe fn paint_buffered(h: Hwnd, f: impl FnOnce(Hdc, Rect)) {
    let mut ps: PaintStruct = std::mem::zeroed();
    let dc = BeginPaint(h, &mut ps);
    let mut rc = Rect::default();
    GetClientRect(h, &mut rc);
    let mem = CreateCompatibleDC(dc);
    let bmp = CreateCompatibleBitmap(dc, rc.w().max(1), rc.h().max(1));
    let ob = SelectObject(mem, bmp);
    f(mem, rc);
    BitBlt(dc, 0, 0, rc.w(), rc.h(), mem, 0, 0, SRCCOPY);
    SelectObject(mem, ob);
    DeleteObject(bmp);
    DeleteDC(mem);
    EndPaint(h, &ps);
}

/// Embedded PNG se HICON (`size` px). Vista+ icon resource PNG bytes seedha leta hai.
fn brand_icon(size: i32) -> *mut c_void {
    // SAFETY: bytes 'static hain aur call ke baad Windows apni copy rakhta hai.
    unsafe { CreateIconFromResourceEx(MARK_PNG.as_ptr(), MARK_PNG.len() as u32, 1, 0x0003_0000, size, size, 0) }
}

fn paint_device(h: Hwnd) {
    // Poora window = screen; gfxstream child upar draw karta hai.
    // SAFETY: GDI drawing into our own window during WM_PAINT.
    unsafe {
        paint_buffered(h, |dc, rc| fill(dc, rc, C_SPLASH));
    }
}

/// Boot ke dauran status bubble poore phone ko dhakta hai (splash). Boot phase ke text "Starting" se
/// shuru hote hain; install/screenshot jaise notes chhote bubble me hi rehte hain.
fn is_splash(msg: &str) -> bool {
    msg.starts_with("Starting")
}

/// Sarvadrishti start-up screen. gfxstream ka khaali child window parent ki painting dhak/paar kar
/// deta tha (desktop dikhta tha), isliye yeh alag top-level overlay par banta hai.
unsafe fn draw_splash(dc: Hdc, rc: Rect, dpi: f32, ms: u64, ready_ms: Option<u64>, phase: u8) {
    let s = |v: i32| (v as f32 * dpi).round() as i32;
    fill(dc, rc, C_SPLASH);
    let (cx, cy) = (rc.w() / 2, rc.h() / 2 - s(40));
    let f = crate::splash::frame(ms, ready_ms);
    // Rings/arcs/dots GDI+ se (anti-aliased); GDI+ na mile to sirf logo + text dikhte hain.
    if let Some(cv) = crate::gdip::Canvas::from_hdc(dc) {
        let accent = |a: u8| crate::gdip::argb(a, 0x3d, 0x9b, 0xff);
        let (fx, fy) = (cx as f32, cy as f32);
        for (r, a) in &f.rings {
            cv.ring(fx, fy, r * dpi, accent(*a), dpi);
        }
        if let Some((r, a)) = f.pulse {
            cv.ring(fx, fy, r * dpi, accent(a), 2.0 * dpi);
        }
        for a in &f.arcs {
            cv.arc(fx, fy, a.radius * dpi, a.start_deg, a.sweep_deg, accent(a.alpha), a.width * dpi);
        }
        for (dx, dy, a) in &f.dots {
            cv.dot(fx + dx * dpi, fy + dy * dpi, 2.5 * dpi, crate::gdip::argb(*a, 0xe6, 0xed, 0xf8));
        }
    }
    let size = (72.0 * f.mark_scale * dpi).round() as i32;
    let mark = brand_icon(size);
    if !mark.is_null() {
        DrawIconEx(dc, cx - size / 2, cy - size / 2, mark, size, size, 0, std::ptr::null_mut(), 3);
        DestroyIcon(mark);
    }
    let font = |px: f32, weight: i32, face: &str| {
        CreateFontW(-(px * dpi) as i32, 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, wide(face).as_ptr())
    };
    let (big, small) = (font(30.0, 700, "Nirmala UI"), font(13.0, 400, "Segoe UI"));
    let line = |top: i32, height: i32| Rect { left: rc.left, right: rc.right, top, bottom: top + height };
    let flags = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
    text(dc, "सर्वदृष्टि", line(cy + s(150), s(48)), C_ICON, big, flags);
    text(dc, crate::splash::stage_label(phase, ready_ms.is_some()), line(cy + s(206), s(24)), C_DIM, small, flags);
    DeleteObject(big);
    DeleteObject(small);
}

fn paint_toast(h: Hwnd) {
    let Some((msg, dpi, font, ms, ready_ms, phase)) = with_state(|st| {
        (st.toast_text.clone(), st.dpi, st.font_ui, st.splash_since.elapsed().as_millis() as u64, st.splash_ready_ms, st.shared.phase.load(Ordering::Relaxed))
    }) else {
        return;
    };
    let s = |v: i32| (v as f32 * dpi).round() as i32;
    // SAFETY: GDI drawing into our own window during WM_PAINT.
    unsafe {
        paint_buffered(h, |dc, rc| {
            if is_splash(&msg) {
                draw_splash(dc, rc, dpi, ms, ready_ms, phase);
                return;
            }
            fill(dc, rc, C_BLACK);
            round_fill(dc, rc, rc.h(), C_PANEL, Some(C_LINE));
            let tr = Rect { left: rc.left + s(14), right: rc.right - s(14), ..rc };
            text(dc, &msg, tr, C_ICON, font, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        });
    }
}

fn paint_toolbar(h: Hwnd) {
    let Some((dpi, hover, pressed, font_icon, install_ok)) =
        with_state(|st| (st.dpi, st.hover, st.pressed, st.font_icon, st.adb.is_some()))
    else {
        return;
    };
    let s = |v: i32| (v as f32 * dpi).round() as i32;
    let (btns, _) = toolbar_layout(dpi);
    // SAFETY: GDI drawing into our own window during WM_PAINT.
    unsafe {
        paint_buffered(h, |dc, rc| {
            fill(dc, rc, C_BLACK);
            round_fill(dc, rc, s(TB_W), C_PANEL, Some(C_LINE));
            for (a, r) in &btns {
                if *a == Action::Grip {
                    // Drag handle: 2x3 dots.
                    let b = CreateSolidBrush(C_DIM);
                    let ob = SelectObject(dc, b);
                    let op = SelectObject(dc, GetStockObject(NULL_PEN));
                    let (cx, cy, d, g) = (r.left + r.w() / 2, r.top + r.h() / 2 + s(2), s(3), s(5));
                    for col in [-1, 1] {
                        for row in [-1, 0, 1] {
                            let (x, y) = (cx + col * g / 2, cy + row * g);
                            Ellipse(dc, x - d / 2, y - d / 2, x + d / 2 + 1, y + d / 2 + 1);
                        }
                    }
                    SelectObject(dc, ob);
                    SelectObject(dc, op);
                    DeleteObject(b);
                    continue;
                }
                let glyph = match a {
                    Action::Minimize => 0xE921,
                    Action::Close => 0xE8BB,
                    _ => TOOLS.iter().flatten().find(|t| t.0 == *a).map(|t| t.1).unwrap_or(0x20),
                };
                let enabled = *a != Action::Install || install_ok;
                if enabled && pressed == Some(*a) {
                    round_fill(dc, *r, r.w(), C_PRESS, None);
                } else if enabled && hover == Some(*a) {
                    let c = if *a == Action::Close { rgb(0xc4, 0x2b, 0x1c) } else { C_HOVER };
                    round_fill(dc, *r, r.w(), c, None);
                }
                let g = String::from_utf16_lossy(&[glyph]);
                let col = if !enabled {
                    C_DIM
                } else if hover == Some(*a) && *a != Action::Close {
                    C_ACCENT
                } else {
                    C_ICON
                };
                text(dc, &g, *r, col, font_icon, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
        });
    }
}

// ---------------------------------------------------------------- geometry ops

fn dpi_of(h: Hwnd) -> f32 {
    // SAFETY: valid hwnd.
    let d = unsafe { GetDpiForWindow(h) };
    if d == 0 { 1.0 } else { d as f32 / 96.0 }
}

unsafe fn make_fonts(dpi: f32) -> (*mut c_void, *mut c_void) {
    let ui = CreateFontW(-(12.5 * dpi) as i32, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide("Segoe UI").as_ptr());
    let icon = CreateFontW(-(16.0 * dpi) as i32, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide("Segoe MDL2 Assets").as_ptr());
    (ui, icon)
}

/// Device + toolbar ko current zoom/dpi par size karo, gfxstream subwindow update karo.
fn relayout(keep_pos: bool) {
    let Some((dev, tb, fb, zoom, dpi, setup)) =
        with_state(|st| (st.dev, st.tb, st.cfg_fb, ZOOMS[st.zoom_idx], st.dpi, st.setup))
    else {
        return;
    };
    let (w, h, screen) = device_layout(fb, zoom, dpi);
    with_state(|st| st.screen = screen);
    let s = |v: i32| (v as f32 * dpi).round() as i32;
    // SAFETY: our own windows.
    unsafe {
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | if keep_pos { SWP_NOMOVE } else { 0 };
        SetWindowPos(dev, std::ptr::null_mut(), 0, 0, w, h, flags | SWP_NOMOVE);
        SetWindowRgn(dev, CreateRoundRectRgn(0, 0, w + 1, h + 1, s(CORNER), s(CORNER)), 1);
        let (_, tb_h) = toolbar_layout(dpi);
        SetWindowPos(tb, std::ptr::null_mut(), 0, 0, s(TB_W), tb_h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE);
        SetWindowRgn(tb, CreateRoundRectRgn(0, 0, s(TB_W) + 1, tb_h + 1, s(TB_W), s(TB_W)), 1);
        if let Some(f) = setup {
            // fb_width/fb_height = draw size (emulator zoom); window ke barabar = poora display fit.
            f(dev, screen.left, screen.top, screen.w(), screen.h(), screen.w(), screen.h());
        }
        InvalidateRect(dev, std::ptr::null(), 0);
        InvalidateRect(tb, std::ptr::null(), 0);
    }
    follow();
}

/// Pill: device ke right me vertically centered. Toast: device ke bottom-center par.
fn follow() {
    let Some((dev, tb, toast, dpi, msg, font)) =
        with_state(|st| (st.dev, st.tb, st.toast, st.dpi, st.toast_text.clone(), st.font_ui))
    else {
        return;
    };
    let s = |v: i32| (v as f32 * dpi).round() as i32;
    let mut r = Rect::default();
    let mut t = Rect::default();
    // SAFETY: our own windows.
    unsafe {
        GetWindowRect(dev, &mut r);
        GetWindowRect(tb, &mut t);
        SetWindowPos(
            tb,
            std::ptr::null_mut(),
            r.right + s(TB_GAP),
            r.top + (r.h() - t.h()) / 2,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if !toast.is_null() && is_splash(&msg) {
            SetWindowPos(toast, std::ptr::null_mut(), r.left, r.top, r.w(), r.h(), SWP_NOZORDER | SWP_NOACTIVATE);
            SetWindowRgn(toast, CreateRoundRectRgn(0, 0, r.w() + 1, r.h() + 1, s(CORNER), s(CORNER)), 1);
        } else if !toast.is_null() {
            // Text width ke hisaab se toast size.
            let dc = GetDC(toast);
            let of = SelectObject(dc, font);
            let mut m = Rect::default();
            draw_text(dc, &msg, &mut m, 0x400 /* DT_CALCRECT */ | DT_SINGLELINE);
            SelectObject(dc, of);
            ReleaseDC(toast, dc);
            let w = (m.w() + s(32)).min(r.w() - s(24)).max(s(80));
            let h = s(TOAST_H);
            SetWindowPos(toast, std::ptr::null_mut(), r.left + (r.w() - w) / 2, r.bottom - h - s(28), w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            SetWindowRgn(toast, CreateRoundRectRgn(0, 0, w + 1, h + 1, h, h), 1);
        }
    }
}

/// Toast ka text VMM state/notes se update karo; khali = hide.
fn refresh_toast() {
    let Some((toast, text, changed)) = with_state(|st| {
        let t = toast_text(st);
        let changed = t != st.toast_text;
        st.toast_text = t.clone();
        (st.toast, t, changed)
    }) else {
        return;
    };
    if toast.is_null() || !changed {
        return;
    }
    // Overlay hatne ka waqt run log me (boot_completed / launcher_ready se milane ke liye).
    if text.is_empty() {
        if let Some(r) = crate::record::current() {
            r.event("milestone", "boot_overlay_hidden", &[]);
        }
    }
    follow();
    // SAFETY: own popup.
    unsafe {
        ShowWindow(toast, if text.is_empty() { 0 /* SW_HIDE */ } else { 8 /* SW_SHOWNA */ });
        InvalidateRect(toast, std::ptr::null(), 0);
    }
}

/// Hover tracking + pill fade (50 ms timer). Cursor device ya pill par -> fade in; bahar
/// `HIDE_DELAY_MS` ke baad fade out. Drag/press ke dauraan pill visible rehta hai.
fn pill_tick() {
    let Some((dev, tb, alpha, last, busy)) = with_state(|st| {
        (st.dev, st.tb, st.pill_alpha, st.last_hover, st.drag.is_some() || st.pressed.is_some())
    }) else {
        return;
    };
    let mut p = [0i32; 2];
    let (mut dr, mut tr) = (Rect::default(), Rect::default());
    // SAFETY: plain Win32 queries on our own windows.
    let inside = unsafe {
        GetCursorPos(&mut p);
        GetWindowRect(dev, &mut dr);
        GetWindowRect(tb, &mut tr);
        // Device + pill + beech ka gap ek hover zone hai.
        let zone = Rect { left: dr.left, top: dr.top.min(tr.top), right: tr.right, bottom: dr.bottom.max(tr.bottom) };
        IsIconic(dev) == 0 && zone.contains(p[0], p[1])
    };
    let now = std::time::Instant::now();
    if inside || busy {
        with_state(|st| st.last_hover = now);
    }
    let want: u8 = if inside || busy || now.duration_since(last).as_millis() < HIDE_DELAY_MS { 240 } else { 0 };
    if want == alpha {
        return;
    }
    let next = if want > alpha { alpha.saturating_add(60).min(want) } else { alpha.saturating_sub(40) };
    with_state(|st| st.pill_alpha = next);
    // SAFETY: layered popup we own.
    unsafe {
        if alpha == 0 && next > 0 {
            ShowWindow(tb, 8 /* SW_SHOWNA */);
        }
        SetLayeredWindowAttributes(tb, 0, next, 0x2 /* LWA_ALPHA */);
        if next == 0 {
            ShowWindow(tb, 0 /* SW_HIDE */);
            with_state(|st| st.hover = None);
        }
    }
}

fn set_note(msg: Option<String>) {
    with_state(|st| {
        if let Ok(mut n) = st.note.lock() {
            *n = msg;
        }
    });
    refresh_toast();
}

// ---------------------------------------------------------------- actions

fn local_stamp() -> String {
    let mut t: SystemTime = unsafe { std::mem::zeroed() };
    // SAFETY: out-param.
    unsafe { GetLocalTime(&mut t) };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.year, t.month, t.day, t.hour, t.minute, t.second)
}

fn screenshot_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Pictures")
        .join("sarvadrishti")
}

/// Screen area ka on-screen capture (window ke current size par).
fn take_screenshot() {
    let Some((dev, screen)) = with_state(|st| (st.dev, st.screen)) else {
        return;
    };
    let mut p = [screen.left, screen.top];
    let (w, h) = (screen.w(), screen.h());
    // SAFETY: GDI capture of our on-screen rect into a DIB we own; clipboard handle ownership
    // passes to the system on SetClipboardData success, freed by us on failure.
    let result = unsafe {
        ClientToScreen(dev, &mut p);
        let sdc = GetDC(std::ptr::null_mut());
        let mem = CreateCompatibleDC(sdc);
        let bmi = BitmapInfoHeader {
            size: std::mem::size_of::<BitmapInfoHeader>() as u32,
            width: w,
            height: -h,
            planes: 1,
            bit_count: 32,
            compression: 0,
            size_image: 0,
            x_ppm: 0,
            y_ppm: 0,
            clr_used: 0,
            clr_important: 0,
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(sdc, &bmi, 0, &mut bits, std::ptr::null_mut(), 0);
        let ob = SelectObject(mem, dib);
        BitBlt(mem, 0, 0, w, h, sdc, p[0], p[1], SRCCOPY | CAPTUREBLT);
        let n = (w * h * 4) as usize;
        let bgra = std::slice::from_raw_parts(bits as *const u8, n).to_vec();
        SelectObject(mem, ob);
        DeleteObject(dib);
        DeleteDC(mem);
        ReleaseDC(std::ptr::null_mut(), sdc);

        // Clipboard: CF_DIB bottom-up.
        if OpenClipboard(dev) != 0 {
            EmptyClipboard();
            let hdr = std::mem::size_of::<BitmapInfoHeader>();
            let hmem = GlobalAlloc(0x0002, hdr + n);
            if !hmem.is_null() {
                let dst = GlobalLock(hmem) as *mut u8;
                let up = BitmapInfoHeader { height: h, ..bmi };
                std::ptr::copy_nonoverlapping(&up as *const _ as *const u8, dst, hdr);
                let stride = (w * 4) as usize;
                for row in 0..h as usize {
                    let src = &bgra[(h as usize - 1 - row) * stride..][..stride];
                    std::ptr::copy_nonoverlapping(src.as_ptr(), dst.add(hdr + row * stride), stride);
                }
                GlobalUnlock(hmem);
                if SetClipboardData(CF_DIB, hmem).is_null() {
                    GlobalFree(hmem);
                }
            }
            CloseClipboard();
        }
        let mut rgba = bgra;
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
            px[3] = 0xFF;
        }
        let dir = screenshot_dir();
        std::fs::create_dir_all(&dir)
            .map_err(|e| e.to_string())
            .and_then(|_| {
                let path = dir.join(format!("sarvadrishti-{}.png", local_stamp()));
                crate::write_screenshot(&path, w as u32, h as u32, &rgba).map(|_| path)
            })
    };
    set_note(Some(match result {
        Ok(p) => format!("Screenshot saved + copied: {}", p.file_name().unwrap_or_default().to_string_lossy()),
        Err(e) => format!("Screenshot failed: {e}"),
    }));
    clear_note_later();
}

fn clear_note_later() {
    let Some((note, dev)) = with_state(|st| (st.note.clone(), st.dev as usize)) else {
        return;
    };
    let snapshot = note.lock().ok().and_then(|n| n.clone());
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(4));
        if let Ok(mut n) = note.lock() {
            if *n == snapshot {
                *n = None;
            }
        }
        // SAFETY: PostMessage to a possibly-destroyed window is harmless.
        unsafe { PostMessageW(dev as Hwnd, WM_APP_REFRESH, 0, 0) };
    });
}

/// `adb connect` + `adb install -r` background thread par; result status strip me.
/// `adb install` ke output se asli wajah nikalo. adb "Performing Streamed Install" stdout par
/// likhta hai aur asli error (`Failure [INSTALL_...]`) stderr par; pehle hum aakhri line dikhate
/// the jo hamesha progress line hoti thi. Ab: `Failure [...]` code, warna error/failed wali line,
/// warna stderr ki aakhri line.
fn adb_install_error(stdout: &str, stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().chain(stdout.lines()).map(str::trim).filter(|l| !l.is_empty()).collect();
    if let Some(l) = lines.iter().find(|l| l.contains("Failure [")) {
        let code = &l[l.find("Failure [").unwrap_or(0)..];
        return code.to_string();
    }
    let lower = |l: &&&str| l.to_ascii_lowercase();
    if let Some(l) = lines.iter().find(|l| {
        let s = lower(l);
        (s.contains("error") || s.contains("failed") || s.contains("failure")) && !s.contains("performing streamed install")
    }) {
        return l.to_string();
    }
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("unknown error (adb gave no reason)")
        .to_string()
}

fn install_apk(path: PathBuf) {
    let Some((adb, note, dev)) = with_state(|st| (st.adb.clone(), st.note.clone(), st.dev as usize)) else {
        return;
    };
    let Some((adb, port)) = adb else {
        set_note(Some("Install needs --adb-port and the SDK's adb".into()));
        clear_note_later();
        return;
    };
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("apk")) {
        set_note(Some(format!("Not an APK: {}", path.display())));
        clear_note_later();
        return;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
    set_note(Some(format!("Installing {name}…")));
    std::thread::spawn(move || {
        let serial = format!("127.0.0.1:{port}");
        let _ = std::process::Command::new(&adb).args(["connect", &serial]).output();
        let out = std::process::Command::new(&adb).args(["-s", &serial, "install", "-r"]).arg(&path).output();
        let msg = match out {
            Ok(o) if o.status.success() => format!("Installed {name}"),
            Ok(o) => format!(
                "Install failed: {}",
                adb_install_error(&String::from_utf8_lossy(&o.stdout), &String::from_utf8_lossy(&o.stderr))
            ),
            Err(e) => format!("Install failed: {e}"),
        };
        if let Ok(mut n) = note.lock() {
            *n = Some(msg);
        }
        // SAFETY: see clear_note_later.
        unsafe { PostMessageW(dev as Hwnd, WM_APP_REFRESH, 1, 0) };
    });
}

fn pick_and_install() {
    // Minimal picker: open the Downloads folder hint; drag-drop is the main path.
    let Some(dev) = with_state(|st| st.dev) else {
        return;
    };
    let msg = wide("Drag an .apk file from Explorer onto the device screen to install it.");
    let cap = wide("Install APK");
    // SAFETY: modal info box on our window.
    unsafe { MessageBoxW(dev, msg.as_ptr(), cap.as_ptr(), 0x40) };
}

fn more_menu(tb: Hwnd, at: Rect) {
    let Some((topmost, adb)) = with_state(|st| (st.topmost, adb_label(st))) else {
        return;
    };
    // SAFETY: popup menu owned by our toolbar window.
    let cmd = unsafe {
        let m = CreatePopupMenu();
        AppendMenuW(m, MF_STRING | if topmost { MF_CHECKED } else { 0 }, 1, wide("Always on top").as_ptr());
        AppendMenuW(m, MF_STRING, 2, wide("Open screenshots folder").as_ptr());
        AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(m, MF_STRING, 3, wide("Keyboard shortcuts").as_ptr());
        if let Some(a) = adb {
            AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(m, MF_STRING | 0x1 /* MF_GRAYED */, 0, wide(&a).as_ptr());
        }
        let mut p = [at.right, at.top];
        ClientToScreen(tb, &mut p);
        SetForegroundWindow(tb);
        let c = TrackPopupMenu(m, TPM_RETURNCMD, p[0], p[1], 0, tb, std::ptr::null());
        DestroyMenu(m);
        c
    };
    match cmd {
        1 => {
            with_state(|st| {
                st.topmost = !st.topmost;
                let after = if st.topmost { HWND_TOPMOST } else { HWND_NOTOPMOST } as Hwnd;
                // SAFETY: own windows.
                unsafe {
                    SetWindowPos(st.dev, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                    SetWindowPos(st.tb, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
            });
        }
        2 => {
            let dir = screenshot_dir();
            let _ = std::fs::create_dir_all(&dir);
            let d = wide(&dir.to_string_lossy());
            // SAFETY: shell open of a folder path.
            unsafe { ShellExecuteW(std::ptr::null_mut(), wide("open").as_ptr(), d.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOW) };
        }
        3 => {
            let msg = wide(
                "Mouse: tap / drag = touch\n\nEsc  Back\nHome  Home\nF2  Recents\nEnd  Power\nPgUp / PgDn  Volume\nAlt+F4  Shut down Android\n\nHover the phone to show the controls.\nAlt + drag (or the pill's grip) moves the phone.\nDrop an .apk on the screen to install it.",
            );
            // SAFETY: modal info box.
            unsafe { MessageBoxW(tb, msg.as_ptr(), wide("sarvadrishti shortcuts").as_ptr(), 0x40) };
        }
        _ => {}
    }
}

fn run_action(a: Action, at: Rect) {
    match a {
        Action::Minimize => {
            with_state(|st| unsafe { ShowWindow(st.dev, SW_MINIMIZE) });
        }
        Action::Close => {
            with_state(|st| unsafe { PostMessageW(st.dev, WM_CLOSE, 0, 0) });
        }
        Action::Screenshot => take_screenshot(),
        Action::Zoom => {
            // Sirf wahi sizes jo current monitor ke work area me fit hon; phir smallest par wrap.
            with_state(|st| {
                let max_fit = fit_zoom_idx(st.cfg_fb, 1.0, st.dpi, work_area(st.dev).h());
                st.zoom_idx = if st.zoom_idx >= max_fit { 0 } else { st.zoom_idx + 1 };
            });
            relayout(true);
            let z = with_state(|st| ZOOMS[st.zoom_idx]).unwrap_or(1.0);
            set_note(Some(format!("Zoom {}%", (z * 100.0).round())));
            clear_note_later();
        }
        Action::Install => pick_and_install(),
        Action::More => {
            if let Some(tb) = with_state(|st| st.tb) {
                more_menu(tb, at);
            }
        }
        other => {
            if let Some(code) = action_key(other) {
                send(UiEvent::Key { code, pressed: true });
                send(UiEvent::Key { code, pressed: false });
            }
        }
    }
}

// ---------------------------------------------------------------- window procs

unsafe extern "system" fn disable_child(h: Hwnd, _: isize) -> i32 {
    // SAFETY: h EnumChildWindows ka diya hua valid HWND hai.
    unsafe {
        if IsWindowEnabled(h) != 0 {
            EnableWindow(h, 0);
        }
    }
    1
}

unsafe extern "system" fn device_proc(h: Hwnd, m: u32, w: usize, l: isize) -> isize {
    match m {
        WM_NCHITTEST => {
            // Poora window = touch screen. Alt dabaa ke drag = phone move.
            if GetKeyState(0x12 /* VK_MENU */) < 0 { HTCAPTION } else { HTCLIENT }
        }
        WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP => {
            let (cx, cy) = lparam_xy(l);
            let ev = with_state(|st| {
                let (x, y) = to_fb(cx - st.screen.left, cy - st.screen.top, (st.screen.w(), st.screen.h()), st.cfg_fb);
                match m {
                    WM_LBUTTONDOWN => {
                        st.down = true;
                        Some(UiEvent::TouchDown { x, y })
                    }
                    WM_MOUSEMOVE if st.down => Some(UiEvent::TouchMove { x, y }),
                    WM_LBUTTONUP if st.down => {
                        st.down = false;
                        Some(UiEvent::TouchUp)
                    }
                    _ => None,
                }
            })
            .flatten();
            if m == WM_LBUTTONDOWN {
                SetCapture(h);
            } else if m == WM_LBUTTONUP {
                ReleaseCapture();
            }
            if let Some(ev) = ev {
                send(ev);
            }
            0
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN => {
            let autorepeat = m != WM_KEYUP && (l >> 30) & 1 == 1;
            if let (Some(code), false) = (map_vk(w), autorepeat) {
                send(UiEvent::Key { code, pressed: m != WM_KEYUP });
                return 0;
            }
            DefWindowProcW(h, m, w, l)
        }
        WM_DROPFILES => {
            let drop = w as *mut c_void;
            let mut buf = [0u16; 1024];
            let n = DragQueryFileW(drop, 0, buf.as_mut_ptr(), buf.len() as u32) as usize;
            DragFinish(drop);
            if n > 0 {
                install_apk(PathBuf::from(String::from_utf16_lossy(&buf[..n])));
            }
            0
        }
        WM_MOVE => {
            follow();
            0
        }
        WM_SIZE => {
            // Minimize/restore: toolbar owner ke saath khud hide/show hota hai.
            if IsIconic(h) == 0 {
                follow();
            }
            DefWindowProcW(h, m, w, l)
        }
        WM_DPICHANGED => {
            let new_dpi = ((w & 0xFFFF) as f32) / 96.0;
            with_state(|st| {
                st.dpi = new_dpi;
                DeleteObject(st.font_ui);
                DeleteObject(st.font_icon);
                let (a, b) = make_fonts(new_dpi);
                st.font_ui = a;
                st.font_icon = b;
            });
            let r = &*(l as *const Rect);
            SetWindowPos(h, std::ptr::null_mut(), r.left, r.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            relayout(true);
            0
        }
        WM_TIMER => {
            static TICKS: AtomicU32 = AtomicU32::new(0);
            if TICKS.fetch_add(1, Ordering::Relaxed) % 5 == 0 {
                EnumChildWindows(h, disable_child, 0);
                refresh_toast();
            }
            splash_tick();
            pill_tick();
            0
        }
        WM_APP_REFRESH => {
            refresh_toast();
            if w == 1 {
                clear_note_later();
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint_device(h);
            0
        }
        WM_CLOSE => {
            // Pehli baar: graceful power-off (window khula rehta hai, VM ruke to process khatam).
            // Doosri baar: force stop.
            static CLOSES: AtomicU8 = AtomicU8::new(0);
            send(UiEvent::Closed);
            if CLOSES.fetch_add(1, Ordering::Relaxed) == 0 {
                set_note(Some("Shutting down Android… (close again to force)".into()));
            } else {
                DestroyWindow(h);
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(h, m, w, l),
    }
}

fn hit_button(x: i32, y: i32) -> Option<(Action, Rect)> {
    let dpi = with_state(|st| st.dpi)?;
    toolbar_layout(dpi).0.into_iter().find(|(_, r)| r.contains(x, y))
}

unsafe extern "system" fn toolbar_proc(h: Hwnd, m: u32, w: usize, l: isize) -> isize {
    match m {
        WM_NCHITTEST => HTCLIENT,
        WM_MOUSEMOVE => {
            // Grip drag: phone (device window) ko cursor ke saath le chalo; pill `follow` karta hai.
            if let Some((ox, oy)) = with_state(|st| st.drag).flatten() {
                let mut p = [0i32; 2];
                GetCursorPos(&mut p);
                if let Some(dev) = with_state(|st| st.dev) {
                    SetWindowPos(dev, std::ptr::null_mut(), p[0] - ox, p[1] - oy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
                return 0;
            }
            let (x, y) = lparam_xy(l);
            let hov = hit_button(x, y).map(|b| b.0).filter(|a| *a != Action::Grip);
            let changed = with_state(|st| {
                let c = st.hover != hov;
                st.hover = hov;
                c
            })
            .unwrap_or(false);
            let mut t = TrackMouseEventS {
                cb_size: std::mem::size_of::<TrackMouseEventS>() as u32,
                flags: TME_LEAVE,
                hwnd: h,
                hover_time: 0,
            };
            TrackMouseEvent(&mut t);
            if changed {
                InvalidateRect(h, std::ptr::null(), 0);
            }
            0
        }
        WM_MOUSELEAVE => {
            with_state(|st| {
                st.hover = None;
                if st.drag.is_none() {
                    st.pressed = None;
                }
            });
            InvalidateRect(h, std::ptr::null(), 0);
            0
        }
        WM_LBUTTONDOWN => {
            let (x, y) = lparam_xy(l);
            let hit = hit_button(x, y).map(|b| b.0);
            if hit == Some(Action::Grip) {
                let mut p = [0i32; 2];
                let mut r = Rect::default();
                GetCursorPos(&mut p);
                if let Some(dev) = with_state(|st| st.dev) {
                    GetWindowRect(dev, &mut r);
                }
                with_state(|st| st.drag = Some((p[0] - r.left, p[1] - r.top)));
                SetCapture(h);
                return 0;
            }
            with_state(|st| st.pressed = hit);
            SetCapture(h);
            InvalidateRect(h, std::ptr::null(), 0);
            0
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            if with_state(|st| st.drag.take()).flatten().is_some() {
                return 0;
            }
            let (x, y) = lparam_xy(l);
            let pressed = with_state(|st| st.pressed.take()).flatten();
            InvalidateRect(h, std::ptr::null(), 0);
            if let (Some(p), Some((a, r))) = (pressed, hit_button(x, y)) {
                if p == a {
                    run_action(a, r);
                }
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint_toolbar(h);
            0
        }
        WM_CLOSE => 0,
        _ => DefWindowProcW(h, m, w, l),
    }
}

unsafe extern "system" fn toast_proc(h: Hwnd, m: u32, w: usize, l: isize) -> isize {
    match m {
        WM_NCHITTEST => -1, // HTTRANSPARENT: clicks phone tak jaayen
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint_toast(h);
            0
        }
        _ => DefWindowProcW(h, m, w, l),
    }
}

unsafe fn add_tooltips(tb: Hwnd, inst: *mut c_void, dpi: f32, texts: &mut Vec<Vec<u16>>) {
    let tip = CreateWindowExW(
        WS_EX_TOPMOST,
        wide("tooltips_class32").as_ptr(),
        std::ptr::null(),
        WS_POPUP | 0x01 | 0x02,
        0,
        0,
        0,
        0,
        tb,
        std::ptr::null_mut(),
        inst,
        std::ptr::null_mut(),
    );
    if tip.is_null() {
        return;
    }
    for (i, (a, r)) in toolbar_layout(dpi).0.into_iter().enumerate() {
        let label = match a {
            Action::Grip => "Drag to move (or Alt + drag the phone)",
            Action::Minimize => "Minimize",
            Action::Close => "Close (stops the VM)",
            _ => TOOLS.iter().flatten().find(|t| t.0 == a).map(|t| t.2).unwrap_or(""),
        };
        texts.push(wide(label));
        let ti = ToolInfoW {
            cb_size: std::mem::size_of::<ToolInfoW>() as u32,
            flags: TTF_SUBCLASS,
            hwnd: tb,
            id: i + 1,
            rect: r,
            hinst: inst,
            text: texts.last().unwrap().as_ptr(),
            lparam: 0,
        };
        SendMessageW(tip, TTM_ADDTOOLW, 0, &ti as *const _ as isize);
    }
}

/// UI thread start karo. Windows ready hone ke baad (ya fail par) lautta hai.
/// Return: initial screen-area size (physical px).
pub fn spawn(cfg: UiConfig, tx: Sender<UiEvent>) -> Result<(i32, i32), String> {
    let zoom_idx = ZOOMS
        .iter()
        .enumerate()
        .min_by(|a, b| (a.1 - cfg.scale).abs().total_cmp(&(b.1 - cfg.scale).abs()))
        .map(|(i, _)| i)
        .unwrap_or(2);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(i32, i32), String>>();
    std::thread::Builder::new()
        .name("sarvadrishti-ui".into())
        .spawn(move || {
            // SAFETY: Win32 setup on this thread; all strings NUL-terminated and alive across calls.
            unsafe {
                SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                InitCommonControls();
                let inst = GetModuleHandleW(std::ptr::null());
                let cursor = LoadCursorW(std::ptr::null_mut(), IDC_ARROW as *const u16);
                let dev_class = wide("sarvadrishti_device");
                let tb_class = wide("sarvadrishti_toolbar");
                let toast_class = wide("sarvadrishti_toast");
                for (class, proc_, style) in [
                    (&dev_class, device_proc as WndProc, CS_DROPSHADOW),
                    (&tb_class, toolbar_proc as WndProc, CS_DROPSHADOW),
                    (&toast_class, toast_proc as WndProc, 0),
                ] {
                    let wc = WndClassExW {
                        cb_size: std::mem::size_of::<WndClassExW>() as u32,
                        style,
                        wnd_proc: proc_,
                        cls_extra: 0,
                        wnd_extra: 0,
                        instance: inst,
                        icon: brand_icon(32),
                        cursor,
                        background: GetStockObject(NULL_BRUSH),
                        menu_name: std::ptr::null(),
                        class_name: class.as_ptr(),
                        icon_sm: brand_icon(16),
                    };
                    RegisterClassExW(&wc);
                }
                let title = wide(&cfg.title);
                // Phone: frameless popup (koi title bar / – ▢ × nahi). Taskbar par title dikhta hai.
                let dev = CreateWindowExW(
                    WS_EX_ACCEPTFILES | WS_EX_APPWINDOW,
                    dev_class.as_ptr(),
                    title.as_ptr(),
                    WS_POPUP | WS_CLIPCHILDREN | WS_MINIMIZEBOX | WS_SYSMENU,
                    160,
                    60,
                    400,
                    700,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    inst,
                    std::ptr::null_mut(),
                );
                if dev.is_null() {
                    let _ = ready_tx.send(Err("CreateWindowExW(device) failed".into()));
                    return;
                }
                // Owned popups: phone ke saath minimize/z-order. Pill layered (fade), shuru me hidden.
                let tb = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
                    tb_class.as_ptr(),
                    std::ptr::null(),
                    WS_POPUP,
                    0,
                    0,
                    48,
                    500,
                    dev,
                    std::ptr::null_mut(),
                    inst,
                    std::ptr::null_mut(),
                );
                SetLayeredWindowAttributes(tb, 0, 0, 0x2 /* LWA_ALPHA */);
                let toast = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                    toast_class.as_ptr(),
                    std::ptr::null(),
                    WS_POPUP,
                    0,
                    0,
                    200,
                    34,
                    dev,
                    std::ptr::null_mut(),
                    inst,
                    std::ptr::null_mut(),
                );
                let dpi = dpi_of(dev);
                let work = work_area(dev);
                let zoom_idx = fit_zoom_idx(cfg.fb, ZOOMS[zoom_idx], dpi, work.h());
                let (font_ui, font_icon) = make_fonts(dpi);
                STATE.with(|s| {
                    *s.borrow_mut() = Some(State {
                        tx,
                        cfg_fb: cfg.fb,
                        setup: cfg.setup,
                        adb: cfg.adb,
                        shared: cfg.shared,
                        dev,
                        tb,
                        dpi,
                        zoom_idx,
                        screen: Rect::default(),
                        down: false,
                        hover: None,
                        pressed: None,
                        topmost: false,
                        note: Arc::new(Mutex::new(None)),
                        font_ui,
                        font_icon,
                        toast,
                        toast_text: String::new(),
                        splash_since: std::time::Instant::now(),
                        splash_ready_ms: None,
                        pill_alpha: 0,
                        last_hover: std::time::Instant::now() - std::time::Duration::from_secs(10),
                        drag: None,
                    })
                });
                DragAcceptFiles(dev, 1);
                // Work area me vertically center, thoda left.
                let (w0, h0, _) = device_layout(cfg.fb, ZOOMS[zoom_idx], dpi);
                SetWindowPos(
                    dev,
                    std::ptr::null_mut(),
                    work.left + ((work.w() - w0) / 2 - (work.w() / 8)).max(0),
                    work.top + ((work.h() - h0) / 2).max(0),
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                ShowWindow(dev, SW_SHOW);
                relayout(false);
                follow();
                refresh_toast();
                let mut tips = Vec::new();
                add_tooltips(tb, inst, dpi, &mut tips);
                // 33 ms ~ 30 fps: boot overlay ki animation smooth rahe (pill fade bhi isi tick par).
                SetTimer(dev, 1, 33, std::ptr::null_mut());
                let screen = with_state(|st| (st.screen.w(), st.screen.h())).unwrap_or((0, 0));
                let _ = ready_tx.send(Ok(screen));
                let mut msg: Msg = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                drop(tips);
            }
        })
        .map_err(|e| format!("spawn ui thread: {e}"))?;
    ready_rx.recv().map_err(|_| "ui thread died".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_error_shows_the_real_reason_not_the_progress_line() {
        // Real adb output shape: progress on stdout, reason on stderr.
        let out = "Performing Streamed Install\n";
        let err = "adb: failed to install x.apk: Failure [INSTALL_FAILED_NO_MATCHING_ABIS: Failed to extract native libraries, res=-113]\n";
        assert_eq!(adb_install_error(out, err), "Failure [INSTALL_FAILED_NO_MATCHING_ABIS: Failed to extract native libraries, res=-113]");
        assert_eq!(adb_install_error(out, "error: device offline\n"), "error: device offline");
        assert_eq!(adb_install_error(out, ""), "unknown error (adb gave no reason)");
    }

    #[test]
    fn empty_text_is_never_handed_to_drawtext() {
        // Regression: khaali toast text par dangling 0x2 pointer DrawTextW ko jaata tha.
        assert_eq!(draw_text_utf16(""), None);
        assert_eq!(draw_text_utf16("adb 5556"), Some("adb 5556".encode_utf16().collect()));
    }

    #[test]
    fn screen_to_framebuffer_scaling_and_clamp() {
        assert_eq!(to_fb(0, 0, (432, 768), (720, 1280)), (0, 0));
        assert_eq!(to_fb(431, 767, (432, 768), (720, 1280)), (718, 1278));
        assert_eq!(to_fb(216, 384, (432, 768), (720, 1280)), (360, 640));
        assert_eq!(to_fb(-10, 9999, (432, 768), (720, 1280)), (0, 1278));
    }

    #[test]
    fn phone_mode_window_is_exactly_the_screen() {
        let (w, h, s) = device_layout((720, 1280), 0.6, 1.0);
        assert_eq!(s, Rect::new(0, 0, 432, 768));
        assert_eq!((w, h), (432, 768));
        let (w2, _, s2) = device_layout((720, 1280), 0.6, 1.5);
        assert_eq!(s2.w(), 648);
        assert_eq!(w2, 648);
    }

    #[test]
    fn toolbar_buttons_do_not_overlap() {
        let (btns, h) = toolbar_layout(1.25);
        // grip + tools + minimize + close
        assert_eq!(btns.len(), 1 + TOOLS.iter().flatten().count() + 2);
        assert_eq!(btns[0].0, Action::Grip);
        assert_eq!(btns.last().unwrap().0, Action::Close);
        for (i, (_, a)) in btns.iter().enumerate() {
            assert!(a.bottom <= h);
            for (_, b) in btns.iter().skip(i + 1) {
                let overlap = a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
                assert!(!overlap, "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn initial_zoom_fits_work_area() {
        // 1080p @100%: 0.6 fits (808 px tall in ~1032 work area).
        assert_eq!(ZOOMS[fit_zoom_idx((720, 1280), 0.6, 1.0, 1032)], 0.6);
        // 1440p @175%: 0.6 would be ~1400 px tall; must drop to a smaller zoom.
        let z = ZOOMS[fit_zoom_idx((720, 1280), 0.6, 1.75, 1380)];
        assert!(z < 0.6);
        let (_, h, _) = device_layout((720, 1280), z, 1.75);
        assert!(h as f32 <= 1380.0 * 0.92);
        // Never above the request.
        assert_eq!(ZOOMS[fit_zoom_idx((720, 1280), 0.5, 1.0, 4000)], 0.5);
    }

    #[test]
    fn key_map() {
        assert_eq!(map_vk(0x1B), Some(sarvadrishti_virtio::virtio_input::KEY_BACK));
        assert_eq!(map_vk(0x24), Some(sarvadrishti_virtio::virtio_input::KEY_HOMEPAGE));
        assert_eq!(map_vk(0x41), None);
        assert_eq!(action_key(Action::Recents), Some(sarvadrishti_virtio::virtio_input::KEY_APPSELECT));
        assert_eq!(action_key(Action::Zoom), None);
    }
}
