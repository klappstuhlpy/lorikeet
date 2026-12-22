//! Installs and removes the bundled Virtual Display Driver (MIT, signed by SignPath Foundation).
//! Both need administrator rights, so the app starts itself again, elevated, with one of the
//! two arguments below. Nothing happens unless the user asks for it.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{w, GUID, HSTRING, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_CANCELLED, ERROR_NO_MORE_ITEMS, E_FAIL, HLOCAL,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::CreateDirectoryW;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegSetKeyValueW, HKEY_LOCAL_MACHINE, REG_DWORD,
};
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};

pub const INSTALL: &str = "--install-display-driver";
pub const REMOVE: &str = "--remove-display-driver";

const HARDWARE_ID: &str = "Root\\MttVDD";
/// The "Display adapters" device class.
const DISPLAY: GUID = GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);

/// Runs this program again as administrator with `arg` and waits for it.
pub fn elevated(arg: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("driver_failed:{e}"))?;
    let exe = HSTRING::from(exe.as_os_str());
    let args = HSTRING::from(arg);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        ..Default::default()
    };
    // SAFETY: the strings outlive the call; the returned process handle is closed below.
    unsafe {
        ShellExecuteExW(&mut info).map_err(|e| {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                "driver_cancelled".to_string()
            } else {
                format!("driver_failed:{e}")
            }
        })?;
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let got = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        match got {
            Ok(()) if code == 0 => Ok(()),
            _ => Err(format!("driver_failed:code {code}")),
        }
    }
}

/// The driver files travel inside the program: the install folder is the user's to write to,
/// so nothing elevated may be read from it.
const PAYLOAD: [(&str, &[u8]); 3] = [
    ("MttVDD.inf", include_bytes!("../driver/MttVDD.inf")),
    ("MttVDD.cat", include_bytes!("../driver/MttVDD.cat")),
    ("MttVDD.dll", include_bytes!("../driver/MttVDD.dll")),
];

/// The elevated half.
pub fn run(arg: &str) -> windows::core::Result<()> {
    if arg == REMOVE {
        remove()?;
        return mark(false);
    }
    let staging = Staging::new()?;
    let created = devices()?.count == 0;
    if created {
        create_device()?;
    }
    let inf = HSTRING::from(staging.0.join("MttVDD.inf").as_os_str());
    // SAFETY: both strings are NUL-terminated and live across the call.
    let installed = unsafe {
        UpdateDriverForPlugAndPlayDevicesW(
            None,
            &HSTRING::from(HARDWARE_ID),
            &inf,
            Default::default(),
            None,
        )
    };
    match installed {
        // The device already runs this driver or a newer one.
        Err(e) if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() => {}
        Err(e) => {
            if created {
                // Leave no driverless device behind.
                let _ = remove();
            }
            return Err(e);
        }
        Ok(()) => {}
    }
    mark(true)?;
    // Windows attaches a new monitor at once; it should only be there while shared.
    lorikeet_capture::detach();
    Ok(())
}

/// A new folder only administrators can write to, holding the driver files.
struct Staging(PathBuf);

impl Staging {
    fn new() -> windows::core::Result<Self> {
        let mut windows_dir = [0u16; 260];
        // SAFETY: the buffer is passed with its length.
        let len = unsafe { GetSystemWindowsDirectoryW(Some(&mut windows_dir)) } as usize;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = PathBuf::from(String::from_utf16_lossy(&windows_dir[..len]))
            .join("Temp")
            .join(format!("lorikeet-driver-{}-{nanos}", std::process::id()));
        let mut security = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the descriptor is allocated by the call and freed below; `CreateDirectoryW`
        // fails on an existing path, so nothing planted there beforehand is ever used.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                // Owned by and open to administrators and the system only, not inherited.
                w!("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"),
                SDDL_REVISION_1,
                &mut security,
                None,
            )?;
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: security.0,
                bInheritHandle: false.into(),
            };
            let made = CreateDirectoryW(&HSTRING::from(dir.as_os_str()), Some(&attributes));
            LocalFree(Some(HLOCAL(security.0)));
            made?;
        }
        let staging = Staging(dir);
        for (name, bytes) in PAYLOAD {
            std::fs::write(staging.0.join(name), bytes)
                .map_err(|_| windows::core::Error::from(E_FAIL))?;
        }
        Ok(staging)
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        // Windows has its own copy in the driver store by now.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Tells the installer and uninstaller that Lorikeet set the driver up.
fn mark(installed: bool) -> windows::core::Result<()> {
    let key = w!("SOFTWARE\\Lorikeet");
    let value = w!("DisplayDriver");
    // SAFETY: `one` outlives the call, with its size passed along.
    unsafe {
        if installed {
            let one = 1u32;
            RegSetKeyValueW(
                HKEY_LOCAL_MACHINE,
                key,
                value,
                REG_DWORD.0,
                Some((&raw const one).cast()),
                4,
            )
            .ok()
        } else {
            let _ = RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, key, value);
            Ok(())
        }
    }
}

fn create_device() -> windows::core::Result<()> {
    // Double NUL: a list of hardware IDs.
    let id: Vec<u8> = HARDWARE_ID
        .encode_utf16()
        .chain([0, 0])
        .flat_map(u16::to_le_bytes)
        .collect();
    // SAFETY: the list is destroyed by `Devices`; `data` carries its size.
    unsafe {
        let set = Devices {
            set: SetupDiCreateDeviceInfoList(Some(&DISPLAY), None)?,
            count: 0,
            ours: vec![],
        };
        let mut data = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        SetupDiCreateDeviceInfoW(
            set.set,
            w!("Display"),
            &DISPLAY,
            None,
            None,
            DICD_GENERATE_ID,
            Some(&mut data),
        )?;
        SetupDiSetDeviceRegistryPropertyW(set.set, &mut data, SPDRP_HARDWAREID, Some(&id))?;
        SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set.set, Some(&data))
    }
}

/// The driver's devices, present or not.
struct Devices {
    set: HDEVINFO,
    count: usize,
    ours: Vec<SP_DEVINFO_DATA>,
}

impl Drop for Devices {
    fn drop(&mut self) {
        // SAFETY: `set` came from SetupAPI and is destroyed once.
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.set) };
    }
}

fn devices() -> windows::core::Result<Devices> {
    // SAFETY: `data` carries its size and `id` is only read up to the length written.
    unsafe {
        let mut found = Devices {
            set: SetupDiGetClassDevsW(Some(&DISPLAY), None, None, Default::default())?,
            count: 0,
            ours: vec![],
        };
        for i in 0.. {
            let mut data = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInfo(found.set, i, &mut data).is_err() {
                break;
            }
            let mut id = [0u8; 512];
            if SetupDiGetDeviceRegistryPropertyW(
                found.set,
                &data,
                SPDRP_HARDWAREID,
                None,
                Some(&mut id),
                None,
            )
            .is_err()
            {
                continue;
            }
            let id: Vec<u16> = id
                .chunks(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&c| c != 0)
                .collect();
            if String::from_utf16_lossy(&id).eq_ignore_ascii_case(HARDWARE_ID) {
                found.ours.push(data);
            }
        }
        found.count = found.ours.len();
        Ok(found)
    }
}

fn remove() -> windows::core::Result<()> {
    let found = devices()?;
    for data in &found.ours {
        // SAFETY: `data` belongs to `found.set`.
        unsafe { SetupDiCallClassInstaller(DIF_REMOVE, found.set, Some(data)) }?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_package_is_for_the_device_we_create() {
        let inf = PAYLOAD[0].1;
        // The INF may be UTF-16; dropping the zero bytes reads either.
        let text: Vec<u8> = inf.iter().copied().filter(|&b| b != 0).collect();
        let text = String::from_utf8_lossy(&text);
        assert!(text.contains(HARDWARE_ID));
        assert!(text.contains("CatalogFile=MttVDD.cat"));
    }
}
