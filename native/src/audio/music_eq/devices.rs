//! Output and recording devices: finds VB-CABLE's "CABLE Input" and "CABLE Output", and the bit
//! depth the cable carries. Ported from AudioDevices in resources/media-native.cs.
//! Needs COM on the calling thread.

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, EDataFlow, IMMDeviceEnumerator, MMDeviceEnumerator, PKEY_AudioEngine_DeviceFormat, eCapture, eRender,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Variant::{VT_BLOB, VT_LPWSTR};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;

const EXTENSIBLE_FORMAT: u16 = 0xFFFE;

pub struct Endpoint {
    pub id: String,
    pub name: String,
    /// Bits per sample of the format Windows uses with it (Sound settings > Advanced), 0 unknown.
    pub bits: u32,
}

pub fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
    // SAFETY: plain COM creation on a thread with COM initialized.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

/// A string COM allocated, copied, then freed.
pub fn take_pwstr(value: windows::core::PWSTR) -> String {
    if value.is_null() {
        return String::new();
    }
    // SAFETY: a valid, NUL-terminated string from COM, freed once here.
    unsafe {
        let text = value.to_string().unwrap_or_default();
        CoTaskMemFree(Some(value.0 as *const _));
        text
    }
}

/// Every active device of one direction (render: outputs, capture: recording devices).
fn endpoints(flow: EDataFlow, with_bits: bool) -> Result<Vec<Endpoint>, String> {
    let mut found = Vec::new();
    // SAFETY: COM calls on interfaces this function holds; failures are errors, not crashes.
    unsafe {
        let enumerator = enumerator().map_err(|e| e.message())?;
        let devices = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE).map_err(|e| e.message())?;
        let count = devices.GetCount().map_err(|e| e.message())?;
        for index in 0..count {
            let Ok(device) = devices.Item(index) else { continue };
            let Ok(id) = device.GetId() else { continue };
            let mut endpoint = Endpoint { id: take_pwstr(id), name: String::new(), bits: 0 };
            if let Ok(store) = device.OpenPropertyStore(STGM_READ) {
                endpoint.name = string_property(&store, &PKEY_Device_FriendlyName);
                if with_bits {
                    endpoint.bits = bits_of(&store);
                }
            }
            found.push(endpoint);
        }
    }
    Ok(found)
}

fn string_property(store: &IPropertyStore, key: &PROPERTYKEY) -> String {
    // SAFETY: the PROPVARIANT is read by its type tag and cleared once.
    unsafe {
        let Ok(mut value) = store.GetValue(key) else { return String::new() };
        let inner = &value.Anonymous.Anonymous;
        let text = if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
            inner.Anonymous.pwszVal.to_string().unwrap_or_default()
        } else {
            String::new()
        };
        let _ = PropVariantClear(&mut value as *mut PROPVARIANT);
        text
    }
}

/// Bits per sample of the device's format (a WAVEFORMATEX blob), or 0.
fn bits_of(store: &IPropertyStore) -> u32 {
    // SAFETY: the blob is read within its stated size, then the PROPVARIANT cleared once.
    unsafe {
        let Ok(mut value) = store.GetValue(&PKEY_AudioEngine_DeviceFormat) else { return 0 };
        let inner = &value.Anonymous.Anonymous;
        let bits = if inner.vt == VT_BLOB {
            let blob = inner.Anonymous.blob;
            if blob.pBlobData.is_null() {
                0
            } else {
                bits_of_format(std::slice::from_raw_parts(blob.pBlobData, blob.cbSize as usize))
            }
        } else {
            0
        };
        let _ = PropVariantClear(&mut value as *mut PROPVARIANT);
        bits
    }
}

/// Bits per sample in a WAVEFORMATEX(TENSIBLE): 24-bit sound in 32-bit slots says so in the
/// extensible part's valid bits.
pub fn bits_of_format(data: &[u8]) -> u32 {
    let word = |at: usize| data.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
    if data.len() < 16 {
        return 0;
    }
    let tag = word(0);
    let mut bits = word(14);
    let extra = if data.len() >= 18 { word(16) } else { 0 };
    if tag == EXTENSIBLE_FORMAT && extra >= 22 && data.len() >= 20 {
        let valid = word(18);
        if valid > 0 {
            bits = valid;
        }
    }
    u32::from(bits)
}

fn is_cable(name: &str, side: &str) -> bool {
    let name = name.to_lowercase();
    name.contains(&side.to_lowercase()) && name.contains("vb-audio")
}

/// Id of VB-CABLE's playback side ("CABLE Input"), or None when it isn't there.
pub fn find_cable_input() -> Result<Option<String>, String> {
    Ok(endpoints(eRender, false)?.into_iter().find(|e| is_cable(&e.name, "CABLE Input")).map(|e| e.id))
}

/// Whether VB-CABLE's recording side ("CABLE Output") is there.
#[cfg(test)]
pub fn find_cable_output() -> Result<Option<String>, String> {
    Ok(endpoints(eCapture, false)?.into_iter().find(|e| is_cable(&e.name, "CABLE Output")).map(|e| e.id))
}

/// Bits per sample VB-CABLE carries the sound in: the smaller of its two sides, usually 16 or
/// 24. 0 when a side is missing or unreadable.
pub fn cable_bits() -> u32 {
    let input = endpoints(eRender, true)
        .unwrap_or_default()
        .into_iter()
        .filter(|e| is_cable(&e.name, "CABLE Input"))
        .map(|e| e.bits)
        .last()
        .unwrap_or(0);
    let output = endpoints(eCapture, true)
        .unwrap_or_default()
        .into_iter()
        .filter(|e| is_cable(&e.name, "CABLE Output"))
        .map(|e| e.bits)
        .last()
        .unwrap_or(0);
    input.min(output)
}

/// Every active output device, (id, name).
#[cfg(test)]
pub fn outputs() -> Vec<(String, String)> {
    endpoints(eRender, false).unwrap_or_default().into_iter().map(|e| (e.id, e.name)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_bits() {
        // PCM 16-bit.
        let mut pcm = vec![0u8; 18];
        pcm[0] = 1;
        pcm[14] = 16;
        assert_eq!(bits_of_format(&pcm), 16);
        // Extensible: 32-bit slots holding 24 valid bits.
        let mut ext = vec![0u8; 40];
        ext[0..2].copy_from_slice(&EXTENSIBLE_FORMAT.to_le_bytes());
        ext[14] = 32;
        ext[16] = 22;
        ext[18] = 24;
        assert_eq!(bits_of_format(&ext), 24);
        assert_eq!(bits_of_format(&[0; 10]), 0);
        assert!(is_cable("CABLE Input (VB-Audio Virtual Cable)", "CABLE Input"));
        assert!(!is_cable("Speakers (Realtek)", "CABLE Input"));
    }
}
