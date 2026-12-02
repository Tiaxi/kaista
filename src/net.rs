//! Reads per-interface byte counters and turns them into deltas.

use std::collections::HashMap;
use std::ptr::null_mut;

use windows_sys::core::GUID;
use windows_sys::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};

use crate::settings;

const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_TYPE_PROP_VIRTUAL: u32 = 53;
const IF_TYPE_TUNNEL: u32 = 131;
const IF_OPER_STATUS_UP: i32 = 1;
// Bits of MIB_IF_ROW2.InterfaceAndOperStatusFlags.
const FLAG_HARDWARE: u8 = 0x01;
const FLAG_FILTER: u8 = 0x02;

/// VPN adapters that may claim to be hardware. Their traffic also crosses a physical adapter,
/// encrypted, so counting both would count it twice.
const VPN_NAMES: [&str; 7] = [
    "tailscale",
    "wireguard",
    "wintun",
    "zerotier",
    "tap-windows",
    "openvpn",
    "hamachi",
];

pub struct Interface {
    /// Stable across reboots; the key for the user's choices.
    pub id: String,
    pub name: String,
    pub description: String,
    /// Counted unless the user decided otherwise.
    pub auto: bool,
    pub counted: bool,
    /// Bytes (received, sent) since the previous poll.
    pub delta: (u64, u64),
    luid: u64,
    octets: (u64, u64),
}

/// The user's choices: interface id → counted. Interfaces not in it follow `Interface::auto`.
pub type Choices = HashMap<String, bool>;

pub fn load_choices() -> Choices {
    settings::get_string("Interfaces")
        .unwrap_or_default()
        .split(';')
        .filter_map(|item| {
            let (id, on) = item.split_once('=')?;
            Some((id.to_string(), on == "1"))
        })
        .collect()
}

pub fn save_choices(choices: &Choices) {
    let mut items: Vec<String> = choices
        .iter()
        .map(|(id, on)| format!("{id}={}", *on as u8))
        .collect();
    items.sort();
    settings::set_string("Interfaces", &items.join(";"));
}

/// Remembers the previous counter values so each poll returns the bytes moved since the last one.
pub struct Counters {
    prev: HashMap<u64, (u64, u64)>,
    /// The interfaces seen by the last poll, with their traffic.
    pub interfaces: Vec<Interface>,
}

impl Counters {
    pub fn new() -> Self {
        let interfaces = read();
        Counters {
            prev: interfaces.iter().map(|i| (i.luid, i.octets)).collect(),
            interfaces,
        }
    }

    /// Bytes (received, sent) on the counted interfaces since the previous call.
    pub fn poll(&mut self, choices: &Choices) -> (u64, u64) {
        let mut interfaces = read();
        let mut total = (0u64, 0u64);
        for i in &mut interfaces {
            if let Some((rx, tx)) = self.prev.get(&i.luid) {
                // saturating_sub: a counter reset (adapter re-enabled) counts as zero, not a spike.
                i.delta = (
                    i.octets.0.saturating_sub(*rx),
                    i.octets.1.saturating_sub(*tx),
                );
            }
            i.counted = choices.get(&i.id).copied().unwrap_or(i.auto);
            if i.counted {
                total.0 += i.delta.0;
                total.1 += i.delta.1;
            }
        }
        self.prev = interfaces.iter().map(|i| (i.luid, i.octets)).collect();
        self.interfaces = interfaces;
        total
    }
}

fn guid_string(g: &GUID) -> String {
    let d4: String = g.data4.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{:08x}-{:04x}-{:04x}-{}-{}",
        g.data1,
        g.data2,
        g.data3,
        &d4[..4],
        &d4[4..]
    )
}

fn utf16(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())])
}

/// Every interface that is up, except loopback and filter-driver layers (which repeat the
/// adapter below them).
///
/// By default only physical adapters are counted, so traffic isn't counted twice through VPN,
/// Hyper-V or other virtual interfaces stacked on top of them. If there are none (unusual
/// drivers, Wine), every non-virtual interface is.
fn read() -> Vec<Interface> {
    let mut list = Vec::new();
    unsafe {
        let mut table: *mut MIB_IF_TABLE2 = null_mut();
        if GetIfTable2(&mut table) != 0 || table.is_null() {
            return Vec::new();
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
            let name = utf16(&row.Alias);
            let description = utf16(&row.Description);
            let text = format!("{name} {description}").to_lowercase();
            let virtual_ = row.Type == IF_TYPE_TUNNEL
                || row.Type == IF_TYPE_PROP_VIRTUAL
                || VPN_NAMES.iter().any(|v| text.contains(v));
            list.push((
                Interface {
                    id: guid_string(&row.InterfaceGuid),
                    name,
                    description,
                    auto: flags & FLAG_HARDWARE != 0 && !virtual_,
                    counted: false,
                    delta: (0, 0),
                    luid: row.InterfaceLuid.Value,
                    octets: (row.InOctets, row.OutOctets),
                },
                virtual_,
            ));
        }
        FreeMibTable(table as *const _);
    }
    if !list.iter().any(|(i, _)| i.auto) {
        for (i, virtual_) in &mut list {
            i.auto = !*virtual_;
        }
    }
    list.into_iter().map(|(i, _)| i).collect()
}
