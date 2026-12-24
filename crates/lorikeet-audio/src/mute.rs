//! Mutes the default render endpoint. Loopback capture keeps working while it is muted.

use windows::core::HSTRING;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

/// An output muted by [`mute_output`]; dropping it unmutes that same device.
pub struct Muted {
    id: HSTRING,
}

/// Mutes the default output. `None` when the user had it muted already, so it stays that way,
/// or when Windows refused.
pub fn mute_output() -> Option<Muted> {
    with_com(|devices| {
        // SAFETY: plain COM calls on interfaces just obtained; the id string is freed once copied.
        unsafe {
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
            if volume.GetMute()?.as_bool() {
                return Ok(None);
            }
            let raw = device.GetId()?;
            let id = HSTRING::from_wide(raw.as_wide());
            CoTaskMemFree(Some(raw.0 as *const _));
            volume.SetMute(true, std::ptr::null())?;
            Ok(Some(Muted { id }))
        }
    })
    .flatten()
}

impl Drop for Muted {
    fn drop(&mut self) {
        with_com(|devices| {
            // SAFETY: plain COM calls; `id` is a NUL-terminated string that outlives them.
            unsafe {
                let volume: IAudioEndpointVolume =
                    devices.GetDevice(&self.id)?.Activate(CLSCTX_ALL, None)?;
                volume.SetMute(false, std::ptr::null())
            }
        });
    }
}

/// Runs `f` with COM initialised, on whatever thread the caller is on.
fn with_com<T>(f: impl FnOnce(&IMMDeviceEnumerator) -> windows::core::Result<T>) -> Option<T> {
    // SAFETY: balanced below. A thread already initialised in another mode refuses, and COM is
    // usable there all the same.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    // SAFETY: COM is initialised on this thread; the enumerator is dropped before uninitialising.
    let res = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .and_then(|devices: IMMDeviceEnumerator| f(&devices));
    if com.is_ok() {
        // SAFETY: matches the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    res.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_muted() -> bool {
        with_com(|devices| {
            // SAFETY: plain COM calls on interfaces just obtained.
            unsafe {
                let volume: IAudioEndpointVolume = devices
                    .GetDefaultAudioEndpoint(eRender, eConsole)?
                    .Activate(CLSCTX_ALL, None)?;
                Ok(volume.GetMute()?.as_bool())
            }
        })
        .expect("an audio output")
    }

    #[test]
    #[ignore = "needs an audio output; mutes it for a moment"]
    fn mutes_until_dropped_and_leaves_a_muted_output_alone() {
        assert!(!is_muted(), "unmute the output before running this");
        let guard = mute_output().expect("mutes");
        assert!(is_muted());
        assert!(mute_output().is_none(), "already muted: not ours to unmute");
        assert!(is_muted());
        drop(guard);
        assert!(!is_muted());
    }
}
