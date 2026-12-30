//! The list of apps the equalizer can be given: those in the volume mixer first, then other open
//! apps with a window. Names and icons come from the shell, read once per app on a thread of
//! their own (a slow disk mustn't hold up the volumes); the worker hands in what it knows about
//! their sound about once a second while the list is on screen, and the list is passed on only
//! when it changed.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, PROPERTYKEY, SIZE};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::{IShellItem2, IShellItemImageFactory, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY, SIIGBF_ICONONLY};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowThreadProcessId,
    IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, GUID, HSTRING, w};

use super::controller::exe_name;
use super::devices::take_pwstr;
use super::sessions::{equalizable, process_name, stem};
use crate::model::{AppIcon, AudioApp};

/// Icons are this many pixels across.
const ICON_PX: i32 = 32;
/// The version resource's "File description" (System.FileDescription).
const FILE_DESCRIPTION: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0x0cef7d53_fa64_11d1_a203_0000f81fedee), pid: 3 };

/// An app in the mixer, as the worker knows it.
#[derive(Clone, Debug)]
pub struct Heard {
    pub id: String,
    pub path: String,
    pub pid: u32,
    pub playing: bool,
    pub volume: Option<f32>,
    pub muted: bool,
    pub equalized: bool,
}

pub enum Ask {
    /// The apps in the mixer now: list them (with the open ones).
    List(Vec<Heard>),
    /// The name of an app (id, path, a process id), for the status line.
    Name(String, String, u32),
}

/// Starts the thread. `publish` gets each new list, `named` each name asked for.
pub fn start(publish: impl Fn(Arc<Vec<AudioApp>>) + Send + 'static, named: impl Fn(String, String) + Send + 'static) -> Sender<Ask> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("eq-apps".into()).spawn(move || {
        // The shell's image and property handlers want a single-threaded apartment.
        // SAFETY: called once at the start of a thread this module owns.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        run(rx, publish, named);
    });
    if let Err(error) = spawned {
        crate::log::log("music-eq", &format!("couldn't start listing apps: {error}"));
    }
    tx
}

/// What the shell says about an app, read once.
struct Look {
    name: String,
    icon: Option<Arc<AppIcon>>,
}

fn run(rx: Receiver<Ask>, publish: impl Fn(Arc<Vec<AudioApp>>), named: impl Fn(String, String)) {
    let mut looks: HashMap<String, Look> = HashMap::new();
    let mut last: Option<Vec<AudioApp>> = None;
    // Ends when the worker is gone.
    while let Ok(first) = rx.recv() {
        // Only the newest list matters.
        let mut list = None;
        for ask in std::iter::once(first).chain(rx.try_iter()) {
            match ask {
                Ask::List(heard) => list = Some(heard),
                Ask::Name(id, path, pid) => {
                    let look = looks.entry(id.clone()).or_insert_with(|| look(&id, &path, pid));
                    named(id, look.name.clone());
                }
            }
        }
        let Some(heard) = list else { continue };
        let apps = compose(heard, open_windows(), &mut looks);
        if last.as_ref().is_none_or(|last| !same_list(last, &apps)) {
            publish(Arc::new(apps.clone()));
            last = Some(apps);
        }
    }
}

/// The apps with sound, then the other open ones, each by name.
fn compose(heard: Vec<Heard>, open: Vec<(String, String, u32)>, looks: &mut HashMap<String, Look>) -> Vec<AudioApp> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut with_sound: Vec<AudioApp> = Vec::new();
    for app in heard {
        if !equalizable(&app.id) || !seen.insert(app.id.clone()) {
            continue;
        }
        let look = looks.entry(app.id.clone()).or_insert_with(|| look(&app.id, &app.path, app.pid));
        with_sound.push(AudioApp {
            id: app.id,
            name: look.name.clone(),
            playing: app.playing,
            sound: true,
            volume: app.volume,
            muted: app.muted,
            equalized: app.equalized,
            icon: look.icon.clone(),
        });
    }
    let mut others: Vec<AudioApp> = Vec::new();
    for (id, path, pid) in open {
        if !equalizable(&id) || !seen.insert(id.clone()) {
            continue;
        }
        let look = looks.entry(id.clone()).or_insert_with(|| look(&id, &path, pid));
        others.push(AudioApp {
            id,
            name: look.name.clone(),
            playing: false,
            sound: false,
            volume: None,
            muted: false,
            equalized: false,
            icon: look.icon.clone(),
        });
    }
    let by_name = |a: &AudioApp, b: &AudioApp| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id));
    with_sound.sort_by(by_name);
    others.sort_by(by_name);
    with_sound.extend(others);
    with_sound
}

fn same_list(a: &[AudioApp], b: &[AudioApp]) -> bool {
    let same_icon = |x: &Option<Arc<AppIcon>>, y: &Option<Arc<AppIcon>>| match (x, y) {
        (Some(x), Some(y)) => Arc::ptr_eq(x, y),
        (None, None) => true,
        _ => false,
    };
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.id == y.id
                && x.name == y.name
                && x.playing == y.playing
                && x.sound == y.sound
                && x.volume == y.volume
                && x.muted == y.muted
                && x.equalized == y.equalized
                && same_icon(&x.icon, &y.icon)
        })
}

/// The name and icon: for a Store app its own (from its package), else the exe's.
fn look(id: &str, path: &str, pid: u32) -> Look {
    let packaged = app_user_model_id(pid);
    let parsing = match &packaged {
        Some(aumid) => format!("shell:AppsFolder\\{aumid}"),
        None => path.to_string(),
    };
    let item: Option<IShellItem2> =
        // SAFETY: a shell call with a string that outlives it.
        (!parsing.is_empty()).then(|| unsafe { SHCreateItemFromParsingName(&HSTRING::from(parsing.as_str()), None) }.ok()).flatten();
    let name = item.as_ref().map(|item| {
        // SAFETY: COM calls on an item held here; the strings are copied and freed.
        unsafe {
            match &packaged {
                Some(_) => item.GetDisplayName(SIGDN_NORMALDISPLAY).map(take_pwstr).unwrap_or_default(),
                None => item.GetString(&FILE_DESCRIPTION).map(take_pwstr).unwrap_or_default(),
            }
        }
    });
    let icon = item.as_ref().and_then(icon_of).map(Arc::new);
    Look { name: tidy_name(id, &name.unwrap_or_default()), icon }
}

/// A file description as a short name ("Opera Internet Browser" -> "Opera"); the exe's name when
/// there's none worth showing.
fn tidy_name(id: &str, description: &str) -> String {
    let mut name = description.trim();
    for suffix in [" Internet Browser", " Web Browser"] {
        if let Some(short) = name.strip_suffix(suffix) {
            name = short.trim();
        }
    }
    let useless = name.is_empty() || name.chars().count() > 48 || name.to_lowercase().ends_with(".exe");
    if useless { exe_name(id) } else { name.to_string() }
}

/// A Store app's id (packaged processes only).
fn app_user_model_id(pid: u32) -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetApplicationUserModelId(process: *mut c_void, length: *mut u32, id: *mut u16) -> u32;
    }
    // SAFETY: the handle is opened and closed here; the buffer is as long as stated.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 512];
        let mut length = buffer.len() as u32;
        let result = GetApplicationUserModelId(handle.0, &mut length, buffer.as_mut_ptr());
        let _ = CloseHandle(handle);
        if result != 0 || length == 0 {
            return None;
        }
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..end])).filter(|id| !id.is_empty())
    }
}

/// The item's icon, ICON_PX across, as straight RGBA.
fn icon_of(item: &IShellItem2) -> Option<AppIcon> {
    use windows::core::Interface;
    let factory: IShellItemImageFactory = item.cast().ok()?;
    // SAFETY: the bitmap the shell hands over is ours to read and delete.
    unsafe {
        let bitmap = factory.GetImage(SIZE { cx: ICON_PX, cy: ICON_PX }, SIIGBF_ICONONLY).ok()?;
        let icon = pixels_of(bitmap);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        icon
    }
}

/// A 32-bit bitmap's pixels (premultiplied BGRA, as the shell makes them) as straight RGBA, in
/// a square.
unsafe fn pixels_of(bitmap: HBITMAP) -> Option<AppIcon> {
    // SAFETY: the caller's bitmap; every buffer is as big as stated.
    unsafe {
        let mut info = BITMAP::default();
        let size = std::mem::size_of::<BITMAP>() as i32;
        if GetObjectW(HGDIOBJ(bitmap.0), size, Some(&mut info as *mut BITMAP as *mut c_void)) == 0 {
            return None;
        }
        let (width, height) = (info.bmWidth, info.bmHeight.abs());
        if !(1..=256).contains(&width) || !(1..=256).contains(&height) {
            return None;
        }
        let mut header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Top-down rows.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (width * height * 4) as usize];
        let dc = GetDC(None);
        let rows = GetDIBits(dc, bitmap, 0, height as u32, Some(bgra.as_mut_ptr() as *mut c_void), &mut header, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if rows == 0 {
            return None;
        }
        Some(square_rgba(&bgra, width as usize, height as usize))
    }
}

/// Premultiplied BGRA rows -> straight RGBA, centred in a square. An image with no alpha at all
/// (an old icon) is opaque.
fn square_rgba(bgra: &[u8], width: usize, height: usize) -> AppIcon {
    let size = width.max(height);
    let (left, top) = ((size - width) / 2, (size - height) / 2);
    let opaque = bgra.chunks_exact(4).all(|p| p[3] == 0);
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..height {
        for x in 0..width {
            let p = &bgra[(y * width + x) * 4..][..4];
            let alpha = if opaque { 255 } else { p[3] };
            let straight = |c: u8| if alpha == 0 || opaque { c } else { ((c as u32 * 255 + alpha as u32 / 2) / alpha as u32).min(255) as u8 };
            let at = ((y + top) * size + x + left) * 4;
            rgba[at..at + 4].copy_from_slice(&[straight(p[2]), straight(p[1]), straight(p[0]), alpha]);
        }
    }
    AppIcon { size, rgba }
}

/// Apps with a visible top-level window of their own (no tool windows, no hidden or cloaked
/// ones): (id, path, process id). A Store app's window belongs to ApplicationFrameHost; the app
/// itself owns the window inside it.
fn open_windows() -> Vec<(String, String, u32)> {
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam is the Vec handed to EnumWindows below, alive for the whole call.
        let pids = unsafe { &mut *(lparam.0 as *mut Vec<u32>) };
        // SAFETY: plain window queries on a window Windows just handed over.
        unsafe {
            let shown = IsWindowVisible(hwnd).as_bool() && GetWindow(hwnd, GW_OWNER).is_err() && GetWindowTextLengthW(hwnd) > 0;
            let tool = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4);
            if shown && !tool && cloaked == 0 {
                let mut pid = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if let Ok(inner) = FindWindowExW(Some(hwnd), None, w!("Windows.UI.Core.CoreWindow"), None) {
                    let mut inner_pid = 0;
                    GetWindowThreadProcessId(inner, Some(&mut inner_pid));
                    if inner_pid != 0 {
                        pid = inner_pid;
                    }
                }
                if pid != 0 && !pids.contains(&pid) {
                    pids.push(pid);
                }
            }
        }
        BOOL(1)
    }
    let mut pids: Vec<u32> = Vec::new();
    // SAFETY: the callback only touches `pids`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&mut pids as *mut Vec<u32> as isize)) };
    let own = std::process::id();
    pids.into_iter()
        .filter(|&pid| pid != own)
        .filter_map(|pid| process_name(pid).map(|(name, path)| (format!("{name}.exe"), path, pid)))
        .filter(|(id, _, _)| !stem(id).is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_icons() {
        assert_eq!(tidy_name("opera.exe", "Opera Internet Browser"), "Opera");
        assert_eq!(tidy_name("discord.exe", " Discord "), "Discord");
        assert_eq!(tidy_name("robloxplayerbeta.exe", ""), "Robloxplayerbeta");
        assert_eq!(tidy_name("thing.exe", "thing.exe"), "Thing");
        // Half-transparent red, premultiplied: straight again. No alpha anywhere: opaque.
        let icon = square_rgba(&[0, 0, 128, 128, 0, 0, 0, 0], 2, 1);
        assert_eq!(icon.size, 2);
        assert_eq!(&icon.rgba[..8], &[255, 0, 0, 128, 0, 0, 0, 0]);
        let old = square_rgba(&[10, 20, 30, 0], 1, 1);
        assert_eq!(old.rgba, vec![30, 20, 10, 255]);
    }

    #[test]
    fn sound_first_then_open_apps_once_each() {
        let heard = |id: &str| Heard {
            id: id.into(),
            path: String::new(),
            pid: 0,
            playing: true,
            volume: Some(0.5),
            muted: false,
            equalized: false,
        };
        let mut looks = HashMap::new();
        for (id, name) in [("zoom.exe", "Zoom"), ("discord.exe", "Discord"), ("notepad.exe", "Notepad"), ("app.exe", "App")] {
            looks.insert(id.to_string(), Look { name: name.into(), icon: None });
        }
        let open = vec![
            ("notepad.exe".to_string(), String::new(), 1),
            ("discord.exe".to_string(), String::new(), 2),
            ("explorer.exe".to_string(), String::new(), 3),
            ("app.exe".to_string(), String::new(), 4),
        ];
        let list = compose(vec![heard("zoom.exe"), heard("discord.exe"), heard("audiodg.exe")], open, &mut looks);
        let ids: Vec<&str> = list.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["discord.exe", "zoom.exe", "app.exe", "notepad.exe"]);
        assert!(list[0].sound && !list[2].sound && list[2].volume.is_none());
        assert!(same_list(&list, &list.clone()));
    }

    /// Read-only: what this PC would list.
    #[test]
    #[ignore]
    fn live_open_apps() {
        // SAFETY: the test thread gets an apartment.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        for (id, path, pid) in open_windows() {
            let look = look(&id, &path, pid);
            println!("{id} ({pid}): {:?}, icon {}", look.name, look.icon.map_or("none".into(), |i| format!("{} px", i.size)));
        }
    }
}
