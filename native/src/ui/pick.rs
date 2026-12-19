//! Getting a picture's link or path from the user: Windows' file dialog and the clipboard.

use std::sync::mpsc::{self, Receiver};

use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{DragQueryFileW, FileOpenDialog, HDROP, IFileOpenDialog, SIGDN_FILESYSPATH};
use windows::core::{HSTRING, PCWSTR, w};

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
            dialog()
        };
        if let Ok(path) = path {
            let _ = tx.send(path);
        }
        drop(tx);
        repaint();
    });
    rx
}

/// # Safety
/// COM must be ready on this thread.
unsafe fn dialog() -> windows::core::Result<String> {
    // SAFETY: plain COM calls; the filter's strings outlive them, and the path is freed once.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let pattern = HSTRING::from(crate::background::EXTENSIONS);
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("Pictures and GIFs"), pszSpec: PCWSTR(pattern.as_ptr()) }])?;
        dialog.SetTitle(w!("Choose a background"))?;
        dialog.Show(None)?;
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
