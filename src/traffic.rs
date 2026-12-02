//! Per-process traffic from the Microsoft-Windows-Kernel-Network ETW provider: the bytes every
//! process sends and receives over TCP and UDP. Reading it needs administrator rights.

use std::collections::HashMap;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::Mutex;

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::Diagnostics::Etw::*;
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::wide;

const SESSION: &str = "Kaista per-app traffic";
const KERNEL_NETWORK: GUID = GUID::from_u128(0x7dd42a49_5329_4832_8dfd_43d979153a88);
/// How many seconds of traffic are kept.
const KEEP_SECS: i64 = 10;

/// Bytes (received, sent) per process id, in one-second buckets of event time.
type Buckets = HashMap<i64, HashMap<u32, (u64, u64)>>;
static BUCKETS: Mutex<Option<Buckets>> = Mutex::new(None);

pub fn is_elevated() -> bool {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation: TOKEN_ELEVATION = zeroed();
        let mut len = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut _ as *mut _,
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        ) != 0;
        CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// The current whole second, in FILETIME seconds like the event timestamps.
pub fn now_secs() -> i64 {
    let mut ft: FILETIME = unsafe { zeroed() };
    unsafe { GetSystemTimeAsFileTime(&mut ft) };
    ((ft.dwHighDateTime as i64) << 32 | ft.dwLowDateTime as i64) / 10_000_000
}

/// Takes the traffic recorded during second `sec` and drops anything older.
pub fn take(sec: i64) -> HashMap<u32, (u64, u64)> {
    let mut guard = BUCKETS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(buckets) = guard.as_mut() else {
        return HashMap::new();
    };
    let taken = buckets.remove(&sec).unwrap_or_default();
    buckets.retain(|s, _| *s > sec);
    taken
}

fn properties(name_len: usize) -> Vec<u8> {
    // EVENT_TRACE_PROPERTIES followed by room for the session name.
    let size = size_of::<EVENT_TRACE_PROPERTIES>() + (name_len + 1) * 2;
    let mut buf = vec![0u8; size];
    let p = buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
    unsafe {
        (*p).Wnode.BufferSize = size as u32;
        (*p).Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        (*p).Wnode.ClientContext = 2; // system time stamps (FILETIME)
        (*p).LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        (*p).FlushTimer = 1;
        (*p).LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    }
    buf
}

/// Starts collecting in the background. Returns a Windows error code on failure.
pub fn start() -> Result<(), u32> {
    unsafe {
        let name = wide(SESSION);
        let mut props = properties(SESSION.len());
        let p = props.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
        let mut session: CONTROLTRACE_HANDLE = zeroed();
        let mut err = StartTraceW(&mut session, name.as_ptr(), p);
        if err == ERROR_ALREADY_EXISTS {
            // Left over from a previous run that didn't stop it.
            let mut stop = properties(SESSION.len());
            ControlTraceW(
                zeroed(),
                name.as_ptr(),
                stop.as_mut_ptr() as *mut _,
                EVENT_TRACE_CONTROL_STOP,
            );
            props = properties(SESSION.len());
            err = StartTraceW(&mut session, name.as_ptr(), props.as_mut_ptr() as *mut _);
        }
        if err != ERROR_SUCCESS {
            return Err(err);
        }
        let err = EnableTraceEx2(
            session,
            &KERNEL_NETWORK,
            EVENT_CONTROL_CODE_ENABLE_PROVIDER,
            TRACE_LEVEL_VERBOSE as u8,
            0,
            0,
            0,
            null(),
        );
        if err != ERROR_SUCCESS {
            stop();
            return Err(err);
        }

        *BUCKETS.lock().unwrap_or_else(|e| e.into_inner()) = Some(HashMap::new());
        std::thread::spawn(|| consume());
        Ok(())
    }
}

/// Stops the session; the system would otherwise keep it running after Kaista exits.
pub fn stop() {
    unsafe {
        let name = wide(SESSION);
        let mut props = properties(SESSION.len());
        ControlTraceW(
            zeroed(),
            name.as_ptr(),
            props.as_mut_ptr() as *mut _,
            EVENT_TRACE_CONTROL_STOP,
        );
    }
}

unsafe fn consume() {
    let mut name = wide(SESSION);
    let mut log: EVENT_TRACE_LOGFILEW = zeroed();
    log.LoggerName = name.as_mut_ptr();
    log.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    log.Anonymous2.EventRecordCallback = Some(on_event);
    let trace = OpenTraceW(&mut log);
    if trace.Value == u64::MAX {
        return;
    }
    // Blocks until the session stops.
    ProcessTrace(&trace, 1, null(), null());
    CloseTrace(trace);
}

/// TCP and UDP send/receive events, IPv4 and IPv6. Their data starts with the process id and
/// the byte count; then come the destination and source addresses.
unsafe extern "system" fn on_event(record: *mut EVENT_RECORD) {
    let r = &*record;
    let (received, v6) = match r.EventHeader.EventDescriptor.Id {
        10 | 42 => (false, false),
        11 | 43 => (true, false),
        26 | 58 => (false, true),
        27 | 59 => (true, true),
        _ => return,
    };
    let data = std::slice::from_raw_parts(r.UserData as *const u8, r.UserDataLength as usize);
    let addr_len = if v6 { 16 } else { 4 };
    if data.len() < 8 + 2 * addr_len {
        return;
    }
    let u32_at = |i: usize| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
    let loopback = |a: &[u8]| {
        if v6 {
            a[..15].iter().all(|b| *b == 0) && a[15] == 1
        } else {
            a[0] == 127
        }
    };
    if loopback(&data[8..8 + addr_len]) || loopback(&data[8 + addr_len..8 + 2 * addr_len]) {
        return;
    }
    let (pid, size) = (u32_at(0), u32_at(4) as u64);
    let sec = r.EventHeader.TimeStamp / 10_000_000;

    let mut guard = BUCKETS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(buckets) = guard.as_mut() else {
        return;
    };
    let entry = buckets.entry(sec).or_default().entry(pid).or_default();
    if received {
        entry.0 += size;
    } else {
        entry.1 += size;
    }
    if buckets.len() as i64 > KEEP_SECS {
        let oldest = sec - KEEP_SECS;
        buckets.retain(|s, _| *s > oldest);
    }
}
