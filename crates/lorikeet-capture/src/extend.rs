//! A virtual display as extra desktop space: attached while it is shared, detached after.
//! Changing the desktop layout needs no administrator rights.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::core::PCWSTR;
use windows::Win32::Foundation::POINTL;
use windows::Win32::Graphics::Gdi::*;

use crate::is_virtual;

/// Whether we attached the display, and so have to detach it.
static ATTACHED: AtomicBool = AtomicBool::new(false);

/// Detaches the display again when dropped, if attaching it was our doing.
pub struct Extension(());

impl Drop for Extension {
    fn drop(&mut self) {
        release();
    }
}

/// The virtual display adapter's name and whether it is part of the desktop.
fn adapter() -> Option<([u16; 32], bool)> {
    let mut device = DISPLAY_DEVICEW {
        cb: size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    for i in 0.. {
        // SAFETY: the struct carries its size.
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut device, 0) }.as_bool() {
            break;
        }
        if is_virtual(&String::from_utf16_lossy(&device.DeviceString)) {
            let attached = device.StateFlags.0 & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0 != 0;
            return Some((device.DeviceName, attached));
        }
    }
    None
}

/// Whether a virtual display driver is installed.
pub fn extension_available() -> bool {
    adapter().is_some()
}

/// Makes the virtual display part of the desktop, right of the others. `None` without a driver
/// or when Windows refuses.
pub fn extend_desktop() -> Option<Extension> {
    let (name, attached) = adapter()?;
    if !attached {
        let right = crate::monitor_right_edge();
        set_mode(&name, right, 1920, 1080)?;
        ATTACHED.store(true, Relaxed);
    }
    Some(Extension(()))
}

/// Detaches the display if we attached it. For the way out, where nothing gets dropped.
pub fn release() {
    if ATTACHED.swap(false, Relaxed) {
        detach();
    }
}

/// Takes the virtual display out of the desktop (a fresh install puts it there by itself).
pub fn detach() {
    if let Some((name, true)) = adapter() {
        if set_mode(&name, 0, 0, 0).is_none() {
            log::warn!("could not detach the virtual display");
        }
    }
}

/// A zero size detaches.
fn set_mode(name: &[u16; 32], x: i32, width: u32, height: u32) -> Option<()> {
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        dmFields: DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT,
        dmPelsWidth: width,
        dmPelsHeight: height,
        ..Default::default()
    };
    mode.Anonymous1.Anonymous2.dmPosition = POINTL { x, y: 0 };
    // SAFETY: `name` is NUL-terminated (from Windows); the second call applies what the first
    // stored.
    let ok = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(name.as_ptr()),
            Some(&mode),
            None,
            CDS_UPDATEREGISTRY | CDS_NORESET,
            None,
        ) == DISP_CHANGE_SUCCESSFUL
            && ChangeDisplaySettingsExW(PCWSTR::null(), None, None, Default::default(), None)
                == DISP_CHANGE_SUCCESSFUL
    };
    ok.then_some(())
}
