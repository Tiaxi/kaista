//! Diagnostic: prints every interface Windows reports, with the fields Kaista filters on.
//! Run it on the target PC from a terminal: `ifdump.exe`.

use std::ptr::null_mut;
use windows_sys::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};

fn main() {
    unsafe {
        let mut table: *mut MIB_IF_TABLE2 = null_mut();
        if GetIfTable2(&mut table) != 0 {
            eprintln!("GetIfTable2 failed");
            return;
        }
        let rows =
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        println!(
            "{:>5} {:>4} {:>6} {:>5} {:>16} {:>16}  alias / description",
            "type", "oper", "hw", "filt", "in", "out"
        );
        for r in rows {
            let f = r.InterfaceAndOperStatusFlags._bitfield;
            let s = |v: &[u16]| {
                String::from_utf16_lossy(&v[..v.iter().position(|&c| c == 0).unwrap_or(v.len())])
            };
            println!(
                "{:>5} {:>4} {:>6} {:>5} {:>16} {:>16}  {} / {}",
                r.Type,
                r.OperStatus,
                f & 1 != 0,
                f & 2 != 0,
                r.InOctets,
                r.OutOctets,
                s(&r.Alias),
                s(&r.Description)
            );
        }
        FreeMibTable(table as *const _);
    }
}
