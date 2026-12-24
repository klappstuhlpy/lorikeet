//! Mutes a render endpoint. Loopback capture keeps working while it is muted.

use windows::core::{HSTRING, PWSTR};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

/// An output muted by [`mute_output`]; dropping it unmutes that same device.
pub struct Muted {
    id: HSTRING,
    done: bool,
}

/// Mutes the output with this id (see `start_loopback_on`). `None` when the user had it muted
/// already, so it stays that way, or when Windows refused.
pub fn mute_output(id: &str) -> Option<Muted> {
    let id = HSTRING::from(id);
    with_com(|devices| {
        // SAFETY: plain COM calls; `id` is a NUL-terminated string that outlives them.
        unsafe {
            let volume = volume_of(&devices.GetDevice(&id)?)?;
            if volume.GetMute()?.as_bool() {
                return Ok(false);
            }
            volume.SetMute(true, std::ptr::null())?;
            Ok(true)
        }
    })
    .filter(|&muted| muted)
    .map(|_| Muted { id, done: false })
}

impl Muted {
    /// Unmutes. When the device cannot be reached (unplugged), the guard comes back so the
    /// caller can try again later.
    pub fn unmute(mut self) -> Result<(), Muted> {
        if self.restore() {
            Ok(())
        } else {
            Err(self)
        }
    }

    fn restore(&mut self) -> bool {
        self.done = self.done
            || with_com(|devices| {
                // SAFETY: plain COM calls; `id` is a NUL-terminated string that outlives them.
                unsafe {
                    volume_of(&devices.GetDevice(&self.id)?)?.SetMute(false, std::ptr::null())
                }
            })
            .is_some();
        self.done
    }
}

impl Drop for Muted {
    fn drop(&mut self) {
        self.restore();
    }
}

/// The endpoint id of a device.
pub(crate) fn id_of(device: &IMMDevice) -> windows::core::Result<String> {
    // SAFETY: GetId returns a NUL-terminated string that the caller frees, once, after copying.
    unsafe {
        let raw: PWSTR = device.GetId()?;
        let id = String::from_utf16_lossy(raw.as_wide());
        CoTaskMemFree(Some(raw.0 as *const _));
        Ok(id)
    }
}

/// # Safety
/// COM must be initialised on the calling thread.
unsafe fn volume_of(device: &IMMDevice) -> windows::core::Result<IAudioEndpointVolume> {
    // SAFETY: caller guarantees COM init.
    unsafe { device.Activate(CLSCTX_ALL, None) }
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
    use windows::Win32::Media::Audio::{eConsole, eRender};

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

    fn default_id() -> String {
        crate::start_loopback_on().expect("loopback").1
    }

    #[test]
    fn unmuting_a_device_that_is_gone_keeps_the_guard_for_a_retry() {
        let gone = Muted {
            id: HSTRING::from("no such device"),
            done: false,
        };
        assert!(gone.unmute().is_err());
    }

    #[test]
    #[ignore = "needs an audio output; mutes it for a moment"]
    fn mutes_until_dropped_and_leaves_a_muted_output_alone() {
        assert!(!is_muted(), "unmute the output before running this");
        let id = default_id();
        let guard = mute_output(&id).expect("mutes");
        assert!(is_muted());
        assert!(
            mute_output(&id).is_none(),
            "already muted: not ours to unmute"
        );
        assert!(is_muted());
        drop(guard);
        assert!(!is_muted());
    }
}
