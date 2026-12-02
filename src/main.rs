//! Kaista: a tray icon with a live download/upload graph that pops up on click.

#![windows_subsystem = "windows"]

mod apps;
mod graph;
mod net;
mod options;
mod settings;
mod settings_window;
mod shell;
#[cfg(feature = "snapshot")]
mod snapshot;
mod traffic;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Instant;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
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
use options::Options;
use settings::Autostart;

const CLASS: &str = "KaistaGraph";
const WM_TRAY: u32 = WM_APP + 1;
const WM_SHOW_EXISTING: u32 = WM_APP + 2;
const TIMER_ID: usize = 1;
const TRAY_ID: u32 = 1;
const HISTORY: usize = 3600;
/// Tells a copy started by "Restart as administrator" to wait for the old one to exit.
const RESTARTED_ARG: &str = "--restarted";

// Menu command ids.
const ID_TOGGLE: usize = 1;
const ID_SETTINGS: usize = 2;
const ID_AUTOSTART: usize = 3;
const ID_EXIT: usize = 9;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
/// Set by a double-click on the tray icon, whose second button-up shouldn't toggle again.
static SKIP_TRAY_UP: AtomicBool = AtomicBool::new(false);

struct App {
    counters: net::Counters,
    /// Which interfaces the user chose to count or not.
    choices: net::Choices,
    history: VecDeque<Sample>,
    ticks: u64,
    last: Instant,
    total: (u64, u64),
    opts: Options,
    tray_icon: HICON,
    custom_colors: [u32; 16],
    /// Showing the per-app list instead of the graph.
    show_apps: bool,
    apps: apps::Apps,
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
        #[cfg(feature = "snapshot")]
        if let Some(file) = snapshot::settings_path() {
            snapshot::settings(&file);
            return;
        }

        if !single_instance() {
            // Already running: just pop up the existing graph, letting it take the foreground.
            let existing = FindWindowW(wide(CLASS).as_ptr(), null());
            if !existing.is_null() {
                let mut pid = 0;
                GetWindowThreadProcessId(existing, &mut pid);
                AllowSetForegroundWindow(pid);
                PostMessageW(existing, WM_SHOW_EXISTING, 0, 0);
            }
            return;
        }

        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let elevated = traffic::is_elevated();
        settings::repair_autostart(elevated);
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            Ordering::Relaxed,
        );

        let hinstance = GetModuleHandleW(null());
        let class = wide(CLASS);
        let icon = |metric| {
            let size = GetSystemMetrics(metric);
            LoadImageW(hinstance, 1 as _, IMAGE_ICON, size, size, LR_SHARED)
        };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance,
            hIcon: icon(SM_CXICON),
            hIconSm: icon(SM_CXSMICON),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassExW(&wc);

        let r = initial_rect();
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED,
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
        // When running as administrator, let Explorer and a non-elevated second instance through.
        for msg in [
            WM_TRAY,
            WM_SHOW_EXISTING,
            TASKBAR_CREATED.load(Ordering::Relaxed),
        ] {
            ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, null_mut());
        }

        let opts = Options::load();
        let history = VecDeque::with_capacity(HISTORY);
        let icon = graph::tray_icon(&history, opts.down_color, opts.up_color);
        APP.with(|a| {
            *a.borrow_mut() = Some(App {
                counters: net::Counters::new(),
                choices: net::load_choices(),
                history,
                ticks: 0,
                last: Instant::now(),
                total: (0, 0),
                opts,
                tray_icon: icon,
                custom_colors: [0x00FF_FFFF; 16],
                show_apps: false,
                apps: apps::Apps::new(),
            })
        });
        set_show_apps(hwnd, settings::get_u32("View").unwrap_or(0) == 1);
        apply_window_options(hwnd, &opts);
        tray(hwnd, NIM_ADD, icon, "Kaista");
        SetTimer(hwnd, TIMER_ID, 1000, None);
        if settings::get_u32("Visible").unwrap_or(1) != 0 {
            show_graph(hwnd);
        }

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if !settings_window::translate(&msg) {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

/// Takes the single-instance lock. A copy restarted as administrator waits for the old one to
/// exit. Returns false if Kaista is already running.
unsafe fn single_instance() -> bool {
    let restarted = std::env::args().any(|a| a == RESTARTED_ARG);
    let name = wide("Local\\Kaista.SingleInstance");
    for _ in 0..50 {
        let mutex = CreateMutexW(null(), 0, name.as_ptr());
        // An elevated instance's mutex can't be opened by a normal one: access denied.
        let err = GetLastError();
        if !mutex.is_null() && err != ERROR_ALREADY_EXISTS {
            return true; // Held until the process exits.
        }
        if !mutex.is_null() {
            CloseHandle(mutex);
        }
        if !restarted {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// Starts Kaista again as administrator (after a UAC prompt) and exits this copy.
unsafe fn restart_as_admin(hwnd: HWND) {
    let mut path = vec![0u16; 32768];
    let len = GetModuleFileNameW(null_mut(), path.as_mut_ptr(), path.len() as u32) as usize;
    path.truncate(len);
    path.push(0);
    let (verb, args) = (wide("runas"), wide(RESTARTED_ARG));
    let mut info: SHELLEXECUTEINFOW = zeroed();
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.hwnd = hwnd;
    info.lpVerb = verb.as_ptr();
    info.lpFile = path.as_ptr();
    info.lpParameters = args.as_ptr();
    info.nShow = SW_SHOWNORMAL;
    // Fails if the user says no at the UAC prompt; then keep running.
    if ShellExecuteExW(&mut info) != 0 {
        settings::set_u32("Visible", 1);
        DestroyWindow(hwnd);
    }
}

/// Switches between the graph and the per-app list.
unsafe fn set_show_apps(hwnd: HWND, show: bool) {
    with_app(|a| {
        a.show_apps = show;
        if show {
            a.apps.start();
        }
    });
    settings::set_u32("View", show as u32);
    InvalidateRect(hwnd, null(), 0);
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

/// Transparency, always-on-top and click-through. The window isn't a tool window, so it's
/// listed in Alt+Tab.
unsafe fn apply_window_options(hwnd: HWND, o: &Options) {
    let mut ex = WS_EX_LAYERED;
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

/// Stores, saves and applies new options.
unsafe fn set_options(hwnd: HWND, new: Options) {
    with_app(|a| a.opts = new);
    new.save();
    apply_window_options(hwnd, &new);
}

/// Moves the graph to its default place in the screen corner and shows it.
unsafe fn move_to_corner(hwnd: HWND) {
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
    show_graph(hwnd);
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
        let (rx, tx) = a.counters.poll(&a.choices);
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
        if a.show_apps {
            a.apps.update();
        }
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
        settings_window::update_interfaces();
    }
}

/// Counts an interface or not, as the user ticked it in the settings.
fn set_interface_counted(id: &str, counted: bool) {
    with_app(|a| {
        let auto = a
            .counters
            .interfaces
            .iter()
            .find(|i| i.id == id)
            .map(|i| i.auto);
        // Only differences from the default are kept, so they survive better defaults later.
        if auto == Some(counted) {
            a.choices.remove(id);
        } else {
            a.choices.insert(id.to_string(), counted);
        }
        net::save_choices(&a.choices);
    });
}

unsafe fn show_graph(hwnd: HWND) {
    let was_visible = IsWindowVisible(hwnd) != 0;
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    if !was_visible {
        shell::remove_taskbar_button(hwnd);
    }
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

/// Shows the graph in front and active, on a screen and on the current virtual desktop.
unsafe fn bring_up(hwnd: HWND) {
    if shell::is_cloaked(hwnd) {
        // It's on another virtual desktop; when shown again, it appears on this one.
        ShowWindow(hwnd, SW_HIDE);
    }
    if !shell::on_a_screen(hwnd) {
        move_to_corner(hwnd);
    }
    show_graph(hwnd);
    SetForegroundWindow(hwnd);
}

/// A click on the tray icon hides the graph only if the user can see it; if it's covered or
/// elsewhere, the click brings it up instead.
unsafe fn tray_click(hwnd: HWND) {
    if shell::in_view(hwnd) {
        hide_graph(hwnd);
    } else {
        bring_up(hwnd);
    }
}

unsafe fn build_menu(visible: bool, autostart: Autostart) -> HMENU {
    let menu = CreatePopupMenu();
    let item = |id: usize, text: &str, flags: MENU_ITEM_FLAGS| {
        AppendMenuW(menu, MF_STRING | flags, id, wide(text).as_ptr());
    };
    let toggle = if visible { "Hide graph" } else { "Show graph" };
    item(ID_TOGGLE, toggle, 0);
    item(ID_SETTINGS, "Settings…", 0);
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    let mut flags = if autostart == Autostart::Off {
        0
    } else {
        MF_CHECKED
    };
    // Only an administrator can remove the administrator task.
    if autostart == Autostart::Admin && !traffic::is_elevated() {
        flags |= MF_GRAYED;
    }
    item(ID_AUTOSTART, "Start with Windows", flags);
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    item(ID_EXIT, "Exit", 0);
    SetMenuDefaultItem(menu, ID_TOGGLE as u32, 0);
    menu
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
    let visible = shell::in_view(hwnd);
    let autostart = settings::autostart();
    let menu = build_menu(visible, autostart);

    let mut pt: POINT = zeroed();
    GetCursorPos(&mut pt);
    // Needed so the menu closes when the user clicks elsewhere.
    SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
        pt.x,
        pt.y,
        0,
        hwnd,
        null(),
    );
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);

    match cmd as usize {
        ID_TOGGLE if visible => hide_graph(hwnd),
        ID_TOGGLE => bring_up(hwnd),
        ID_SETTINGS => settings_window::open(hwnd),
        ID_AUTOSTART => {
            settings::set_autostart(match autostart {
                Autostart::Off => Autostart::On,
                _ => Autostart::Off,
            });
            settings_window::refresh();
        }
        ID_EXIT => {
            DestroyWindow(hwnd);
        }
        _ => {}
    }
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
            apps: a.show_apps.then_some(&a.apps),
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

#[derive(Clone, Copy)]
enum Button {
    Close,
    SwitchView,
    RestartAsAdmin,
}

/// The button at client point (x, y) of the graph window, if any.
unsafe fn button_at(hwnd: HWND, x: i32, y: i32) -> Option<Button> {
    let mut rc: RECT = zeroed();
    GetClientRect(hwnd, &mut rc);
    let dpi = GetDpiForWindow(hwnd);
    let pt = opts().text_pt;
    let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
    let needs_admin =
        with_app(|a| a.show_apps && matches!(a.apps.status, apps::Status::NeedsAdmin));
    if inside(graph::close_rect(rc.right, dpi, pt)) {
        Some(Button::Close)
    } else if inside(graph::view_switch_rect(rc.right, dpi, pt)) {
        Some(Button::SwitchView)
    } else if needs_admin == Some(true) && inside(graph::restart_rect(rc.right, rc.bottom, dpi, pt))
    {
        Some(Button::RestartAsAdmin)
    } else {
        None
    }
}

/// Edges resize, the buttons are buttons, everything else drags the window.
unsafe fn hit_test(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    let x = (lparam & 0xFFFF) as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
    let mut r: RECT = zeroed();
    GetWindowRect(hwnd, &mut r);
    let dpi = GetDpiForWindow(hwnd);
    let b = graph::scale(6, dpi);
    let (left, right) = (x < r.left + b, x >= r.right - b);
    let (top, bottom) = (y < r.top + b, y >= r.bottom - b);
    let on_button = button_at(hwnd, x - r.left, y - r.top).is_some();
    let hit = match (top, bottom, left, right) {
        (true, _, true, _) => HTTOPLEFT,
        (true, _, _, true) => HTTOPRIGHT,
        (_, true, true, _) => HTBOTTOMLEFT,
        (_, true, _, true) => HTBOTTOMRIGHT,
        (true, ..) => HTTOP,
        (_, true, ..) => HTBOTTOM,
        (_, _, true, _) => HTLEFT,
        (_, _, _, true) => HTRIGHT,
        _ if on_button => HTCLIENT,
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
                WM_LBUTTONUP => {
                    if !SKIP_TRAY_UP.swap(false, Ordering::Relaxed) {
                        tray_click(hwnd);
                    }
                }
                // Double-clicking opens the graph rather than toggling it twice.
                WM_LBUTTONDBLCLK => {
                    SKIP_TRAY_UP.store(true, Ordering::Relaxed);
                    bring_up(hwnd);
                }
                WM_RBUTTONUP => show_menu(hwnd),
                _ => {}
            }
            0
        }
        WM_SHOW_EXISTING => {
            bring_up(hwnd);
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
            // Only the buttons are client area.
            let (x, y) = (
                (lparam & 0xFFFF) as i16 as i32,
                (lparam >> 16) as i16 as i32,
            );
            match button_at(hwnd, x, y) {
                Some(Button::Close) => hide_graph(hwnd),
                Some(Button::SwitchView) => {
                    let show = with_app(|a| !a.show_apps).unwrap_or(false);
                    set_show_apps(hwnd, show);
                }
                Some(Button::RestartAsAdmin) => restart_as_admin(hwnd),
                None => {}
            }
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
            if with_app(|a| matches!(a.apps.status, apps::Status::Running)) == Some(true) {
                traffic::stop();
            }
            tray(hwnd, NIM_DELETE, null_mut(), "");
            save_rect(hwnd);
            PostQuitMessage(0);
            0
        }
        // Explorer restarted: put the tray icon back.
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            let icon = with_app(|a| a.tray_icon).unwrap_or(null_mut());
            tray(hwnd, NIM_ADD, icon, "Kaista");
            if IsWindowVisible(hwnd) != 0 {
                shell::remove_taskbar_button(hwnd);
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
