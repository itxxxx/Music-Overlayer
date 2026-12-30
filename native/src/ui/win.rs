//! The Win32 side of the overlay window: finding it, its extended styles (no focus, no taskbar,
//! click-through), where it sits, and the cursor watcher that makes empty areas pass clicks on.
//!
//! The extended styles are set here rather than through egui's viewport commands: winit rewrites
//! the whole extended style whenever one of its own flags changes, which would drop
//! WS_EX_NOACTIVATE and WS_EX_TOOLWINDOW. Keeping every bit in one place keeps them together.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui::{Pos2, Rect, pos2};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, SetForegroundWindow, GWL_EXSTYLE, GWL_STYLE, GetCursorPos, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, IsWindowVisible, LWA_ALPHA,
    SW_HIDE, SW_SHOWNOACTIVATE, STYLESTRUCT, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCPAINT, WM_STYLECHANGING, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetLayeredWindowAttributes, SetWindowLongPtrW,
    SWP_FRAMECHANGED, SWP_NOMOVE, SetWindowPos, ShowWindow, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_DLGMODALFRAME, WS_EX_WINDOWEDGE,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, HSTRING, PCWSTR};

/// Cursor checks: often near the widget, rarely when the cursor is far away or it's hidden
/// (as widget-window.ts does).
const POLL_NEAR: Duration = Duration::from_millis(33);
const POLL_FAR: Duration = Duration::from_millis(200);
const POLL_HIDDEN: Duration = Duration::from_millis(500);
/// Physical pixels around the drawn parts where the cursor counts as "near".
const NEAR_PX: f32 = 140.0;
/// The drawn parts take the mouse this far past their edges, so a rounded corner isn't missed.
const EDGE_PX: f32 = 2.0;

/// A name is being typed (a preset's): the window may take the keyboard, so it can be
/// activated. Read by apply_style, which both the UI and the cursor watcher call.
static TYPING: AtomicBool = AtomicBool::new(false);

/// The overlay's window handle, kept as a number so it can cross threads.
#[derive(Clone, Copy)]
pub struct Window(isize);

impl Window {
    fn hwnd(self) -> HWND {
        HWND(self.0 as *mut core::ffi::c_void)
    }

    /// The window of this thread whose title is `title` (eframe creates it on the UI thread).
    pub fn find_own(title: &str) -> Option<Window> {
        struct Search {
            title: Vec<u16>,
            found: isize,
        }
        unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let search = unsafe { &mut *(lparam.0 as *mut Search) };
            let mut buffer = [0u16; 128];
            let len = unsafe { GetWindowTextW(hwnd, &mut buffer) }.max(0) as usize;
            if buffer[..len] == search.title[..] {
                search.found = hwnd.0 as isize;
                return BOOL(0);
            }
            BOOL(1)
        }
        let mut search = Search { title: title.encode_utf16().collect(), found: 0 };
        unsafe {
            let _ = EnumThreadWindows(GetCurrentThreadId(), Some(visit), LPARAM(&mut search as *mut Search as isize));
        }
        (search.found != 0).then_some(Window(search.found))
    }

    /// Keeps the window a plain see-through popup with no frame, whatever winit does. winit keeps
    /// the title bar styles on a window without decorations and puts them back at times (when
    /// the window is activated, as a right-click menu does), and Windows 10 then paints a title
    /// bar and a frame the size of the whole window. It also moves the drawing area down a pixel
    /// for a drop shadow, which shows as a line along the top. Must run on the window's own
    /// thread.
    pub fn drop_shadow_line(self) {
        unsafe extern "system" fn whole_window(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
            match msg {
                // With wparam set, answering 0 without touching the rectangle makes all of it
                // client area.
                WM_NCCALCSIZE if wparam.0 != 0 => return LRESULT(0),
                // Nothing outside the drawing area to paint: no title bar, no frame.
                WM_NCPAINT => return LRESULT(0),
                // Activation would repaint the title bar; "handled" without painting.
                WM_NCACTIVATE => return LRESULT(1),
                // A frame style set by anyone is taken out before it lands.
                WM_STYLECHANGING if wparam.0 as i32 == GWL_STYLE.0 => {
                    // SAFETY: for GWL_STYLE, lparam points at the STYLESTRUCT being applied.
                    let change = unsafe { &mut *(lparam.0 as *mut STYLESTRUCT) };
                    change.styleNew = (change.styleNew & !frame_styles()) | WS_POPUP.0;
                }
                _ => {}
            }
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }
        let hwnd = self.hwnd();
        unsafe {
            let _ = SetWindowSubclass(hwnd, Some(whole_window), 1, 0);
            let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, flags);
        }
    }

    /// Always on top, never activated by a click, out of the taskbar and Alt+Tab, and (when
    /// `passthrough`) invisible to the mouse. Only writes when something differs.
    pub fn apply_style(self, passthrough: bool) {
        let hwnd = self.hwnd();
        unsafe {
            // winit keeps the title bar styles on a window without decorations and hides the frame
            // by handling its size messages. Windows 10 still draws that frame (a faint outline the
            // size of the whole window, with a close button) over a see-through window: a plain
            // popup has none.
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
            let plain = (style & !frame_styles()) | WS_POPUP.0;
            let mut reframe = false;
            if plain != style {
                SetWindowLongPtrW(hwnd, GWL_STYLE, plain as isize);
                reframe = true;
            }
            let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let mut wanted = (current | WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_LAYERED.0)
                & !(WS_EX_APPWINDOW.0 | WS_EX_WINDOWEDGE.0 | WS_EX_DLGMODALFRAME.0);
            if TYPING.load(Ordering::Relaxed) {
                wanted &= !WS_EX_NOACTIVATE.0;
            }
            if passthrough {
                wanted |= WS_EX_TRANSPARENT.0;
            } else {
                wanted &= !WS_EX_TRANSPARENT.0;
            }
            if wanted != current {
                let was_layered = current & WS_EX_LAYERED.0 != 0;
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted as isize);
                // A layered window shows nothing until it's given an opacity; fully opaque keeps
                // the per-pixel alpha of what's drawn.
                if !was_layered {
                    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
                }
                reframe |= (wanted ^ current) & (WS_EX_WINDOWEDGE.0 | WS_EX_DLGMODALFRAME.0) != 0;
            }
            // Windows only drops a frame it already drew once told the frame changed.
            if reframe {
                let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
                let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, flags);
            }
        }
    }

    /// While a name is typed the window takes the keyboard: it may be activated, and is
    /// brought to the front once (allowed: the click that started the typing went to it).
    /// Afterwards it goes back to never taking the focus.
    pub fn set_typing(self, typing: bool) {
        if TYPING.swap(typing, Ordering::Relaxed) == typing {
            return;
        }
        self.apply_style(false);
        if typing {
            unsafe {
                let _ = SetForegroundWindow(self.hwnd());
            }
        }
    }

    /// The window's rectangle on screen, in physical pixels.
    pub fn rect(self) -> RECT {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd(), &mut rect);
        }
        rect
    }

    pub fn move_to(self, x: i32, y: i32) {
        unsafe {
            let _ = SetWindowPos(self.hwnd(), None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    /// Another place and size at once, in physical pixels.
    pub fn reshape(self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(self.hwnd(), None, x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    /// Takes the whole window off the screen, or puts it back, without hiding it: for the moment
    /// it has another size but still shows its last picture.
    pub fn veil(self, veiled: bool) {
        unsafe {
            let _ = SetLayeredWindowAttributes(self.hwnd(), COLORREF(0), if veiled { 0 } else { 255 }, LWA_ALPHA);
        }
    }

    pub fn show(self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd(), if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }

    pub fn is_visible(self) -> bool {
        unsafe { IsWindowVisible(self.hwnd()).as_bool() }
    }

    /// Physical pixels per logical point for the monitor the window is on.
    pub fn scale(self) -> f32 {
        let dpi = unsafe { GetDpiForWindow(self.hwnd()) };
        if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
    }
}

/// Waits until Windows has put its next picture on the screen (at once, if it can't tell).
pub fn wait_for_screen() {
    // SAFETY: takes nothing and touches nothing.
    let _ = unsafe { windows::Win32::Graphics::Dwm::DwmFlush() };
}

/// Where the mouse cursor is on screen, in physical pixels.
pub fn cursor() -> Pos2 {
    let mut point = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut point);
    }
    pos2(point.x as f32, point.y as f32)
}

/// The work area (screen minus taskbar) of the monitor nearest to a point, physical pixels.
pub fn work_area_at(x: i32, y: i32) -> Rect {
    monitor_work_area(x, y, MONITOR_DEFAULTTONEAREST).unwrap_or(Rect::from_min_size(Pos2::ZERO, eframe::egui::vec2(1920.0, 1080.0)))
}

/// Whether a point lies on any monitor at all.
pub fn on_a_monitor(x: i32, y: i32) -> bool {
    monitor_work_area(x, y, MONITOR_DEFAULTTONULL).is_some_and(|area| area.contains(pos2(x as f32, y as f32)))
}

fn monitor_work_area(x: i32, y: i32, flags: windows::Win32::Graphics::Gdi::MONITOR_FROM_FLAGS) -> Option<Rect> {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, flags);
        if monitor.is_invalid() {
            return None;
        }
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let r = info.rcWork;
        Some(Rect::from_min_max(pos2(r.left as f32, r.top as f32), pos2(r.right as f32, r.bottom as f32)))
    }
}

/// Opens a web page in the default browser.
pub fn open_url(url: &str) {
    let url = HSTRING::from(url);
    unsafe {
        ShellExecuteW(None, &HSTRING::from("open"), &url, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

/// What the UI tells the cursor watcher, and what it found.
#[derive(Default)]
pub struct HitState {
    /// The drawn parts, relative to the window's top-left, in physical pixels.
    pub rects: Vec<Rect>,
    /// The window is shown (and the watcher has something to watch).
    pub visible: bool,
    /// A button is held on the window (a drag, a slider): it keeps the mouse until released.
    pub holding: bool,
    /// The window takes the mouse right now.
    pub interactive: bool,
    /// Which of `rects` the cursor is over, if any (the UI repaints when this changes).
    pub over: Option<usize>,
    /// The right-click menu's place while it's open, like `rects`.
    pub menu: Option<Rect>,
    /// There was a click outside the menu, in any app, or Escape: it should close.
    pub dismissed: Option<Dismissed>,
    /// The big view is open: Escape over it closes it (the window never has the keyboard).
    pub wants_escape: bool,
    pub escaped: bool,
    /// Escape was down at the last look, or wasn't asked about.
    escape_down: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dismissed {
    Click,
    Escape,
}

pub type SharedHits = Arc<Mutex<HitState>>;

/// The title bar and frame styles the overlay never wants.
fn frame_styles() -> u32 {
    WS_CAPTION.0 | WS_SYSMENU.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0
}

/// Whether any mouse button is physically down right now.
pub fn any_button_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
    // SAFETY: plain queries of the keyboard state; the high bit means "down".
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|&key| unsafe { GetAsyncKeyState(key.0 as i32) } < 0)
}

/// Whether Escape or a mouse button went down since the last call, or is down now. Windows
/// remembers a press that began and ended in between.
pub fn clicked_lately() -> Option<Dismissed> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
    let mut found = None;
    // Every key is asked each time: asking is what clears the remembered press.
    for key in [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_ESCAPE] {
        // SAFETY: a plain query.
        if unsafe { GetAsyncKeyState(key.0 as i32) } != 0 {
            found = Some(if key == VK_ESCAPE { Dismissed::Escape } else { Dismissed::Click });
        }
    }
    found
}

/// Whether Escape is down, or went down since the last call.
fn escape_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    // SAFETY: a plain query.
    unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) != 0 }
}

/// Watches the cursor on its own thread: over a drawn part the window takes the mouse, anywhere
/// else clicks go to the apps below. Waking the UI only when that changes keeps a resting overlay
/// from redrawing at all.
pub fn watch_cursor(window: Window, hits: SharedHits, repaint: impl Fn() + Send + 'static) {
    thread::Builder::new()
        .name("cursor-watch".into())
        .spawn(move || {
            loop {
                thread::sleep(check(window, &hits, &repaint));
            }
        })
        .ok();
}

fn check(window: Window, hits: &SharedHits, repaint: &impl Fn()) -> Duration {
    // Copied out first: changing the window's style waits for the UI thread to handle the
    // messages it sends, and the UI thread may be waiting for this lock.
    let (rects, holding, was_interactive, was_over, menu, wants_escape, escape_was_down) = {
        let state = hits.lock().unwrap_or_else(|e| e.into_inner());
        if !state.visible {
            return POLL_HIDDEN;
        }
        (state.rects.clone(), state.holding, state.interactive, state.over, state.menu, state.wants_escape, state.escape_down)
    };
    let rect = window.rect();
    let point = cursor() - pos2(rect.left as f32, rect.top as f32);
    let point = pos2(point.x, point.y);
    let over = rects.iter().position(|r| r.expand(EDGE_PX).contains(point));
    let near = rects.iter().any(|r| r.expand(NEAR_PX).contains(point));
    // "Holding" keeps the window taking the mouse through a drag that leaves the drawn parts.
    // The UI's own idea of the buttons isn't enough: a right-click menu takes the button's
    // release, so the UI would think it's held forever and the whole see-through window would
    // keep catching clicks. Windows says whether a button is really down.
    let holding = holding && any_button_down();
    let interactive = over.is_some() || (holding && was_interactive);
    let dismissed = menu.and_then(|menu| clicked_lately().filter(|_| !menu.contains(point)));
    // Only over the overlay, and not while the menu or a name being typed takes it. The first look
    // doesn't count: the press may be from before.
    let asks = wants_escape && over.is_some() && menu.is_none() && !TYPING.load(Ordering::Relaxed);
    let escape_down = !asks || escape_down();
    let escaped = escape_down && !escape_was_down;
    // Also puts the styles back if winit rewrote them (it does when it shows the window).
    window.apply_style(!interactive);
    {
        let mut state = hits.lock().unwrap_or_else(|e| e.into_inner());
        state.interactive = interactive;
        state.over = over;
        state.dismissed = state.dismissed.or(dismissed);
        state.escaped |= escaped && asks;
        state.escape_down = escape_down;
    }
    if interactive != was_interactive || over != was_over || dismissed.is_some() || (escaped && asks) {
        repaint();
    }
    if near || interactive || menu.is_some() { POLL_NEAR } else { POLL_FAR }
}
