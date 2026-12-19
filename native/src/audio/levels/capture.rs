//! Loopback capture of the default output device: what the PC is playing, as mono samples.
//! Shared mode, polled: the reads come every 10 ms or so, and nothing runs while closed.

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, IAudioCaptureClient, IAudioClient,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};

/// The capture's own buffer: plenty for reads every 10-20 ms (the system timer can be coarse).
const BUFFER_HNS: i64 = 2_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SampleKind {
    F32,
    I16,
    I24,
    I32,
}

/// The default output device's id, to notice when another one becomes the default.
pub fn default_device_id(enumerator: &IMMDeviceEnumerator) -> Option<String> {
    unsafe {
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let id = device.GetId().ok()?;
        let text = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as *const _));
        text
    }
}

pub fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

pub struct Loopback {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    pub device_id: String,
    pub sample_rate: u32,
    channels: usize,
    kind: SampleKind,
    block_align: usize,
}

impl Loopback {
    /// Opens and starts the loopback of the default output device (COM must be set up on this
    /// thread).
    pub fn open(enumerator: &IMMDeviceEnumerator) -> windows::core::Result<Loopback> {
        unsafe {
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let device_id = {
                let id = device.GetId()?;
                let text = id.to_string().unwrap_or_default();
                CoTaskMemFree(Some(id.0 as *const _));
                text
            };
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = client.GetMixFormat()?;
            let described = describe(format);
            let result = client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, BUFFER_HNS, 0, format, None);
            CoTaskMemFree(Some(format as *const _));
            result?;
            let (sample_rate, channels, kind, block_align) = described.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Loopback { client, capture, device_id, sample_rate, channels, kind, block_align })
        }
    }

    /// Everything captured since the last read, mixed down to mono and appended to `out`.
    /// Silent packets come as zeros. Err when the device went away.
    pub fn read(&self, out: &mut Vec<f32>) -> windows::core::Result<()> {
        unsafe {
            loop {
                let pending = self.capture.GetNextPacketSize()?;
                if pending == 0 {
                    return Ok(());
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let frames_n = frames as usize;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    out.extend(std::iter::repeat_n(0.0, frames_n));
                } else {
                    let bytes = std::slice::from_raw_parts(data, frames_n * self.block_align);
                    self.mix_down(bytes, out);
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
    }

    /// The left and right channels averaged, as the analyser mixes a stereo stream down (and as
    /// the browser's own loopback hands it over); further channels are left out.
    fn mix_down(&self, bytes: &[u8], out: &mut Vec<f32>) {
        let size = self.block_align / self.channels.max(1);
        let sample = |frame: &[u8], channel: usize| -> f32 {
            let at = &frame[channel * size..];
            match self.kind {
                SampleKind::F32 => f32::from_le_bytes([at[0], at[1], at[2], at[3]]),
                SampleKind::I16 => f32::from(i16::from_le_bytes([at[0], at[1]])) / 32768.0,
                SampleKind::I24 => (i32::from_le_bytes([0, at[0], at[1], at[2]]) >> 8) as f32 / 8_388_608.0,
                SampleKind::I32 => i32::from_le_bytes([at[0], at[1], at[2], at[3]]) as f32 / 2_147_483_648.0,
            }
        };
        for frame in bytes.chunks_exact(self.block_align) {
            let value = if self.channels >= 2 { 0.5 * (sample(frame, 0) + sample(frame, 1)) } else { sample(frame, 0) };
            out.push(if value.is_finite() { value } else { 0.0 });
        }
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Sample rate, channels, sample type and bytes per frame of a mix format we can read.
unsafe fn describe(format: *const WAVEFORMATEX) -> Option<(u32, usize, SampleKind, usize)> {
    if format.is_null() {
        return None;
    }
    let base = unsafe { std::ptr::read_unaligned(format) };
    let tag = u32::from(base.wFormatTag);
    let bits = base.wBitsPerSample;
    let float = if tag == WAVE_FORMAT_EXTENSIBLE && base.cbSize >= 22 {
        let extended = unsafe { std::ptr::read_unaligned(format as *const WAVEFORMATEXTENSIBLE) };
        let sub = extended.SubFormat;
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
    let channels = usize::from(base.nChannels);
    let block_align = usize::from(base.nBlockAlign);
    let size = block_align / channels.max(1);
    let kind = match (float, bits, size) {
        (true, 32, 4) => SampleKind::F32,
        (false, 16, 2) => SampleKind::I16,
        (false, 24, 3) => SampleKind::I24,
        (false, _, 4) => SampleKind::I32,
        _ => return None,
    };
    (channels > 0 && base.nSamplesPerSec > 0).then_some((base.nSamplesPerSec, channels, kind, block_align))
}
