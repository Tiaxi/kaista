//! The per-app view's data: which programs use the network and how fast, from `traffic`.

use std::collections::HashMap;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

use crate::{traffic, wide};

/// How long an app stays listed after its traffic stops.
const LINGER_SECS: i64 = 10;
/// Events of a second are complete this many seconds later.
const DELAY_SECS: i64 = 2;

pub enum Status {
    /// Kaista isn't running as administrator, so it can't see per-app traffic.
    NeedsAdmin,
    /// Starting the trace failed with this Windows error.
    Failed(u32),
    Running,
}

pub struct Row {
    pub name: String,
    pub icon: HICON,
    /// Bytes/s.
    pub down: f64,
    pub up: f64,
    last_active: i64,
    key: String,
}

pub struct Apps {
    pub status: Status,
    pub rows: Vec<Row>,
    last_sec: i64,
    /// Display name and icon per executable path.
    exes: HashMap<String, (String, HICON)>,
}

impl Apps {
    pub fn new() -> Self {
        Apps {
            status: Status::NeedsAdmin,
            rows: Vec::new(),
            last_sec: 0,
            exes: HashMap::new(),
        }
    }

    /// Made-up rows for the snapshot.
    #[cfg(feature = "snapshot")]
    pub fn sample() -> Self {
        let row = |name: &str, down: f64, up: f64| Row {
            name: name.into(),
            icon: null_mut(),
            down,
            up,
            last_active: 0,
            key: name.into(),
        };
        Apps {
            status: Status::Running,
            rows: vec![
                row("Steam", 6_200_000.0, 41_000.0),
                row("Google Chrome", 1_350_000.0, 88_000.0),
                row("Microsoft OneDrive", 12_000.0, 2_400_000.0),
                row("Host Process for Windows Services", 3_100.0, 900.0),
                row("Discord", 0.0, 0.0),
            ],
            last_sec: 0,
            exes: HashMap::new(),
        }
    }

    /// Starts collecting, if Kaista is elevated and hasn't started yet.
    pub fn start(&mut self) {
        if matches!(self.status, Status::Running) || !traffic::is_elevated() {
            return;
        }
        self.status = match traffic::start() {
            Ok(()) => Status::Running,
            Err(e) => Status::Failed(e),
        };
        self.last_sec = traffic::now_secs() - DELAY_SECS - 1;
    }

    /// Reads the newest complete second of traffic into the rows.
    pub fn update(&mut self) {
        if !matches!(self.status, Status::Running) {
            return;
        }
        let target = traffic::now_secs() - DELAY_SECS;
        if target <= self.last_sec {
            return; // Two timer ticks in one second: keep showing the last one.
        }
        let mut per_pid = HashMap::new();
        for sec in (self.last_sec + 1).max(target - 5)..=target {
            per_pid = traffic::take(sec);
        }
        self.last_sec = target;

        let mut per_app: HashMap<String, (f64, f64)> = HashMap::new();
        for (pid, (down, up)) in per_pid {
            let e = per_app.entry(exe_path(pid)).or_default();
            e.0 += down as f64;
            e.1 += up as f64;
        }
        for row in &mut self.rows {
            (row.down, row.up) = per_app.remove(&row.key).unwrap_or_default();
            if row.down + row.up > 0.0 {
                row.last_active = target;
            }
        }
        for (key, (down, up)) in per_app {
            let (name, icon) = self
                .exes
                .entry(key.clone())
                .or_insert_with(|| describe(&key))
                .clone();
            self.rows.push(Row {
                name,
                icon,
                down,
                up,
                last_active: target,
                key,
            });
        }
        self.rows.retain(|r| target - r.last_active <= LINGER_SECS);
        self.rows.sort_by(|a, b| {
            (b.down + b.up)
                .total_cmp(&(a.down + a.up))
                .then(b.last_active.cmp(&a.last_active))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }
}

impl Drop for Apps {
    fn drop(&mut self) {
        for (_, icon) in self.exes.values() {
            if !icon.is_null() {
                unsafe { DestroyIcon(*icon) };
            }
        }
    }
}

/// The executable of a process; "System" and similar for processes without one.
fn exe_path(pid: u32) -> String {
    match pid {
        0 | 4 => return "System".into(),
        _ => {}
    }
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return format!("Process {pid}");
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
        CloseHandle(process);
        if ok == 0 {
            return format!("Process {pid}");
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

/// A display name (the file description, e.g. "Google Chrome") and small icon for an exe.
fn describe(path: &str) -> (String, HICON) {
    if !path.contains('\\') {
        return (path.to_string(), null_mut());
    }
    let file_name = path.rsplit('\\').next().unwrap_or(path).to_string();
    let name = file_description(path)
        .filter(|d| !d.trim().is_empty())
        .unwrap_or(file_name);
    let icon = unsafe {
        let mut info: SHFILEINFOW = zeroed();
        SHGetFileInfoW(
            wide(path).as_ptr(),
            0,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_SMALLICON,
        );
        info.hIcon
    };
    (name.trim().to_string(), icon)
}

fn file_description(path: &str) -> Option<String> {
    unsafe {
        let path = wide(path);
        let size = GetFileVersionInfoSizeW(path.as_ptr(), null_mut());
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr() as *mut _) == 0 {
            return None;
        }
        let query = |sub: &str| -> Option<(*const u16, u32)> {
            let mut ptr: *mut core::ffi::c_void = null_mut();
            let mut len = 0u32;
            let ok = VerQueryValueW(
                data.as_ptr() as *const _,
                wide(sub).as_ptr(),
                &mut ptr,
                &mut len,
            ) != 0;
            (ok && !ptr.is_null() && len > 0).then_some((ptr as *const u16, len))
        };
        // The first language/code page pair, or US English Unicode.
        let (lang, cp) = match query("\\VarFileInfo\\Translation") {
            Some((p, len)) if len >= 4 => (*p, *p.add(1)),
            _ => (0x0409, 0x04B0),
        };
        let (p, len) = query(&format!(
            "\\StringFileInfo\\{lang:04x}{cp:04x}\\FileDescription"
        ))?;
        let s = std::slice::from_raw_parts(p, len as usize);
        let end = s.iter().position(|c| *c == 0).unwrap_or(s.len());
        Some(String::from_utf16_lossy(&s[..end]))
    }
}
