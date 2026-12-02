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

pub fn get_string(name: &str) -> Option<String> {
    read_string(KEY, name)
}

pub fn set_string(name: &str, value: &str) {
    let data: Vec<u8> = wide(value).iter().flat_map(|c| c.to_le_bytes()).collect();
    write(KEY, name, REG_SZ, &data);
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

fn read_string(key: &str, name: &str) -> Option<String> {
    let mut size = 0u32;
    unsafe {
        let key = wide(key);
        let name = wide(name);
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

fn autostart_value() -> Option<String> {
    read_string(RUN_KEY, RUN_VALUE)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Autostart {
    Off,
    /// The Run entry: starts at sign-in without administrator rights.
    On,
    /// A scheduled task that starts Kaista as administrator at sign-in, without a UAC prompt.
    Admin,
}

const TASK: &str = "Kaista";

pub fn autostart() -> Autostart {
    if get_u32("AutostartAdmin").unwrap_or(0) != 0 {
        Autostart::Admin
    } else if autostart_value().is_some() {
        Autostart::On
    } else {
        Autostart::Off
    }
}

/// Switches autostart; creating or removing the administrator task needs administrator rights.
pub fn set_autostart(mode: Autostart) {
    if mode == Autostart::Admin {
        if !create_task() {
            return;
        }
        set_u32("AutostartAdmin", 1);
        set_run_entry(false);
        return;
    }
    if autostart() == Autostart::Admin {
        if !schtasks(&["/Delete", "/TN", TASK, "/F"]) {
            return;
        }
        set_u32("AutostartAdmin", 0);
    }
    set_run_entry(mode == Autostart::On);
}

fn schtasks(args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("schtasks.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|s| s.success())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A task that runs Kaista with the user's highest rights when they sign in. Unlike the
/// defaults, it may run on battery and isn't stopped after three days.
fn create_task() -> bool {
    let user = xml_escape(&format!(
        "{}\\{}",
        std::env::var("USERDOMAIN").unwrap_or_default(),
        std::env::var("USERNAME").unwrap_or_default()
    ));
    let exe = xml_escape(&exe_path());
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starts Kaista as administrator at sign-in.</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{exe}</Command></Exec></Actions>
</Task>
"#
    );
    let file = std::env::temp_dir().join("kaista-task.xml");
    let data: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain(xml.encode_utf16().flat_map(|c| c.to_le_bytes()))
        .collect();
    if std::fs::write(&file, data).is_err() {
        return false;
    }
    let file = file.to_string_lossy().into_owned();
    let ok = schtasks(&["/Create", "/TN", TASK, "/XML", &file, "/F"]);
    let _ = std::fs::remove_file(&file);
    ok
}

fn set_run_entry(on: bool) {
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

/// If autostart is on but the exe has moved since, point it at the new location. The
/// administrator task can only be updated while running as administrator.
pub fn repair_autostart(elevated: bool) {
    match autostart() {
        Autostart::Admin if elevated => {
            create_task();
        }
        Autostart::On => {
            if !autostart_value().is_some_and(|v| v.eq_ignore_ascii_case(&run_command())) {
                set_run_entry(true);
            }
        }
        _ => {}
    }
}
