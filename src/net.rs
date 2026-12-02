//! Reads per-interface byte counters and turns them into deltas.

use std::collections::HashMap;
use std::ptr::null_mut;

use windows_sys::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};

const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_TYPE_TUNNEL: u32 = 131;
const IF_OPER_STATUS_UP: i32 = 1;
// Bits of MIB_IF_ROW2.InterfaceAndOperStatusFlags.
const FLAG_HARDWARE: u8 = 0x01;
const FLAG_FILTER: u8 = 0x02;

/// Remembers the previous counter values so each poll returns the bytes moved since the last one.
pub struct Counters {
    prev: HashMap<u64, (u64, u64)>,
}

impl Counters {
    pub fn new() -> Self {
        Counters { prev: read() }
    }

    /// Bytes (received, sent) since the previous call.
    pub fn poll(&mut self) -> (u64, u64) {
        let cur = read();
        let mut delta = (0u64, 0u64);
        for (luid, (rx, tx)) in &cur {
            if let Some((prx, ptx)) = self.prev.get(luid) {
                // saturating_sub: a counter reset (adapter re-enabled) counts as zero, not a spike.
                delta.0 += rx.saturating_sub(*prx);
                delta.1 += tx.saturating_sub(*ptx);
            }
        }
        self.prev = cur;
        delta
    }
}

/// Current (in, out) octet counters keyed by interface LUID.
///
/// Only physical adapters are counted, so traffic isn't counted twice through VPN, Hyper-V or
/// filter-driver interfaces stacked on top of them. If none are found (unusual drivers, Wine),
/// falls back to every non-loopback, non-tunnel interface that is up.
fn read() -> HashMap<u64, (u64, u64)> {
    let mut hardware = HashMap::new();
    let mut fallback = HashMap::new();
    unsafe {
        let mut table: *mut MIB_IF_TABLE2 = null_mut();
        if GetIfTable2(&mut table) != 0 || table.is_null() {
            return hardware;
        }
        let rows =
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        for row in rows {
            let flags = row.InterfaceAndOperStatusFlags._bitfield;
            if row.Type == IF_TYPE_SOFTWARE_LOOPBACK
                || flags & FLAG_FILTER != 0
                || row.OperStatus != IF_OPER_STATUS_UP
            {
                continue;
            }
            let value = (row.InOctets, row.OutOctets);
            let luid = row.InterfaceLuid.Value;
            if flags & FLAG_HARDWARE != 0 {
                hardware.insert(luid, value);
            } else if row.Type != IF_TYPE_TUNNEL {
                fallback.insert(luid, value);
            }
        }
        FreeMibTable(table as *const _);
    }
    if hardware.is_empty() {
        fallback
    } else {
        hardware
    }
}
