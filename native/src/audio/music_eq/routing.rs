//! Sends apps' sound to another output device, the way Windows Settings > Sound > Volume
//! mixer does: that's how only the music app (or the apps picked) gets equalized. Ported from AudioRouting in
//! resources/media-native.cs.
//!
//! Windows' own per-app output setting isn't a documented API (EarTrumpet and SoundSwitch use it
//! too). Its factory is an IInspectable whose first 19 methods after IInspectable's own come
//! before the ones used here; the order must not change. Two interface ids: one from Windows 10
//! 21H2 (build 21390) on, one before.

use std::collections::HashMap;
use std::ffi::c_void;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, Interface};

use super::sessions::Sessions;

const CLASS_NAME: &str = "Windows.Media.Internal.AudioPolicyConfig";
const DEVICE_PREFIX: &str = r"\\?\SWD#MMDEVAPI#";
const RENDER_SUFFIX: &str = "#{e6327cad-dcec-4949-ae8a-991e976a79d2}";
/// eRender.
const RENDER_FLOW: i32 = 0;
/// IUnknown (3) and IInspectable (3), then 19 methods not used here.
const SET_SLOT: usize = 6 + 19;
#[cfg(test)]
const GET_SLOT: usize = SET_SLOT + 1;

/// The interface on Windows 10 21H2 and later.
#[repr(transparent)]
#[derive(Clone)]
struct PolicyConfig21H2(IUnknown);
// SAFETY: only used to ask the factory for this interface id; its methods are called through
// the vtable slots above, with the layout the C# declares.
unsafe impl Interface for PolicyConfig21H2 {
    type Vtable = IUnknown_Vtbl;
    const IID: GUID = GUID::from_u128(0xab3d4648_e242_459f_b02f_541c70306324);
}

/// The same interface on Windows 10 before build 21390 (this includes 19045, 22H2 of Windows 10).
#[repr(transparent)]
#[derive(Clone)]
struct PolicyConfigDownlevel(IUnknown);
// SAFETY: as above.
unsafe impl Interface for PolicyConfigDownlevel {
    type Vtable = IUnknown_Vtbl;
    const IID: GUID = GUID::from_u128(0x2a59116d_6c4f_45e0_a74f_707e3fef9258);
}

type SetFn = unsafe extern "system" fn(*mut c_void, u32, i32, i32, *mut c_void) -> HRESULT;
#[cfg(test)]
type GetFn = unsafe extern "system" fn(*mut c_void, u32, i32, i32, *mut *mut c_void) -> HRESULT;

struct Factory {
    object: IUnknown,
    variant: &'static str,
}

impl Factory {
    fn slot(&self, index: usize) -> *const c_void {
        // SAFETY: the object is a live COM interface; its vtable has at least GET_SLOT + 1
        // entries on every Windows that hands out either interface id.
        unsafe {
            let vtable = *(self.object.as_raw() as *const *const *const c_void);
            *vtable.add(index)
        }
    }

    fn set(&self, pid: u32, role: i32, device: &HSTRING) -> HRESULT {
        // SAFETY: the slot's signature is SetPersistedDefaultAudioEndpoint(UINT, EDataFlow,
        // ERole, HSTRING); an empty HSTRING is a null pointer, which means "the default".
        unsafe {
            let set: SetFn = std::mem::transmute(self.slot(SET_SLOT));
            set(self.object.as_raw(), pid, RENDER_FLOW, role, std::mem::transmute_copy(device))
        }
    }

    #[cfg(test)]
    fn get(&self, pid: u32, role: i32) -> Option<String> {
        let mut value = HSTRING::new();
        // SAFETY: GetPersistedDefaultAudioEndpoint(UINT, EDataFlow, ERole, HSTRING*); HSTRING is
        // a transparent handle, so the one written lands in `value`, which frees it.
        let hr = unsafe {
            let get: GetFn = std::mem::transmute(self.slot(GET_SLOT));
            get(self.object.as_raw(), pid, RENDER_FLOW, role, &mut value as *mut HSTRING as *mut *mut c_void)
        };
        (hr.is_ok() && !value.is_empty()).then(|| value.to_string_lossy())
    }
}

struct Routed {
    app: String,
    endpoint: String,
    /// Keeps the process id from being reused, so the route can still be undone right after the
    /// app quits.
    handle: Option<HANDLE>,
}

#[derive(Default)]
pub struct Routing {
    factory: Option<Factory>,
    tried: bool,
    /// Process id -> what was routed.
    routed: HashMap<u32, Routed>,
    pub last_error: Option<String>,
}

/// "\\?\SWD#MMDEVAPI#{0.0.0.00000000}.{guid}#{...}" -> "{0.0.0.00000000}.{guid}".
#[cfg(test)]
pub fn endpoint_of_path(path: &str) -> String {
    let id = path.strip_prefix(DEVICE_PREFIX).unwrap_or(path);
    match id.find('#') {
        Some(at) if at > 0 => id[..at].to_string(),
        _ => id.to_string(),
    }
}

impl Routing {
    /// Whether this Windows lets apps choose another app's output device.
    pub fn available(&mut self) -> bool {
        if self.factory.is_some() {
            return true;
        }
        if self.tried {
            return false;
        }
        self.tried = true;
        let name = HSTRING::from(CLASS_NAME);
        // SAFETY: asking Windows for an activation factory by interface id.
        let modern = unsafe { RoGetActivationFactory::<PolicyConfig21H2>(&name) };
        if let Ok(factory) = modern {
            self.factory = Some(Factory { object: factory.0, variant: "21H2" });
            self.found();
            return true;
        }
        // SAFETY: as above.
        let older = unsafe { RoGetActivationFactory::<PolicyConfigDownlevel>(&name) };
        match older {
            Ok(factory) => {
                self.factory = Some(Factory { object: factory.0, variant: "pre-21H2" });
                self.found();
                true
            }
            Err(_) => {
                self.last_error = Some("this version of Windows doesn't let apps choose another app's output device".into());
                false
            }
        }
    }

    /// "21H2" or "pre-21H2": which interface this Windows answered to ("" when none).
    #[cfg(test)]
    pub fn variant(&self) -> &'static str {
        self.factory.as_ref().map_or("", |f| f.variant)
    }

    fn found(&self) {
        if let Some(factory) = &self.factory {
            eprintln!("[music-eq] per-app output devices: the {} interface", factory.variant);
        }
    }

    /// Sends a process's sound to an output device (an endpoint id), or back to the default
    /// (None). Both roles, as Windows' own settings page does: console and multimedia.
    fn set(&self, pid: u32, endpoint: Option<&str>) -> HRESULT {
        let Some(factory) = &self.factory else { return HRESULT(-1) };
        let device = match endpoint {
            Some(id) => HSTRING::from(format!("{DEVICE_PREFIX}{id}{RENDER_SUFFIX}")),
            None => HSTRING::new(),
        };
        let mut result = HRESULT(0);
        for role in 0..=1 {
            let hr = factory.set(pid, role, &device);
            if hr.is_err() {
                result = hr;
            }
        }
        result
    }

    /// The endpoint id a process is sent to (multimedia role), or None for the default.
    #[cfg(test)]
    pub fn device_of(&mut self, pid: u32) -> Option<String> {
        if !self.available() {
            return None;
        }
        self.factory.as_ref()?.get(pid, 1).map(|path| endpoint_of_path(&path))
    }

    /// Sends the app's sound to the device; other apps routed stay where they are. Returns how
    /// many of the app's processes are routed.
    pub fn route(&mut self, sessions: &mut Sessions, app: &str, endpoint: &str) -> usize {
        self.last_error = None;
        if app.is_empty() || endpoint.is_empty() || !self.available() {
            return 0;
        }
        let mut count = 0;
        for pid in sessions.process_ids(app) {
            // Never the overlay itself: its sound is the equalized copy.
            if pid == std::process::id() {
                continue;
            }
            if let Some(entry) = self.routed.get_mut(&pid) {
                // The same process under another id ("Spotify.exe", "spotify.exe"): now this one's.
                entry.app = app.to_string();
                count += 1;
                continue;
            }
            let hr = self.set(pid, Some(endpoint));
            if hr.is_err() {
                self.last_error = Some(format!("Windows refused to move the app's sound (0x{:08X})", hr.0 as u32));
                // One of the two roles may have gone through: never leave half a route behind.
                let _ = self.set(pid, None);
                continue;
            }
            // SAFETY: opening a handle that's closed when the route is undone.
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok();
            self.routed.insert(pid, Routed { app: app.to_string(), endpoint: endpoint.to_string(), handle });
            count += 1;
        }
        count
    }

    /// Sends the app's sound back to the default device: the processes routed in this run, and
    /// any running process an earlier run routed. Returns how many processes changed, and
    /// whether a process routed in this run and still running couldn't be sent back (it stays
    /// listed, to be tried again).
    pub fn unroute(&mut self, sessions: &mut Sessions, app: &str) -> (usize, bool) {
        if app.is_empty() || !self.available() {
            return (0, false);
        }
        let mut count = 0;
        let mut failed = false;
        let done: Vec<u32> = self.routed.iter().filter(|(_, r)| r.app == app).map(|(pid, _)| *pid).collect();
        for pid in &done {
            if self.set(*pid, None).is_ok() {
                count += 1;
            } else if self.routed.get(pid).and_then(|r| r.handle).is_some_and(|handle| {
                // SAFETY: polling a handle this module owns.
                let state = unsafe { WaitForSingleObject(handle, 0) };
                state != WAIT_OBJECT_0
            }) {
                failed = true;
                continue;
            }
            if let Some(Routed { handle: Some(handle), .. }) = self.routed.remove(pid) {
                // SAFETY: the handle was opened by route() and is closed once.
                let _ = unsafe { CloseHandle(handle) };
            }
        }
        // Every process of the app, with an audio session or not: resetting one that was never
        // routed changes nothing, and missing one leaves the app silent on the cable.
        let mut others = sessions.process_ids(app);
        let by_name = super::sessions::all_process_ids(app, sessions.is_exact(app));
        crate::log::log(
            "routing",
            &format!("unroute {app}: {} routed this run, {} with sound, {} running", done.len(), others.len(), by_name.len()),
        );
        for pid in by_name {
            if !others.contains(&pid) {
                others.push(pid);
            }
        }
        for pid in others {
            if !done.contains(&pid) && self.set(pid, None).is_ok() {
                count += 1;
            }
        }
        (count, failed)
    }

    /// Everything routed in this run back to the default. Also the apps that couldn't be.
    pub fn unroute_all(&mut self, sessions: &mut Sessions) -> (usize, Vec<String>) {
        let mut apps: Vec<String> = Vec::new();
        for entry in self.routed.values() {
            if !apps.contains(&entry.app) {
                apps.push(entry.app.clone());
            }
        }
        let mut count = 0;
        let mut failed = Vec::new();
        for app in apps {
            let (n, refused) = self.unroute(sessions, &app);
            count += n;
            if refused {
                failed.push(app);
            }
        }
        (count, failed)
    }

    /// Apps whose routed process has quit since the last call. Their route is undone while the
    /// process id is still reserved by the handle, so the app starts on the default device next
    /// time.
    pub fn take_exited(&mut self) -> Vec<String> {
        let mut exited = Vec::new();
        let mut done = Vec::new();
        for (pid, entry) in &self.routed {
            let Some(handle) = entry.handle else { continue };
            // SAFETY: polling a handle this module owns.
            if unsafe { WaitForSingleObject(handle, 0) } != WAIT_OBJECT_0 {
                continue;
            }
            let _ = self.set(*pid, None);
            // SAFETY: closed once; the entry is removed below.
            let _ = unsafe { CloseHandle(handle) };
            done.push(*pid);
            if !exited.contains(&entry.app) {
                exited.push(entry.app.clone());
            }
        }
        for pid in done {
            self.routed.remove(&pid);
        }
        exited
    }

    /// The endpoint id this run sent the process to, or None.
    pub fn endpoint_of(&self, pid: u32) -> Option<String> {
        self.routed.get(&pid).map(|r| r.endpoint.clone())
    }
}

impl Drop for Routing {
    fn drop(&mut self) {
        for entry in self.routed.values() {
            if let Some(handle) = entry.handle {
                // SAFETY: handles this module opened, closed once.
                let _ = unsafe { CloseHandle(handle) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_ids_from_device_paths() {
        let id = "{0.0.0.00000000}.{8b2a1c3d-0000-4000-8000-123456789abc}";
        assert_eq!(endpoint_of_path(&format!("{DEVICE_PREFIX}{id}{RENDER_SUFFIX}")), id);
        assert_eq!(endpoint_of_path(id), id);
    }
}
