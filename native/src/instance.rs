//! Only one overlay at a time: starting the app again shows the one that's already there.

use std::sync::Mutex;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject};
use windows::core::HSTRING;

const NAME: &str = r"Local\MusicOverlayerRust-show";

/// The event that says "show yourself". It exists for as long as a running overlay holds it.
pub struct Instance(Mutex<Option<isize>>);

/// This process's hold on being the one overlay.
pub static INSTANCE: Instance = Instance(Mutex::new(None));

impl Instance {
    /// Becomes the one overlay. False when another is running: that one has been asked to show.
    pub fn claim(&self) -> bool {
        // The demo can run next to the real one.
        self.claim_as(&if crate::ui::is_demo() { format!("{NAME}-demo") } else { NAME.to_owned() })
    }

    fn claim_as(&self, name: &str) -> bool {
        // SAFETY: plain calls; the last error is read right after the call it belongs to.
        unsafe {
            // Without the event there's no telling: better two overlays than none.
            let Ok(event) = CreateEventW(None, false, false, &HSTRING::from(name)) else { return true };
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = SetEvent(event);
                let _ = CloseHandle(event);
                return false;
            }
            *self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(event.0 as isize);
        }
        true
    }

    /// Calls `show` each time the app is started again.
    pub fn watch(&self, show: impl Fn() + Send + 'static) {
        let Some(event) = *self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) else { return };
        let _ = std::thread::Builder::new().name("instance".into()).spawn(move || {
            // SAFETY: waits on a handle that stays open for as long as the app runs.
            while unsafe { WaitForSingleObject(HANDLE(event as *mut _), INFINITE) } == WAIT_OBJECT_0 {
                show();
            }
        });
    }
}

/// Started with this, the app asks the running one to quit (giving players back their volume and
/// device, as Quit does), then goes: for the installer and the uninstaller.
pub const QUIT: &str = "--quit";

fn quit_name() -> String {
    format!("{NAME}-quit")
}

/// Asks the running overlay to quit. False when none is running.
pub fn ask_to_quit() -> bool {
    ask_to_quit_at(&quit_name())
}

fn ask_to_quit_at(name: &str) -> bool {
    // SAFETY: plain calls; the last error is read right after the call it belongs to.
    unsafe {
        let Ok(event) = CreateEventW(None, false, false, &HSTRING::from(name)) else { return false };
        let running = GetLastError() == ERROR_ALREADY_EXISTS;
        if running {
            let _ = SetEvent(event);
        }
        let _ = CloseHandle(event);
        running
    }
}

/// Calls `quit` when another copy is started with `QUIT`.
pub fn watch_quit(quit: impl Fn() + Send + 'static) {
    watch_quit_at(&quit_name(), quit);
}

fn watch_quit_at(name: &str, quit: impl Fn() + Send + 'static) {
    // SAFETY: the event is kept open for as long as the app runs.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, &HSTRING::from(name)) }) else { return };
    let event = event.0 as isize;
    let _ = std::thread::Builder::new().name("instance-quit".into()).spawn(move || {
        // SAFETY: waits on a handle that stays open for as long as the app runs.
        if unsafe { WaitForSingleObject(HANDLE(event as *mut _), INFINITE) } == WAIT_OBJECT_0 {
            quit();
        }
    });
}

/// A copy of the app started by the app itself (Restart) waits here until the old one is gone.
pub const RESTARTED: &str = "--restarted";

/// Claims, waiting up to a few seconds for the old one after a restart.
pub fn claim_at_start() -> bool {
    if !std::env::args().any(|arg| arg == RESTARTED) {
        return INSTANCE.claim();
    }
    for _ in 0..100 {
        if INSTANCE.claim() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // The old one doesn't go away: start anyway, since a restart was asked for.
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn quit_is_asked_of_the_running_one_only() {
        let name = format!(r"Local\MusicOverlayerRust-test-quit-{}", std::process::id());
        assert!(!ask_to_quit_at(&name), "none is running yet");
        let (tx, asked) = mpsc::channel();
        watch_quit_at(&name, move || {
            let _ = tx.send(());
        });
        assert!(ask_to_quit_at(&name));
        assert!(asked.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    #[test]
    fn a_second_one_only_wakes_the_first() {
        let name = format!(r"Local\MusicOverlayerRust-test-{}", std::process::id());
        let (first, second) = (Instance(Mutex::new(None)), Instance(Mutex::new(None)));
        assert!(first.claim_as(&name));
        let (tx, shown) = mpsc::channel();
        first.watch(move || {
            let _ = tx.send(());
        });
        assert!(shown.recv_timeout(Duration::from_millis(100)).is_err(), "nobody asked yet");
        for _ in 0..2 {
            assert!(!second.claim_as(&name));
            shown.recv_timeout(Duration::from_secs(3)).expect("the first wasn't asked to show");
        }
    }
}
