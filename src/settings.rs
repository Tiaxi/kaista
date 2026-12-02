//! Settings in HKCU\Software\Kaista and the "Start with Windows" Run entry.

use std::ptr::{null, null_mut};

use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows_sys::Win32::System::Registry::*;

use crate::wide;

const KEY: &str = "Software\\Kaista";
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "Kaista";

pub fn get_u32(name: &str) -> Option<u32> {
    read_u32(KEY, name)
}

/// Windows' "app mode" setting (Settings → Personalization → Colors).
pub fn windows_uses_light_theme() -> bool {
    read_u32(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
        "AppsUseLightTheme",
    )
    .map(|v| v != 0)
    .unwrap_or(false)
}

fn read_u32(key: &str, name: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut size = 4u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            &mut value as *mut u32 as *mut _,
            &mut size,
        )
    } == 0;
    ok.then_some(value)
}

pub fn get_i32(name: &str) -> Option<i32> {
    get_u32(name).map(|v| v as i32)
}

pub fn set_u32(name: &str, value: u32) {
    write(KEY, name, REG_DWORD, &value.to_le_bytes());
}

pub fn set_i32(name: &str, value: i32) {
    set_u32(name, value as u32);
}

fn write(key: &str, name: &str, kind: REG_VALUE_TYPE, data: &[u8]) {
    unsafe {
        let mut hkey: HKEY = null_mut();
        let created = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut hkey,
            null_mut(),
        );
        if created == 0 {
            RegSetValueExW(
                hkey,
                wide(name).as_ptr(),
                0,
                kind,
                data.as_ptr(),
                data.len() as u32,
            );
            RegCloseKey(hkey);
        }
    }
}

fn exe_path() -> String {
    let mut buf = vec![0u16; 32768];
    let len =
        unsafe { GetModuleFileNameW(null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    String::from_utf16_lossy(&buf[..len])
}

fn run_command() -> String {
    format!("\"{}\"", exe_path())
}

fn autostart_value() -> Option<String> {
    let mut size = 0u32;
    unsafe {
        let key = wide(RUN_KEY);
        let name = wide(RUN_VALUE);
        if RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut size,
        ) != 0
        {
            return None;
        }
        let mut buf = vec![0u16; size as usize / 2 + 1];
        size = (buf.len() * 2) as u32;
        if RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr() as *mut _,
            &mut size,
        ) != 0
        {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

pub fn autostart_enabled() -> bool {
    autostart_value().is_some()
}

pub fn set_autostart(on: bool) {
    if on {
        let data: Vec<u8> = wide(&run_command())
            .iter()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        write(RUN_KEY, RUN_VALUE, REG_SZ, &data);
    } else {
        unsafe {
            RegDeleteKeyValueW(
                HKEY_CURRENT_USER,
                wide(RUN_KEY).as_ptr(),
                wide(RUN_VALUE).as_ptr(),
            );
        }
    }
}

/// If autostart is on but the exe has moved since, point the Run entry at the new location.
pub fn repair_autostart() {
    if let Some(current) = autostart_value() {
        if !current.eq_ignore_ascii_case(&run_command()) {
            set_autostart(true);
        }
    }
}
