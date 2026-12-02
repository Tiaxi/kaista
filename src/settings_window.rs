//! The settings window: every option on one page, applied to the graph as soon as it changes.
//! The layout is the IDD_SETTINGS dialog in res/kaista.rc.

use std::cell::Cell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{CheckDlgButton, IsDlgButtonChecked, BST_CHECKED};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::options::{
    self, Layout, Options, GRID_SECS, LAYOUTS, MAX_TRANSPARENCY, SCALES_MBPS, STYLES, TEXT_SIZES,
    THEMES,
};
use crate::settings::Autostart;
use crate::{graph, settings, traffic, wide};

// Must match res/kaista.rc.
const IDD_SETTINGS: usize = 100;
const IDC_LAYOUT: i32 = 1001;
const IDC_STYLE: i32 = 1002;
const IDC_SCALE: i32 = 1003;
const IDC_SEPARATE_UP: i32 = 1004;
const IDC_SCALE_LABEL: i32 = 1005;
const IDC_GRID: i32 = 1006;
const IDC_DOWN_SWATCH: i32 = 1007;
const IDC_DOWN_COLOR: i32 = 1008;
const IDC_UP_SWATCH: i32 = 1009;
const IDC_UP_COLOR: i32 = 1010;
const IDC_RESET_COLORS: i32 = 1011;
const IDC_TRANSPARENCY: i32 = 1020;
const IDC_THEME: i32 = 1021;
const IDC_TEXT: i32 = 1022;
const IDC_ON_TOP: i32 = 1023;
const IDC_CLICK_THROUGH: i32 = 1024;
const IDC_RESET_POSITION: i32 = 1025;
const IDC_BITS: i32 = 1030;
const IDC_AUTOSTART: i32 = 1031;
const IDC_AUTOSTART_ADMIN: i32 = 1032;

thread_local! {
    static DIALOG: Cell<HWND> = const { Cell::new(null_mut()) };
}

/// Opens the settings window for the graph window `graph`, or brings it to the front.
pub unsafe fn open(graph: HWND) {
    let existing = DIALOG.get();
    if !existing.is_null() {
        if IsIconic(existing) != 0 {
            ShowWindow(existing, SW_RESTORE);
        }
        SetForegroundWindow(existing);
        return;
    }
    let dlg = CreateDialogParamW(
        GetModuleHandleW(null()),
        IDD_SETTINGS as *const u16,
        null_mut(),
        Some(dialog_proc),
        graph as LPARAM,
    );
    if dlg.is_null() {
        return;
    }
    DIALOG.set(dlg);
    center_on_cursor_screen(dlg);
    ShowWindow(dlg, SW_SHOW);
    SetForegroundWindow(dlg);
}

/// Gives the settings window its keyboard handling (Tab, Enter, Esc). True if `msg` was used.
pub unsafe fn translate(msg: &MSG) -> bool {
    let dlg = DIALOG.get();
    !dlg.is_null() && IsDialogMessageW(dlg, msg) != 0
}

/// Shows settings changed elsewhere (the tray menu) in the window, if it's open.
pub unsafe fn refresh() {
    let dlg = DIALOG.get();
    if !dlg.is_null() {
        sync(dlg, &crate::opts());
    }
}

unsafe fn center_on_cursor_screen(dlg: HWND) {
    let mut pt: POINT = zeroed();
    GetCursorPos(&mut pt);
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut mi);
    let (work, mut r) = (mi.rcWork, zeroed::<RECT>());
    GetWindowRect(dlg, &mut r);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    SetWindowPos(
        dlg,
        null_mut(),
        work.left + (work.right - work.left - w) / 2,
        work.top + (work.bottom - work.top - h) / 2,
        0,
        0,
        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
    );
}

unsafe fn add_items<'a>(dlg: HWND, id: i32, items: impl IntoIterator<Item = &'a str>) {
    SendDlgItemMessageW(dlg, id, CB_RESETCONTENT, 0, 0);
    for item in items {
        SendDlgItemMessageW(dlg, id, CB_ADDSTRING, 0, wide(item).as_ptr() as LPARAM);
    }
}

/// The scale names depend on whether speeds are shown in bits or bytes.
unsafe fn fill_scales(dlg: HWND, bits: bool) {
    let names: Vec<String> = std::iter::once("Automatic".to_string())
        .chain(SCALES_MBPS.iter().map(|mbps| {
            if bits {
                format!("{mbps} Mbps")
            } else {
                let bytes = graph::fmt_rate(*mbps as f64 * 1e6 / 8.0, false);
                format!("{bytes} ({mbps} Mbps line)")
            }
        }))
        .collect();
    add_items(dlg, IDC_SCALE, names.iter().map(String::as_str));
}

unsafe fn fill(dlg: HWND, o: &Options) {
    add_items(dlg, IDC_LAYOUT, LAYOUTS.iter().map(|(_, n)| *n));
    add_items(dlg, IDC_STYLE, STYLES.iter().map(|(_, n)| *n));
    fill_scales(dlg, o.bits);
    add_items(dlg, IDC_GRID, GRID_SECS.iter().map(|(_, n)| *n));
    let transparency: Vec<String> = (0..=MAX_TRANSPARENCY)
        .step_by(10)
        .map(|pct| match pct {
            0 => "None (solid)".to_string(),
            _ => format!("{pct}%"),
        })
        .collect();
    add_items(
        dlg,
        IDC_TRANSPARENCY,
        transparency.iter().map(String::as_str),
    );
    add_items(dlg, IDC_THEME, THEMES.iter().map(|(_, n)| *n));
    add_items(dlg, IDC_TEXT, TEXT_SIZES.iter().map(|(_, n)| *n));
}

fn index<T: PartialEq>(list: &[(T, &str)], value: T) -> usize {
    list.iter().position(|(v, _)| *v == value).unwrap_or(0)
}

/// Makes the controls show `o`.
unsafe fn sync(dlg: HWND, o: &Options) {
    let select = |id, i: usize| {
        SendDlgItemMessageW(dlg, id, CB_SETCURSEL, i, 0);
    };
    let check = |id, on: bool| {
        CheckDlgButton(dlg, id, on as u32);
    };
    let enable = |id, on: bool| {
        EnableWindow(GetDlgItem(dlg, id), on as BOOL);
    };
    select(IDC_LAYOUT, index(&LAYOUTS, o.layout));
    select(IDC_STYLE, index(&STYLES, o.style));
    let scale = SCALES_MBPS.iter().position(|m| *m == o.scale_mbps);
    select(IDC_SCALE, scale.map_or(0, |i| i + 1));
    select(IDC_GRID, index(&GRID_SECS, o.grid_secs));
    select(IDC_TRANSPARENCY, o.transparency as usize / 10);
    select(IDC_THEME, index(&THEMES, o.theme));
    select(IDC_TEXT, index(&TEXT_SIZES, o.text_pt));
    check(IDC_SEPARATE_UP, o.separate_up_scale);
    check(IDC_SCALE_LABEL, o.scale_label);
    check(IDC_ON_TOP, o.on_top);
    check(IDC_CLICK_THROUGH, o.click_through);
    check(IDC_BITS, o.bits);
    let autostart = settings::autostart();
    let elevated = traffic::is_elevated();
    check(IDC_AUTOSTART, autostart != Autostart::Off);
    check(IDC_AUTOSTART_ADMIN, autostart == Autostart::Admin);
    // Changing the administrator task needs administrator rights.
    enable(IDC_AUTOSTART, elevated || autostart != Autostart::Admin);
    enable(IDC_AUTOSTART_ADMIN, elevated && autostart != Autostart::Off);
    enable(IDC_SEPARATE_UP, o.layout == Layout::Split);
    enable(IDC_CLICK_THROUGH, o.click_through_allowed());
    InvalidateRect(GetDlgItem(dlg, IDC_DOWN_SWATCH), null(), 1);
    InvalidateRect(GetDlgItem(dlg, IDC_UP_SWATCH), null(), 1);
}

/// Reads the options shown by the controls; colors aren't controls, so they come from `o`.
unsafe fn read(dlg: HWND, o: &Options) -> Options {
    let selected = |id, len: usize| {
        let i = SendDlgItemMessageW(dlg, id, CB_GETCURSEL, 0, 0);
        (i.max(0) as usize).min(len - 1)
    };
    let checked = |id| IsDlgButtonChecked(dlg, id) == BST_CHECKED;
    let scale = selected(IDC_SCALE, SCALES_MBPS.len() + 1);
    Options {
        layout: LAYOUTS[selected(IDC_LAYOUT, LAYOUTS.len())].0,
        style: STYLES[selected(IDC_STYLE, STYLES.len())].0,
        scale_mbps: if scale == 0 {
            0
        } else {
            SCALES_MBPS[scale - 1]
        },
        separate_up_scale: checked(IDC_SEPARATE_UP),
        grid_secs: GRID_SECS[selected(IDC_GRID, GRID_SECS.len())].0,
        scale_label: checked(IDC_SCALE_LABEL),
        transparency: selected(IDC_TRANSPARENCY, MAX_TRANSPARENCY as usize / 10 + 1) as u32 * 10,
        on_top: checked(IDC_ON_TOP),
        click_through: checked(IDC_CLICK_THROUGH),
        theme: THEMES[selected(IDC_THEME, THEMES.len())].0,
        text_pt: TEXT_SIZES[selected(IDC_TEXT, TEXT_SIZES.len())].0,
        bits: checked(IDC_BITS),
        ..*o
    }
}

unsafe fn command(dlg: HWND, id: i32, code: u32) {
    let graph = GetWindowLongPtrW(dlg, GWLP_USERDATA) as HWND;
    let old = crate::opts();
    let new = match (id, code) {
        (IDOK | IDCANCEL, _) => {
            DestroyWindow(dlg);
            return;
        }
        (IDC_AUTOSTART | IDC_AUTOSTART_ADMIN, BN_CLICKED) => {
            let checked = |id| IsDlgButtonChecked(dlg, id) == BST_CHECKED;
            settings::set_autostart(
                match (checked(IDC_AUTOSTART), checked(IDC_AUTOSTART_ADMIN)) {
                    (false, _) => Autostart::Off,
                    (true, false) => Autostart::On,
                    (true, true) => Autostart::Admin,
                },
            );
            sync(dlg, &old);
            return;
        }
        (IDC_RESET_POSITION, BN_CLICKED) => {
            crate::move_to_corner(graph);
            return;
        }
        (IDC_DOWN_COLOR, BN_CLICKED) => match crate::pick_color(dlg, old.down_color) {
            Some(c) => Options {
                down_color: c,
                ..old
            },
            None => return,
        },
        (IDC_UP_COLOR, BN_CLICKED) => match crate::pick_color(dlg, old.up_color) {
            Some(c) => Options { up_color: c, ..old },
            None => return,
        },
        (IDC_RESET_COLORS, BN_CLICKED) => Options {
            down_color: options::DEFAULT_DOWN_COLOR,
            up_color: options::DEFAULT_UP_COLOR,
            ..old
        },
        (_, CBN_SELCHANGE | BN_CLICKED) => read(dlg, &old),
        _ => return,
    };
    if new.bits != old.bits {
        fill_scales(dlg, new.bits);
    }
    crate::set_options(graph, new);
    sync(dlg, &new);
}

unsafe extern "system" fn dialog_proc(
    dlg: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match msg {
        WM_INITDIALOG => {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, lparam);
            let module = GetModuleHandleW(null());
            for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
                let size = GetSystemMetrics(metric);
                let icon = LoadImageW(module, 1 as _, IMAGE_ICON, size, size, LR_SHARED);
                SendMessageW(dlg, WM_SETICON, kind as WPARAM, icon as LPARAM);
            }
            let o = crate::opts();
            fill(dlg, &o);
            sync(dlg, &o);
            1
        }
        // The color swatches are empty labels painted in the color they show.
        WM_CTLCOLORSTATIC => {
            let o = crate::opts();
            let color = match GetDlgCtrlID(lparam as HWND) {
                IDC_DOWN_SWATCH => o.down_color,
                IDC_UP_SWATCH => o.up_color,
                _ => return 0,
            };
            SetDCBrushColor(wparam as HDC, color);
            GetStockObject(DC_BRUSH) as isize
        }
        WM_COMMAND => {
            command(
                dlg,
                (wparam & 0xFFFF) as i32,
                ((wparam >> 16) & 0xFFFF) as u32,
            );
            1
        }
        WM_CLOSE => {
            DestroyWindow(dlg);
            1
        }
        WM_DESTROY => {
            DIALOG.set(null_mut());
            0
        }
        _ => 0,
    }
}
