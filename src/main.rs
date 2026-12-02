//! Kaista: a tray icon with a live download/upload graph that pops up on click.

#![windows_subsystem = "windows"]

mod graph;
mod net;
mod options;
mod settings;
#[cfg(feature = "snapshot")]
mod snapshot;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Controls::Dialogs::{
    ChooseColorW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW,
};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use graph::Sample;
use options::{
    Options, GRID_SECS, LAYOUTS, MAX_TRANSPARENCY, SCALES_MBPS, STYLES, TEXT_SIZES, THEMES,
};

const CLASS: &str = "KaistaGraph";
const WM_TRAY: u32 = WM_APP + 1;
const WM_SHOW_EXISTING: u32 = WM_APP + 2;
const TIMER_ID: usize = 1;
const TRAY_ID: u32 = 1;
const HISTORY: usize = 3600;

// Menu command ids. Ranges are "base + index into the matching list".
const ID_TOGGLE: usize = 1;
const ID_BITS: usize = 2;
const ID_AUTOSTART: usize = 3;
const ID_EXIT: usize = 9;
const ID_LAYOUT: usize = 100;
const ID_STYLE: usize = 110;
const ID_SCALE_AUTO: usize = 120;
const ID_SCALE: usize = 121;
const ID_SEPARATE_UP: usize = 140;
const ID_GRID: usize = 150;
const ID_SCALE_LABEL: usize = 160;
const ID_DOWN_COLOR: usize = 170;
const ID_UP_COLOR: usize = 171;
const ID_RESET_COLORS: usize = 172;
const ID_TRANSPARENCY: usize = 200; // + percent / 10
const ID_ON_TOP: usize = 220;
const ID_CLICK_THROUGH: usize = 221;
const ID_RESET_POSITION: usize = 222;
const ID_THEME: usize = 230;
const ID_TEXT: usize = 240;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

struct App {
    counters: net::Counters,
    history: VecDeque<Sample>,
    ticks: u64,
    last: Instant,
    total: (u64, u64),
    opts: Options,
    tray_icon: HICON,
    custom_colors: [u32; 16],
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` on the app state. Window messages can re-enter the window procedure (menus,
/// SetWindowPos), so callers must not call such APIs inside `f`; a re-entrant call gets `None`.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn opts() -> Options {
    with_app(|a| a.opts).unwrap_or_default()
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn main() {
    unsafe {
        #[cfg(feature = "snapshot")]
        if let Some(file) = snapshot::path() {
            snapshot::run(&file);
            return;
        }

        let mutex = wide("Local\\Kaista.SingleInstance");
        let _instance = CreateMutexW(null(), 0, mutex.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // Already running: just pop up the existing graph.
            let existing = FindWindowW(wide(CLASS).as_ptr(), null());
            if !existing.is_null() {
                PostMessageW(existing, WM_SHOW_EXISTING, 0, 0);
            }
            return;
        }

        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        settings::repair_autostart();
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            Ordering::Relaxed,
        );

        let hinstance = GetModuleHandleW(null());
        let class = wide(CLASS);
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassW(&wc);

        let r = initial_rect();
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            class.as_ptr(),
            wide("Kaista").as_ptr(),
            WS_POPUP,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        );
        if hwnd.is_null() {
            return;
        }

        let opts = Options::load();
        let history = VecDeque::with_capacity(HISTORY);
        let icon = graph::tray_icon(&history, opts.down_color, opts.up_color);
        APP.with(|a| {
            *a.borrow_mut() = Some(App {
                counters: net::Counters::new(),
                history,
                ticks: 0,
                last: Instant::now(),
                total: (0, 0),
                opts,
                tray_icon: icon,
                custom_colors: [0x00FF_FFFF; 16],
            })
        });
        apply_window_options(hwnd, &opts);
        tray(hwnd, NIM_ADD, icon, "Kaista");
        SetTimer(hwnd, TIMER_ID, 1000, None);
        if settings::get_u32("Visible").unwrap_or(1) != 0 {
            show_graph(hwnd);
        }

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// The bottom-right corner of the primary screen's work area.
unsafe fn default_rect() -> RECT {
    let dpi = GetDpiForSystem();
    let (w, h, margin) = (
        graph::scale(320, dpi),
        graph::scale(130, dpi),
        graph::scale(12, dpi),
    );
    let mut work: RECT = zeroed();
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut RECT as *mut _, 0);
    RECT {
        left: work.right - w - margin,
        top: work.bottom - h - margin,
        right: work.right - margin,
        bottom: work.bottom - margin,
    }
}

/// The saved window rectangle if it's still on a screen, else the default corner.
unsafe fn initial_rect() -> RECT {
    let saved = (
        settings::get_i32("X"),
        settings::get_i32("Y"),
        settings::get_i32("W"),
        settings::get_i32("H"),
    );
    if let (Some(x), Some(y), Some(w), Some(h)) = saved {
        let r = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        if w > 0 && h > 0 && !MonitorFromRect(&r, MONITOR_DEFAULTTONULL).is_null() {
            return r;
        }
    }
    default_rect()
}

unsafe fn save_rect(hwnd: HWND) {
    let mut r: RECT = zeroed();
    if GetWindowRect(hwnd, &mut r) != 0 {
        settings::set_i32("X", r.left);
        settings::set_i32("Y", r.top);
        settings::set_i32("W", r.right - r.left);
        settings::set_i32("H", r.bottom - r.top);
    }
}

/// Transparency, always-on-top and click-through.
unsafe fn apply_window_options(hwnd: HWND, o: &Options) {
    let mut ex = WS_EX_TOOLWINDOW | WS_EX_LAYERED;
    if o.click_through_active() {
        ex |= WS_EX_TRANSPARENT;
    }
    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex as isize);
    SetLayeredWindowAttributes(hwnd, 0, o.alpha(), LWA_ALPHA);
    let z = if o.on_top {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    SetWindowPos(
        hwnd,
        z,
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
    );
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn tray(hwnd: HWND, action: NOTIFY_ICON_MESSAGE, icon: HICON, tip: &str) {
    let mut nid: NOTIFYICONDATAW = zeroed();
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = icon;
    for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *dst = src;
    }
    Shell_NotifyIconW(action, &nid);
}

unsafe fn tick(hwnd: HWND) {
    let update = with_app(|a| {
        let now = Instant::now();
        let dt = now.duration_since(a.last).as_secs_f64().max(0.001);
        a.last = now;
        let (rx, tx) = a.counters.poll();
        a.total.0 += rx;
        a.total.1 += tx;
        let sample = (rx as f64 / dt, tx as f64 / dt);
        if a.history.len() == HISTORY {
            a.history.pop_front();
        }
        a.history.push_back(sample);
        a.ticks += 1;

        let bits = a.opts.bits;
        let tip = format!(
            "Kaista\n↓ {}   ↑ {}\nSince start: ↓ {}  ↑ {}",
            graph::fmt_rate(sample.0, bits),
            graph::fmt_rate(sample.1, bits),
            graph::fmt_bytes(a.total.0),
            graph::fmt_bytes(a.total.1),
        );
        let icon = graph::tray_icon(&a.history, a.opts.down_color, a.opts.up_color);
        let old = std::mem::replace(&mut a.tray_icon, icon);
        (icon, old, tip)
    });
    if let Some((icon, old, tip)) = update {
        tray(hwnd, NIM_MODIFY, icon, &tip);
        if !old.is_null() {
            DestroyIcon(old);
        }
        if IsWindowVisible(hwnd) != 0 {
            InvalidateRect(hwnd, null(), 0);
        }
    }
}

unsafe fn show_graph(hwnd: HWND) {
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    let z = if opts().on_top {
        HWND_TOPMOST
    } else {
        HWND_TOP
    };
    SetWindowPos(
        hwnd,
        z,
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
    );
    InvalidateRect(hwnd, null(), 0);
    settings::set_u32("Visible", 1);
}

unsafe fn hide_graph(hwnd: HWND) {
    ShowWindow(hwnd, SW_HIDE);
    settings::set_u32("Visible", 0);
}

unsafe fn toggle_graph(hwnd: HWND) {
    if IsWindowVisible(hwnd) != 0 {
        hide_graph(hwnd);
    } else {
        show_graph(hwnd);
    }
}

/// Owns a popup menu; submenus added with `sub` are destroyed with their parent.
struct Menu(HMENU);

impl Menu {
    unsafe fn new() -> Self {
        Menu(CreatePopupMenu())
    }
    unsafe fn item(&self, id: usize, text: &str, checked: bool, enabled: bool) {
        let mut flags = MF_STRING;
        if checked {
            flags |= MF_CHECKED;
        }
        if !enabled {
            flags |= MF_GRAYED;
        }
        AppendMenuW(self.0, flags, id, wide(text).as_ptr());
    }
    unsafe fn sep(&self) {
        AppendMenuW(self.0, MF_SEPARATOR, 0, null());
    }
    unsafe fn sub(&self, text: &str, sub: Menu) {
        AppendMenuW(self.0, MF_POPUP, sub.0 as usize, wide(text).as_ptr());
    }
    /// Shows a round bullet on `chosen` among the ids first..=last.
    unsafe fn radio(&self, first: usize, last: usize, chosen: usize) {
        CheckMenuRadioItem(
            self.0,
            first as u32,
            last as u32,
            chosen as u32,
            MF_BYCOMMAND,
        );
    }
}

unsafe fn build_menu(visible: bool, o: &Options, autostart: bool) -> Menu {
    let graph = Menu::new();
    for (i, (_, name)) in LAYOUTS.iter().enumerate() {
        graph.item(ID_LAYOUT + i, name, false, true);
    }
    let layout_i = LAYOUTS
        .iter()
        .position(|(l, _)| *l == o.layout)
        .unwrap_or(0);
    graph.radio(
        ID_LAYOUT,
        ID_LAYOUT + LAYOUTS.len() - 1,
        ID_LAYOUT + layout_i,
    );
    graph.sep();
    for (i, (_, name)) in STYLES.iter().enumerate() {
        graph.item(ID_STYLE + i, name, false, true);
    }
    let style_i = STYLES.iter().position(|(s, _)| *s == o.style).unwrap_or(0);
    graph.radio(ID_STYLE, ID_STYLE + STYLES.len() - 1, ID_STYLE + style_i);
    graph.sep();

    let scale = Menu::new();
    scale.item(ID_SCALE_AUTO, "Automatic", false, true);
    for (i, mbps) in SCALES_MBPS.iter().enumerate() {
        let label = if o.bits {
            format!("{mbps} Mbps")
        } else {
            format!(
                "{} ({mbps} Mbps line)",
                graph::fmt_rate(*mbps as f64 * 1e6 / 8.0, false)
            )
        };
        scale.item(ID_SCALE + i, &label, false, true);
    }
    let scale_id = SCALES_MBPS
        .iter()
        .position(|m| *m == o.scale_mbps)
        .map(|i| ID_SCALE + i)
        .unwrap_or(ID_SCALE_AUTO);
    scale.radio(ID_SCALE_AUTO, ID_SCALE + SCALES_MBPS.len() - 1, scale_id);
    scale.sep();
    scale.item(
        ID_SEPARATE_UP,
        "Separate automatic scale for upload (two graphs)",
        o.separate_up_scale,
        o.layout == options::Layout::Split,
    );
    graph.sub("Scale", scale);

    let grid = Menu::new();
    for (i, (_, name)) in GRID_SECS.iter().enumerate() {
        grid.item(ID_GRID + i, name, false, true);
    }
    let grid_i = GRID_SECS
        .iter()
        .position(|(s, _)| *s == o.grid_secs)
        .unwrap_or(0);
    grid.radio(ID_GRID, ID_GRID + GRID_SECS.len() - 1, ID_GRID + grid_i);
    graph.sub("Vertical grid lines", grid);
    graph.item(ID_SCALE_LABEL, "Show scale label", o.scale_label, true);
    graph.sep();
    graph.item(ID_DOWN_COLOR, "Download color…", false, true);
    graph.item(ID_UP_COLOR, "Upload color…", false, true);
    graph.item(ID_RESET_COLORS, "Reset colors", false, true);

    let window = Menu::new();
    let transparency = Menu::new();
    for pct in (0..=MAX_TRANSPARENCY).step_by(10) {
        let label = if pct == 0 {
            "Solid".to_string()
        } else {
            format!("{pct}%")
        };
        transparency.item(ID_TRANSPARENCY + pct as usize / 10, &label, false, true);
    }
    transparency.radio(
        ID_TRANSPARENCY,
        ID_TRANSPARENCY + MAX_TRANSPARENCY as usize / 10,
        ID_TRANSPARENCY + o.transparency as usize / 10,
    );
    window.sub("Transparency", transparency);
    window.item(ID_ON_TOP, "Always on top", o.on_top, true);
    window.item(
        ID_CLICK_THROUGH,
        "Let clicks pass through (needs transparency + on top)",
        o.click_through,
        o.click_through_allowed(),
    );
    window.sep();
    let theme = Menu::new();
    for (i, (_, name)) in THEMES.iter().enumerate() {
        theme.item(ID_THEME + i, name, false, true);
    }
    let theme_i = THEMES.iter().position(|(t, _)| *t == o.theme).unwrap_or(0);
    theme.radio(ID_THEME, ID_THEME + THEMES.len() - 1, ID_THEME + theme_i);
    window.sub("Colors", theme);
    let text = Menu::new();
    for (i, (_, name)) in TEXT_SIZES.iter().enumerate() {
        text.item(ID_TEXT + i, name, false, true);
    }
    let text_i = TEXT_SIZES
        .iter()
        .position(|(p, _)| *p == o.text_pt)
        .unwrap_or(0);
    text.radio(ID_TEXT, ID_TEXT + TEXT_SIZES.len() - 1, ID_TEXT + text_i);
    window.sub("Text size", text);
    window.sep();
    window.item(ID_RESET_POSITION, "Move to screen corner", false, true);

    let menu = Menu::new();
    menu.item(
        ID_TOGGLE,
        if visible { "Hide graph" } else { "Show graph" },
        false,
        true,
    );
    menu.sep();
    menu.sub("Graph", graph);
    menu.sub("Window", window);
    menu.item(ID_BITS, "Show speeds in bits (Mbps)", o.bits, true);
    menu.item(ID_AUTOSTART, "Start with Windows", autostart, true);
    menu.sep();
    menu.item(ID_EXIT, "Exit", false, true);
    SetMenuDefaultItem(menu.0, ID_TOGGLE as u32, 0);
    menu
}

/// Applies a menu command that only changes options. Returns false if `cmd` isn't one.
fn apply_option(o: &mut Options, cmd: usize) -> bool {
    let in_range = |base: usize, len: usize| (base..base + len).contains(&cmd).then(|| cmd - base);
    if let Some(i) = in_range(ID_LAYOUT, LAYOUTS.len()) {
        o.layout = LAYOUTS[i].0;
    } else if let Some(i) = in_range(ID_STYLE, STYLES.len()) {
        o.style = STYLES[i].0;
    } else if cmd == ID_SCALE_AUTO {
        o.scale_mbps = 0;
    } else if let Some(i) = in_range(ID_SCALE, SCALES_MBPS.len()) {
        o.scale_mbps = SCALES_MBPS[i];
    } else if cmd == ID_SEPARATE_UP {
        o.separate_up_scale = !o.separate_up_scale;
    } else if let Some(i) = in_range(ID_GRID, GRID_SECS.len()) {
        o.grid_secs = GRID_SECS[i].0;
    } else if cmd == ID_SCALE_LABEL {
        o.scale_label = !o.scale_label;
    } else if cmd == ID_RESET_COLORS {
        o.down_color = options::DEFAULT_DOWN_COLOR;
        o.up_color = options::DEFAULT_UP_COLOR;
    } else if let Some(i) = in_range(ID_TRANSPARENCY, MAX_TRANSPARENCY as usize / 10 + 1) {
        o.transparency = i as u32 * 10;
    } else if cmd == ID_ON_TOP {
        o.on_top = !o.on_top;
    } else if cmd == ID_CLICK_THROUGH {
        o.click_through = !o.click_through;
    } else if let Some(i) = in_range(ID_THEME, THEMES.len()) {
        o.theme = THEMES[i].0;
    } else if let Some(i) = in_range(ID_TEXT, TEXT_SIZES.len()) {
        o.text_pt = TEXT_SIZES[i].0;
    } else if cmd == ID_BITS {
        o.bits = !o.bits;
    } else {
        return false;
    }
    true
}

/// Opens the Windows color picker; returns the chosen color, or None if cancelled.
unsafe fn pick_color(hwnd: HWND, initial: u32) -> Option<u32> {
    let mut custom = with_app(|a| a.custom_colors).unwrap_or([0x00FF_FFFF; 16]);
    let mut cc: CHOOSECOLORW = zeroed();
    cc.lStructSize = size_of::<CHOOSECOLORW>() as u32;
    cc.hwndOwner = hwnd;
    cc.rgbResult = initial;
    cc.lpCustColors = custom.as_mut_ptr();
    cc.Flags = CC_RGBINIT | CC_FULLOPEN;
    let ok = ChooseColorW(&mut cc) != 0;
    with_app(|a| a.custom_colors = custom);
    ok.then_some(cc.rgbResult)
}

unsafe fn show_menu(hwnd: HWND) {
    let o = opts();
    let visible = IsWindowVisible(hwnd) != 0;
    let autostart = settings::autostart_enabled();
    let menu = build_menu(visible, &o, autostart);

    let mut pt: POINT = zeroed();
    GetCursorPos(&mut pt);
    // Needed so the menu closes when the user clicks elsewhere.
    SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu.0,
        TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
        pt.x,
        pt.y,
        0,
        hwnd,
        null(),
    );
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu.0);

    let cmd = cmd as usize;
    let mut new = o;
    match cmd {
        0 => return,
        ID_TOGGLE => return toggle_graph(hwnd),
        ID_AUTOSTART => return settings::set_autostart(!autostart),
        ID_EXIT => {
            DestroyWindow(hwnd);
            return;
        }
        ID_RESET_POSITION => {
            let r = default_rect();
            SetWindowPos(
                hwnd,
                null_mut(),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            save_rect(hwnd);
            return show_graph(hwnd);
        }
        ID_DOWN_COLOR => match pick_color(hwnd, o.down_color) {
            Some(c) => new.down_color = c,
            None => return,
        },
        ID_UP_COLOR => match pick_color(hwnd, o.up_color) {
            Some(c) => new.up_color = c,
            None => return,
        },
        _ => {
            if !apply_option(&mut new, cmd) {
                return;
            }
        }
    }
    with_app(|a| a.opts = new);
    new.save();
    apply_window_options(hwnd, &new);
}

unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc: RECT = zeroed();
    GetClientRect(hwnd, &mut rc);
    let (w, h) = (rc.right.max(1), rc.bottom.max(1));
    let dpi = GetDpiForWindow(hwnd);

    // Draw off-screen, then copy, so the graph doesn't flicker.
    let mem = CreateCompatibleDC(hdc);
    let bmp = CreateCompatibleBitmap(hdc, w, h);
    let old = SelectObject(mem, bmp);
    let light = opts().light();
    with_app(|a| {
        let view = graph::View {
            history: &a.history,
            ticks: a.ticks,
            opts: &a.opts,
            light,
        };
        graph::draw(mem, w, h, dpi, &view)
    });
    BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old);
    DeleteObject(bmp);
    DeleteDC(mem);
    EndPaint(hwnd, &ps);
}

/// Edges resize, the "×" is a button, everything else drags the window.
unsafe fn hit_test(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    let x = (lparam & 0xFFFF) as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
    let mut r: RECT = zeroed();
    GetWindowRect(hwnd, &mut r);
    let dpi = GetDpiForWindow(hwnd);
    let b = graph::scale(6, dpi);
    let (left, right) = (x < r.left + b, x >= r.right - b);
    let (top, bottom) = (y < r.top + b, y >= r.bottom - b);
    let close = graph::close_rect(r.right - r.left, dpi, opts().text_pt);
    let (cx, cy) = (x - r.left, y - r.top);
    let in_close = cx >= close.left + b / 2 && cy < close.bottom && !top && !right;
    let hit = match (top, bottom, left, right) {
        (true, _, true, _) => HTTOPLEFT,
        (true, _, _, true) => HTTOPRIGHT,
        (_, true, true, _) => HTBOTTOMLEFT,
        (_, true, _, true) => HTBOTTOMRIGHT,
        (true, ..) => HTTOP,
        (_, true, ..) => HTBOTTOM,
        (_, _, true, _) => HTLEFT,
        (_, _, _, true) => HTRIGHT,
        _ if in_close => HTCLIENT,
        _ => HTCAPTION,
    };
    hit as LRESULT
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            tick(hwnd);
            0
        }
        WM_TRAY => {
            match lparam as u32 {
                WM_LBUTTONUP => toggle_graph(hwnd),
                WM_RBUTTONUP => show_menu(hwnd),
                _ => {}
            }
            0
        }
        WM_SHOW_EXISTING => {
            show_graph(hwnd);
            0
        }
        WM_CONTEXTMENU => {
            show_menu(hwnd);
            0
        }
        WM_NCHITTEST => hit_test(hwnd, lparam),
        // Double-clicking the "caption" would otherwise try to maximize.
        WM_NCLBUTTONDBLCLK => 0,
        WM_LBUTTONUP => {
            // Only the "×" area is client area, so any click here is on it.
            hide_graph(hwnd);
            0
        }
        WM_KEYDOWN if wparam == VK_ESCAPE as usize => {
            hide_graph(hwnd);
            0
        }
        // Windows light/dark mode may have changed.
        WM_SETTINGCHANGE => {
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam as *mut MINMAXINFO);
            let dpi = GetDpiForWindow(hwnd).max(96);
            mmi.ptMinTrackSize = POINT {
                x: graph::scale(180, dpi),
                y: graph::scale(70, dpi),
            };
            0
        }
        WM_EXITSIZEMOVE => {
            save_rect(hwnd);
            0
        }
        WM_DPICHANGED => {
            let r = &*(lparam as *const RECT);
            SetWindowPos(
                hwnd,
                null_mut(),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            0
        }
        WM_DESTROY => {
            KillTimer(hwnd, TIMER_ID);
            tray(hwnd, NIM_DELETE, null_mut(), "");
            save_rect(hwnd);
            PostQuitMessage(0);
            0
        }
        // Explorer restarted: put the tray icon back.
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            let icon = with_app(|a| a.tray_icon).unwrap_or(null_mut());
            tray(hwnd, NIM_ADD, icon, "Kaista");
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
