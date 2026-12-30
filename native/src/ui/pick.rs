//! Getting a picture's link or path from the user (Windows' file dialog and the clipboard), and
//! saving and opening profiles.

use std::sync::mpsc::{self, Receiver};

use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{DragQueryFileW, FileOpenDialog, FileSaveDialog, HDROP, IFileDialog, IFileOpenDialog, IFileSaveDialog, SIGDN_FILESYSPATH};
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP};
use windows::core::{HSTRING, Interface, PCWSTR, w};

use super::win;

/// Clipboard formats (winuser.h).
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;

/// Opens the file dialog on a thread of its own, so the overlay goes on meanwhile. The path
/// comes through the channel; the channel closes when nothing was picked.
pub fn picture(repaint: impl Fn() + Send + 'static) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new().name("file-dialog".into()).spawn(move || {
        // SAFETY: called once, on a thread made for this.
        let path = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            dialog(Ask::Open, "Choose a picture", ("Pictures and GIFs", crate::background::EXTENSIONS))
        };
        if let Ok(path) = path {
            let _ = tx.send(path);
        }
        drop(tx);
        repaint();
    });
    rx
}

/// What a profile dialog did, once it's done; nothing when it was closed.
pub enum Shared {
    /// Saved to the file of this name.
    Saved(String),
    Opened(crate::profile::Profile),
    Failed(String),
}

const PROFILES: (&str, &str) = ("Music Overlayer profiles", "*.moprofile;*.json;*.txt");

/// Asks where to save the profile of these settings, and saves it there, on a thread of its own.
pub fn save_profile(settings: crate::model::Settings, repaint: impl Fn() + Send + 'static) -> Receiver<Shared> {
    on_thread(repaint, move || {
        // SAFETY: COM is made ready on this thread first.
        let path = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            dialog(Ask::Save("My look"), "Save your profile", PROFILES).ok()?
        };
        let name = std::path::Path::new(&path).file_name().map_or(path.clone(), |name| name.to_string_lossy().into_owned());
        Some(match std::fs::write(&path, crate::profile::file(&settings)) {
            Ok(()) => Shared::Saved(name),
            Err(_) => Shared::Failed(format!("Couldn't save {name}.")),
        })
    })
}

/// Asks for a profile file and reads it, on a thread of its own.
pub fn open_profile(repaint: impl Fn() + Send + 'static) -> Receiver<Shared> {
    on_thread(repaint, move || {
        // SAFETY: COM is made ready on this thread first.
        let path = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            dialog(Ask::Open, "Open a profile", PROFILES).ok()?
        };
        Some(read_profile(&path))
    })
}

/// Reads the profile in this file, on a thread of its own.
pub fn read_profile_file(path: String, repaint: impl Fn() + Send + 'static) -> Receiver<Shared> {
    on_thread(repaint, move || Some(read_profile(&path)))
}

fn read_profile(path: &str) -> Shared {
    let big = std::fs::metadata(path).map_or(true, |file| file.len() as usize > crate::profile::FILE_MAX);
    let Some(text) = (!big).then(|| std::fs::read_to_string(path).ok()).flatten() else {
        return Shared::Failed("That file can't be read as a profile.".into());
    };
    match crate::profile::read(&text) {
        Ok(mut profile) => {
            profile.keep_pictures(crate::settings::folder().as_deref());
            Shared::Opened(profile)
        }
        Err(why) => Shared::Failed(why),
    }
}

fn on_thread(repaint: impl Fn() + Send + 'static, work: impl FnOnce() -> Option<Shared> + Send + 'static) -> Receiver<Shared> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new().name("profile".into()).spawn(move || {
        if let Some(done) = work() {
            let _ = tx.send(done);
        }
        drop(tx);
        repaint();
    });
    rx
}

enum Ask {
    Open,
    /// With this name to start with.
    Save(&'static str),
}

/// Windows' dialog to open a file of this kind (a name, and patterns like "*.png;*.gif"), or to
/// save one. The path picked.
///
/// # Safety
/// COM must be ready on this thread.
unsafe fn dialog(ask: Ask, title: &str, (kind, patterns): (&str, &str)) -> windows::core::Result<String> {
    // SAFETY: plain COM calls; the filter's strings outlive them, and the path is freed once.
    unsafe {
        let dialog: IFileDialog = match ask {
            Ask::Open => CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?.cast()?,
            Ask::Save(name) => {
                let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
                dialog.SetFileName(&HSTRING::from(name))?;
                dialog.SetDefaultExtension(&HSTRING::from(crate::profile::EXTENSION))?;
                dialog.cast()?
            }
        };
        let (kind, patterns, title) = (HSTRING::from(kind), HSTRING::from(patterns), HSTRING::from(title));
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(kind.as_ptr()), pszSpec: PCWSTR(patterns.as_ptr()) }])?;
        dialog.SetTitle(&title)?;
        // Owned by an unseen window that's always on top, so it isn't behind the large card.
        let at = win::cursor();
        let middle = win::work_area_at(at.x as i32, at.y as i32).center();
        let (x, y) = (middle.x as i32, middle.y as i32);
        let owner = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP, x, y, 0, 0, None, None, None, None).ok();
        let shown = dialog.Show(owner);
        if let Some(owner) = owner {
            let _ = DestroyWindow(owner);
        }
        shown?;
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.0 as *const _));
        Ok(text?)
    }
}

/// The text on the clipboard, or the path of the first file copied in Explorer.
pub fn clipboard() -> Option<String> {
    // SAFETY: the clipboard is open while its data is read, and its text is read no further than
    // its size.
    unsafe {
        OpenClipboard(None).ok()?;
        let text = files().or_else(|| unicode_text());
        let _ = CloseClipboard();
        text
    }
}

unsafe fn files() -> Option<String> {
    unsafe {
        let drop = HDROP(GetClipboardData(CF_HDROP).ok()?.0);
        let mut path = vec![0u16; DragQueryFileW(drop, 0, None) as usize + 1];
        let length = DragQueryFileW(drop, 0, Some(&mut path)) as usize;
        (length > 0).then(|| String::from_utf16_lossy(&path[..length]))
    }
}

unsafe fn unicode_text() -> Option<String> {
    unsafe {
        let memory = HGLOBAL(GetClipboardData(CF_UNICODETEXT).ok()?.0);
        let start = GlobalLock(memory) as *const u16;
        if start.is_null() {
            return None;
        }
        let all = std::slice::from_raw_parts(start, GlobalSize(memory) / 2);
        let text = String::from_utf16_lossy(all.split(|&unit| unit == 0).next().unwrap_or_default());
        let _ = GlobalUnlock(memory);
        Some(text)
    }
}
