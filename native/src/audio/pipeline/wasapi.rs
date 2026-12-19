//! The audio thread: WASAPI shared-mode capture from VB-CABLE's "CABLE Output", the processing,
//! and playback on the default output device. One thread, woken by the capture side every
//! device period (10 ms); the playback side is written as sound arrives and kept near a target
//! fill by nudging the resampler's ratio.
use super::dsp::Chain;
use super::resample::Resampler;
use super::Shared;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, FILETIME, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, STGM_READ};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, GetCurrentThread, GetThreadTimes, WaitForSingleObject,
};
use windows::core::{HRESULT, PWSTR, w};

/// VB-CABLE's recording side, and its playback sides (never a place to send the result).
pub const CABLE_OUTPUT: &str = "cable output";
const CABLE_INPUTS: [&str; 2] = ["cable input", "cable in 16ch"];
/// 100 ns units.
const CAPTURE_BUFFER_HNS: i64 = 300_000;
/// Room for the 40 ms target below (it's capped at half the buffer).
const RENDER_BUFFER_HNS: i64 = 1_000_000;
/// The playback buffer is kept this full right after each write: one capture period (10 ms) is
/// played before the next write, which leaves about 30 ms to ride out a late wake-up. The cable
/// and the speakers tick on their own clocks, so two periods of one sometimes fall into one of
/// the other; 25 ms wasn't enough room for that and gave a short gap every second or so.
const TARGET_FILL_S: f64 = 0.04;
/// How often gaps and skips are written to the log (only when there were some).
const GLITCH_REPORT: Duration = Duration::from_secs(30);
/// The playback device is checked this often (a new default means building the path again).
const DEVICE_CHECK: Duration = Duration::from_millis(500);
/// This long without a packet from the cable: something is wrong; build the path again.
const STALL: Duration = Duration::from_secs(2);
/// After this long of nothing but digital silence, the processing is skipped altogether.
const IDLE_AFTER_S: f64 = 0.5;
/// Ratio nudging: proportional gain, integral time, and the most it may correct.
const DRIFT_KP: f64 = 0.004;
const DRIFT_TI_S: f64 = 8.0;
const DRIFT_MAX: f64 = 0.003;

pub enum Exit {
    /// Asked to stop.
    Stopped,
    /// The device changed or went away: open again.
    Rebuild,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SampleKind {
    F32,
    I16,
    I24,
    I32,
}

#[derive(Clone, Copy, Debug)]
struct Format {
    kind: SampleKind,
    channels: usize,
    rate: u32,
    block: usize,
}

impl Format {
    /// # Safety
    /// `ptr` must point to a WAVEFORMATEX (or WAVEFORMATEXTENSIBLE when it says so).
    unsafe fn read(ptr: *const WAVEFORMATEX) -> Option<Format> {
        let base = unsafe { ptr.read_unaligned() };
        let bits = base.wBitsPerSample;
        let tag = base.wFormatTag as u32;
        let float = if tag == WAVE_FORMAT_EXTENSIBLE && base.cbSize >= 22 {
            let ext = unsafe { (ptr as *const WAVEFORMATEXTENSIBLE).read_unaligned() };
            let sub = ext.SubFormat;
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
                true
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
                false
            } else {
                return None;
            }
        } else if tag == WAVE_FORMAT_IEEE_FLOAT {
            true
        } else if tag == WAVE_FORMAT_PCM {
            false
        } else {
            return None;
        };
        let kind = match (float, bits) {
            (true, 32) => SampleKind::F32,
            (false, 16) => SampleKind::I16,
            (false, 24) => SampleKind::I24,
            // 24 valid bits in a 32-bit container read the same as 32-bit samples.
            (false, 32) => SampleKind::I32,
            _ => return None,
        };
        let channels = base.nChannels as usize;
        let block = base.nBlockAlign as usize;
        if channels == 0 || block < channels * bits as usize / 8 || base.nSamplesPerSec == 0 {
            return None;
        }
        Some(Format { kind, channels, rate: base.nSamplesPerSec, block })
    }

    fn bytes_per_sample(&self) -> usize {
        self.block / self.channels
    }
}

/// Reads one sample of `kind` at `p`.
#[inline]
unsafe fn read_sample(kind: SampleKind, p: *const u8) -> f32 {
    unsafe {
        match kind {
            SampleKind::F32 => (p as *const f32).read_unaligned(),
            SampleKind::I16 => (p as *const i16).read_unaligned() as f32 / 32768.0,
            SampleKind::I24 => {
                let v = (*p as i32) | ((*p.add(1) as i32) << 8) | ((*p.add(2) as i8 as i32) << 16);
                v as f32 / 8_388_608.0
            }
            SampleKind::I32 => (p as *const i32).read_unaligned() as f32 / 2_147_483_648.0,
        }
    }
}

#[inline]
unsafe fn write_sample(kind: SampleKind, p: *mut u8, v: f32) {
    let v = if v.is_finite() { v } else { 0.0 };
    unsafe {
        match kind {
            SampleKind::F32 => (p as *mut f32).write_unaligned(v),
            SampleKind::I16 => (p as *mut i16).write_unaligned((v.clamp(-1.0, 1.0) * 32767.0).round() as i16),
            SampleKind::I24 => {
                let i = (v.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
                *p = i as u8;
                *p.add(1) = (i >> 8) as u8;
                *p.add(2) = (i >> 16) as u8;
            }
            SampleKind::I32 => (p as *mut i32).write_unaligned((v.clamp(-1.0, 1.0) as f64 * 2_147_483_647.0).round() as i32),
        }
    }
}

struct Com;
impl Com {
    fn init() -> Com {
        // SAFETY: balanced by CoUninitialize in Drop, on this thread.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        Com
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: matches the CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
}

struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn pwstr_to_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: a COM-allocated, NUL-terminated string we now own.
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn friendly_name(device: &IMMDevice) -> String {
    // SAFETY: plain COM calls; the PROPVARIANT is cleared after use.
    unsafe {
        let Ok(store) = device.OpenPropertyStore(STGM_READ) else { return String::new() };
        let Ok(mut value) = store.GetValue(&PKEY_Device_FriendlyName) else { return String::new() };
        let name = PropVariantToStringAlloc(&value).map(pwstr_to_string).unwrap_or_default();
        let _ = PropVariantClear(&mut value);
        name
    }
}

fn device_id(device: &IMMDevice) -> String {
    // SAFETY: plain COM call.
    unsafe { device.GetId().map(pwstr_to_string).unwrap_or_default() }
}

fn enumerator() -> Result<IMMDeviceEnumerator, String> {
    // SAFETY: COM is initialised on this thread.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(|e| format!("Windows audio isn't available ({}).", e.message()))
}

/// The active recording device whose name has "CABLE Output" in it.
fn find_cable(enumerator: &IMMDeviceEnumerator) -> Option<IMMDevice> {
    // SAFETY: plain COM calls.
    unsafe {
        let devices = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE).ok()?;
        let count = devices.GetCount().ok()?;
        (0..count).filter_map(|i| devices.Item(i).ok()).find(|d| friendly_name(d).to_lowercase().contains(CABLE_OUTPUT))
    }
}

/// Whether "CABLE Output" is there right now.
pub fn cable_present() -> bool {
    let _com = Com::init();
    enumerator().ok().is_some_and(|e| find_cable(&e).is_some())
}

fn default_output(enumerator: &IMMDeviceEnumerator) -> Option<IMMDevice> {
    // SAFETY: plain COM call.
    unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()
}

/// A started shared-mode stream on one device.
struct Stream {
    client: IAudioClient,
    format: Format,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: stopping a client we started; harmless if it never was.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

fn open_client(device: &IMMDevice, flags: u32, buffer_hns: i64) -> Result<Stream, windows::core::Error> {
    // SAFETY: COM calls; the mix format is freed once Initialize has copied it.
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let mix = client.GetMixFormat()?;
        let format = Format::read(mix);
        let result = match format {
            Some(_) => client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buffer_hns, 0, mix, None),
            None => Err(windows::core::Error::new(HRESULT(0x88890008_u32 as i32), "unsupported sample format")),
        };
        CoTaskMemFree(Some(mix as *const _));
        result?;
        Ok(Stream { client, format: format.unwrap_or(Format { kind: SampleKind::F32, channels: 2, rate: 48000, block: 8 }) })
    }
}

fn cable_error(e: &windows::core::Error) -> String {
    if e.code() == E_ACCESSDENIED {
        return "Windows blocks apps from using recording devices, and VB-CABLE counts as one. Turn on Settings → Privacy → Microphone → Let desktop apps access your microphone.".into();
    }
    if e.code() == AUDCLNT_E_DEVICE_IN_USE {
        return "VB-CABLE's \"CABLE Output\" is in use by another app that keeps it to itself.".into();
    }
    format!("Couldn't open VB-CABLE's \"CABLE Output\" ({}).", e.message())
}

fn invalidated(e: &windows::core::Error) -> bool {
    let code = e.code();
    code == AUDCLNT_E_DEVICE_INVALIDATED || code == AUDCLNT_E_RESOURCES_INVALIDATED || code == AUDCLNT_E_SERVICE_NOT_RUNNING
}

/// Everything open and running.
struct Path {
    capture: Stream,
    capture_client: IAudioCaptureClient,
    render: Stream,
    render_client: IAudioRenderClient,
    render_frames: u32,
    render_id: String,
    event: Event,
}

fn open(enumerator: &IMMDeviceEnumerator) -> Result<Path, String> {
    let cable = find_cable(enumerator).ok_or("VB-CABLE's \"CABLE Output\" isn't there. If you just installed it, restart Windows.")?;
    let output = default_output(enumerator).ok_or("There's no playback device to play the music on.")?;
    let output_name = friendly_name(&output).to_lowercase();
    // The cable as the default output would send the equalized music back into itself.
    if CABLE_INPUTS.iter().any(|c| output_name.contains(c)) {
        return Err("Windows plays everything into VB-CABLE. Choose your speakers or headphones as the default output device.".into());
    }
    let capture = open_client(&cable, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, CAPTURE_BUFFER_HNS).map_err(|e| cable_error(&e))?;
    let render = open_client(&output, 0, RENDER_BUFFER_HNS).map_err(|e| format!("Couldn't open the playback device ({}).", e.message()))?;
    // SAFETY: COM calls on clients initialised above; the event outlives the capture client
    // (both live in Path, and the streams are stopped before the handle is closed).
    unsafe {
        let event = Event(CreateEventW(None, false, false, None).map_err(|e| e.message())?);
        capture.client.SetEventHandle(event.0).map_err(|e| cable_error(&e))?;
        let capture_client: IAudioCaptureClient = capture.client.GetService().map_err(|e| cable_error(&e))?;
        let render_client: IAudioRenderClient = render.client.GetService().map_err(|e| e.message())?;
        let render_frames = render.client.GetBufferSize().map_err(|e| e.message())?;
        Ok(Path { capture, capture_client, render, render_client, render_frames, render_id: device_id(&output), event })
    }
}

/// Thread CPU time so far (user + kernel).
fn thread_cpu() -> Duration {
    let mut t = [FILETIME::default(); 4];
    // SAFETY: the pseudo-handle of this thread, and four FILETIMEs to fill.
    let ok = unsafe { GetThreadTimes(GetCurrentThread(), &mut t[0], &mut t[1], &mut t[2], &mut t[3]) }.is_ok();
    if !ok {
        return Duration::ZERO;
    }
    let ticks = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    Duration::from_nanos((ticks(t[2]) + ticks(t[3])) * 100)
}

/// The thread's body, for one start of the path. Exits when the session moves on.
pub fn thread_main(shared: Arc<Shared>, session: u64) {
    let _com = Com::init();
    // Pro Audio scheduling: the wake-ups stay on time when the machine is busy.
    let mut task = 0u32;
    // SAFETY: registers this thread with MMCSS; reverted below.
    let mmcss = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) }.ok();
    let alive = || shared.session.load(Ordering::SeqCst) == session;
    shared.dropouts.store(0, Ordering::Relaxed);
    while alive() {
        let opened = enumerator().and_then(|e| open(&e).map(|p| (e, p)));
        match opened {
            Ok((enumerator, path)) => {
                match run(&shared, session, &enumerator, path) {
                    Exit::Stopped => break,
                    Exit::Rebuild => continue,
                    Exit::Failed(message) => {
                        shared.report(session, false, Some(message));
                        wait_retry(&alive);
                    }
                }
            }
            Err(message) => {
                shared.report(session, false, Some(message));
                wait_retry(&alive);
            }
        }
    }
    shared.report(session, false, None);
    if let Some(handle) = mmcss {
        // SAFETY: the handle from AvSetMmThreadCharacteristicsW above.
        unsafe {
            let _ = AvRevertMmThreadCharacteristics(handle);
        }
    }
}

/// Waits before trying again (3 s), giving up early when asked to stop.
fn wait_retry(alive: &dyn Fn() -> bool) {
    for _ in 0..30 {
        if !alive() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn run(shared: &Shared, session: u64, enumerator: &IMMDeviceEnumerator, path: Path) -> Exit {
    match stream(shared, session, enumerator, &path) {
        Ok(exit) => exit,
        Err(e) if invalidated(&e) => Exit::Rebuild,
        Err(e) => Exit::Failed(format!("The music's audio path stopped ({}).", e.message())),
    }
}

fn stream(shared: &Shared, session: u64, enumerator: &IMMDeviceEnumerator, path: &Path) -> windows::core::Result<Exit> {
    let cf = path.capture.format;
    let rf = path.render.format;
    let channels = cf.channels.min(2);
    let mut chain = Chain::new(cf.rate as f64, channels);
    let mut resampler = Resampler::new(cf.rate as f64, rf.rate as f64, channels);
    let target = ((TARGET_FILL_S * rf.rate as f64) as u32).min(path.render_frames / 2);

    // Settings as they are now, without gliding in from flat.
    let mut seen = shared.changes.load(Ordering::SeqCst);
    let (eq, mut applied) = shared.wanted();
    chain.jump_eq(&eq);
    if chain.set_levels(&applied).loud {
        shared.loud(session);
    }
    chain.settle();
    shared.set_makeup(chain.makeup());

    let mut planar: Vec<Vec<f32>> = vec![Vec::with_capacity(4096); channels];
    let mut out: Vec<Vec<f32>> = vec![Vec::with_capacity(4096); channels];

    // SAFETY (whole block): WASAPI buffer calls on clients we own, each GetBuffer paired with
    // ReleaseBuffer, and the buffers only touched within their stated sizes.
    unsafe {
        // Start with the target fill of silence, so the first late wake-up doesn't starve it.
        path.render_client.GetBuffer(target)?;
        path.render_client.ReleaseBuffer(target, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        path.render.client.Start()?;
        path.capture.client.Start()?;
        shared.report(session, true, None);

        let mut fill_avg = target as f64;
        let mut integral = 0.0f64;
        let mut silent_frames = 0usize;
        let idle_after = (IDLE_AFTER_S * cf.rate as f64) as usize;
        let mut idle = false;
        let mut last_packet = Instant::now();
        let mut last_device_check = Instant::now();
        let mut last_cpu_report = Instant::now();
        let mut last_glitch_report = Instant::now();
        let mut gaps = 0u32;
        let mut skips = 0u32;

        loop {
            let woke = WaitForSingleObject(path.event.0, 100) == WAIT_OBJECT_0;
            if shared.session.load(Ordering::SeqCst) != session {
                return Ok(Exit::Stopped);
            }
            // New settings from the UI thread.
            let changes = shared.changes.load(Ordering::SeqCst);
            if changes != seen {
                seen = changes;
                let (eq, new_levels) = shared.wanted();
                chain.set_eq(&eq);
                // The make-up gain is only looked at again when the controller asks for
                // something new, so a drop after a loud cable sticks until then.
                if new_levels != applied {
                    applied = new_levels;
                    if chain.set_levels(&new_levels).loud {
                        shared.loud(session);
                    }
                }
                shared.set_makeup(chain.makeup());
            }
            if last_device_check.elapsed() >= DEVICE_CHECK {
                last_device_check = Instant::now();
                match default_output(enumerator) {
                    Some(d) if device_id(&d) == path.render_id => {}
                    _ => return Ok(Exit::Rebuild),
                }
            }
            if last_glitch_report.elapsed() >= GLITCH_REPORT {
                last_glitch_report = Instant::now();
                if gaps + skips > 0 {
                    crate::log::log("audio", &format!("{gaps} gaps and {skips} skips in the equalizer's sound in the last 30 s"));
                    gaps = 0;
                    skips = 0;
                }
            }
            if last_cpu_report.elapsed() >= Duration::from_millis(500) {
                last_cpu_report = Instant::now();
                shared.cpu_ns.store(thread_cpu().as_nanos() as u64, Ordering::Relaxed);
            }
            if !woke {
                if last_packet.elapsed() > STALL {
                    return Ok(Exit::Rebuild);
                }
                continue;
            }

            // Everything the cable has for us.
            let mut frames_in = 0usize;
            for p in planar.iter_mut() {
                p.clear();
            }
            let mut all_zero = true;
            loop {
                let next = path.capture_client.GetNextPacketSize()?;
                if next == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                path.capture_client.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let n = frames as usize;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
                let bps = cf.bytes_per_sample();
                for (c, p) in planar.iter_mut().enumerate() {
                    if silent {
                        p.resize(p.len() + n, 0.0);
                        continue;
                    }
                    p.reserve(n);
                    let src = c.min(cf.channels - 1);
                    for i in 0..n {
                        let v = read_sample(cf.kind, data.add(i * cf.block + src * bps));
                        all_zero &= v == 0.0;
                        p.push(v);
                    }
                }
                path.capture_client.ReleaseBuffer(frames)?;
                frames_in += n;
            }
            if frames_in == 0 {
                continue;
            }
            last_packet = Instant::now();

            // Digital silence for a while: nothing to process, just keep the speakers fed.
            if all_zero {
                silent_frames += frames_in;
            } else {
                silent_frames = 0;
            }
            let was_idle = idle;
            idle = silent_frames >= idle_after;
            if idle != was_idle {
                shared.idle.store(idle, Ordering::Relaxed);
            }
            if idle && !was_idle {
                chain.clear();
                chain.settle();
                resampler.reset();
            }

            let padding = path.render.client.GetCurrentPadding()?;
            let space = path.render_frames.saturating_sub(padding);
            if idle {
                // Back up to the target fill: what the speakers played since the last time.
                let n = target.saturating_sub(padding).min(space);
                if n > 0 {
                    path.render_client.GetBuffer(n)?;
                    path.render_client.ReleaseBuffer(n, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                }
                fill_avg = target as f64;
                integral = 0.0;
                resampler.set_correction(1.0);
                continue;
            }

            if chain.process(&mut planar, frames_in).loud {
                shared.loud(session);
                shared.set_makeup(chain.makeup());
            }
            resampler.push(&planar, frames_in);

            // Way ahead (a burst from the cable): drop the excess input instead of lagging.
            let ahead = padding as f64 + resampler.pending() / resampler.nominal();
            if ahead > target as f64 * 4.0 + frames_in as f64 {
                resampler.skip((ahead - target as f64 * 1.5) * resampler.nominal());
                skips += 1;
            }

            for o in out.iter_mut() {
                o.clear();
            }
            let made = resampler.produce(&mut out, space as usize) as u32;
            let mut written = 0u32;
            // Ran dry (a very late wake-up): the speakers already heard a gap, so top up with
            // silence to the target to get the room back. A buffer that's only low is left to the
            // drift correction: silence written in front of the music would be a gap of its own.
            let gap = target.saturating_sub(padding + made).min(space.saturating_sub(made));
            if gap > 0 && padding == 0 {
                shared.dropouts.fetch_add(1, Ordering::Relaxed);
                gaps += 1;
                path.render_client.GetBuffer(gap)?;
                path.render_client.ReleaseBuffer(gap, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                written += gap;
            }
            if made > 0 {
                let buffer = path.render_client.GetBuffer(made)?;
                let rbps = rf.bytes_per_sample();
                for i in 0..made as usize {
                    let frame = buffer.add(i * rf.block);
                    for c in 0..rf.channels {
                        let v = if rf.channels == 1 {
                            if channels == 2 { (out[0][i] + out[1][i]) * 0.5 } else { out[0][i] }
                        } else if c < 2 {
                            out[c.min(channels - 1)][i]
                        } else {
                            // Like Web Audio's stereo-to-surround: the other speakers stay silent.
                            0.0
                        };
                        write_sample(rf.kind, frame.add(c * rbps), v);
                    }
                }
                path.render_client.ReleaseBuffer(made, 0)?;
                written += made;
            }

            // Drift: keep the fill (after writing) near the target by reading the input a hair
            // faster or slower. Filtered over about half a second; the integral finds the clocks'
            // real difference.
            let fill = (padding + written) as f64;
            let dt = frames_in as f64 / cf.rate as f64;
            fill_avg += (fill - fill_avg) * (dt / 0.5).min(1.0);
            let error = (fill_avg - target as f64) / target.max(1) as f64;
            integral = (integral + DRIFT_KP * error * dt / DRIFT_TI_S).clamp(-DRIFT_MAX, DRIFT_MAX);
            let correction = 1.0 + (DRIFT_KP * error + integral).clamp(-DRIFT_MAX, DRIFT_MAX);
            resampler.set_correction(correction);
        }
    }
}

/// For the live test: plays a faint tone into VB-CABLE's "CABLE Input" for `seconds`, so the
/// path has something other than silence to carry. Never touches the default devices.
#[cfg(test)]
pub fn tone_into_cable(seconds: f64, amplitude: f32) -> Result<(), String> {
    let _com = Com::init();
    let enumerator = enumerator()?;
    // SAFETY: plain COM calls, and the render buffer is written within its stated size.
    unsafe {
        let devices = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).map_err(|e| e.message())?;
        let count = devices.GetCount().map_err(|e| e.message())?;
        let device = (0..count)
            .filter_map(|i| devices.Item(i).ok())
            .find(|d| friendly_name(d).to_lowercase().contains("cable input"))
            .ok_or("no CABLE Input")?;
        let stream = open_client(&device, 0, 1_000_000).map_err(|e| e.message())?;
        let client: IAudioRenderClient = stream.client.GetService().map_err(|e| e.message())?;
        let size = stream.client.GetBufferSize().map_err(|e| e.message())?;
        let f = stream.format;
        let total = (seconds * f.rate as f64) as u64;
        let mut n = 0u64;
        stream.client.Start().map_err(|e| e.message())?;
        while n < total {
            let padding = stream.client.GetCurrentPadding().map_err(|e| e.message())?;
            let free = size - padding;
            if free > 0 {
                let buffer = client.GetBuffer(free).map_err(|e| e.message())?;
                for i in 0..free as usize {
                    let v = amplitude * (2.0 * std::f64::consts::PI * 440.0 * (n + i as u64) as f64 / f.rate as f64).sin() as f32;
                    for c in 0..f.channels {
                        write_sample(f.kind, buffer.add(i * f.block + c * f.bytes_per_sample()), v);
                    }
                }
                client.ReleaseBuffer(free, 0).map_err(|e| e.message())?;
                n += free as u64;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}
