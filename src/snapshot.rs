//! Dev-only (feature "snapshot"): renders the graph in every style over synthetic traffic to one
//! BMP, so the look can be checked without Windows. Run with KAISTA_SNAPSHOT=<file.bmp>.

use std::collections::VecDeque;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use windows_sys::Win32::Graphics::Gdi::*;

use crate::apps::Apps;
use crate::graph::{self, Sample, View};
use crate::options::{Layout, Options, Style, Theme};

pub fn path() -> Option<String> {
    std::env::var("KAISTA_SNAPSHOT").ok()
}

/// Ten minutes of made-up traffic: a big download, a slower one, an upload, and noise.
fn synthetic(n: usize) -> VecDeque<Sample> {
    let mut seed = 12345u64;
    let mut rnd = move || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as f64 / (1u64 << 31) as f64
    };
    (0..n)
        .map(|t| {
            let t = t as f64;
            let mut d = 30_000.0 + 40_000.0 * rnd();
            let mut u = 8_000.0 + 10_000.0 * rnd();
            if (440.0..520.0).contains(&t) {
                d += 6_000_000.0 * (0.8 + 0.4 * rnd());
                u += 150_000.0 * rnd();
            }
            if (540.0..580.0).contains(&t) {
                d += 2_500_000.0 * (0.7 + 0.3 * rnd());
            }
            if (560.0..600.0).contains(&t) {
                u += 1_800_000.0 * (0.6 + 0.4 * rnd());
            }
            if rnd() < 0.04 {
                d += 1_500_000.0 * rnd();
            }
            (d, u)
        })
        .collect()
}

pub unsafe fn run(file: &str) {
    let history = synthetic(600);
    let ticks = 600;

    let mut variants: Vec<(Options, bool)> = Vec::new();
    for layout in [Layout::Overlap, Layout::Stacked, Layout::Split] {
        for style in [Style::Area, Style::Line, Style::Bars] {
            variants.push((
                Options {
                    layout,
                    style,
                    grid_secs: 30,
                    ..Options::default()
                },
                false,
            ));
        }
    }
    let light = Options {
        theme: Theme::Light,
        ..Options::default()
    };
    variants.push((
        Options {
            layout: Layout::Overlap,
            ..light
        },
        true,
    ));
    variants.push((
        Options {
            layout: Layout::Split,
            style: Style::Bars,
            separate_up_scale: true,
            ..light
        },
        true,
    ));
    variants.push((
        Options {
            bits: true,
            scale_mbps: 100,
            text_pt: 11,
            ..Options::default()
        },
        false,
    ));

    let apps_running = Apps::sample();
    let apps_admin = Apps::new();
    let apps_views = [&apps_running, &apps_admin];

    let (tw, th, gap, cols) = (320, 130, 8, 3);
    let tiles = variants.len() + apps_views.len();
    let rows = tiles.div_ceil(cols) as i32;
    let (w, h) = (cols as i32 * (tw + gap) + gap, rows * (th + gap) + gap);

    let mut bmi: BITMAPINFO = zeroed();
    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = w;
    bmi.bmiHeader.biHeight = -h;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;
    let mut bits: *mut core::ffi::c_void = null_mut();
    let dc = CreateCompatibleDC(null_mut());
    let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    let old = SelectObject(dc, bmp);
    PatBlt(dc, 0, 0, w, h, WHITENESS);

    let default = Options::default();
    let apps_tiles = apps_views.iter().map(|a| (&default, false, Some(*a)));
    let tiles = variants
        .iter()
        .map(|(o, l)| (o, *l, None))
        .chain(apps_tiles);
    for (i, (opts, light, apps)) in tiles.enumerate() {
        let (col, row) = ((i % cols) as i32, (i / cols) as i32);
        SetViewportOrgEx(
            dc,
            gap + col * (tw + gap),
            gap + row * (th + gap),
            null_mut(),
        );
        let view = View {
            history: &history,
            apps,
            ticks,
            opts,
            light,
        };
        graph::draw(dc, tw, th, 96, &view);
    }
    GdiFlush();

    write_bmp(file, &bmi, bits, w, h);
    SelectObject(dc, old);
    DeleteObject(bmp);
    DeleteDC(dc);
}

unsafe fn write_bmp(file: &str, bmi: &BITMAPINFO, bits: *const core::ffi::c_void, w: i32, h: i32) {
    let px = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
    let mut out = Vec::new();
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(54 + px.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(std::slice::from_raw_parts(
        &bmi.bmiHeader as *const _ as *const u8,
        40,
    ));
    out.extend_from_slice(px);
    let _ = std::fs::write(file, out);
}

/// KAISTA_SNAPSHOT_SETTINGS=<file.bmp> captures the settings window instead.
pub fn settings_path() -> Option<String> {
    std::env::var("KAISTA_SNAPSHOT_SETTINGS").ok()
}

pub unsafe fn settings(file: &str) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    // Real app state, so the interface list shows this machine's interfaces.
    crate::APP.with(|a| {
        *a.borrow_mut() = Some(crate::App {
            counters: crate::net::Counters::new(),
            choices: crate::net::Choices::new(),
            history: VecDeque::new(),
            ticks: 0,
            last: std::time::Instant::now(),
            total: (0, 0),
            opts: Options::default(),
            tray_icon: null_mut(),
            custom_colors: [0; 16],
            show_apps: false,
            apps: Apps::new(),
        })
    });
    std::thread::sleep(std::time::Duration::from_millis(500));
    crate::with_app(|a| a.counters.poll(&a.choices));
    crate::settings_window::open(null_mut());
    let dlg = GetForegroundWindow();
    let mut msg: MSG = zeroed();
    for _ in 0..50 {
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
            DispatchMessageW(&msg);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut r: RECT = zeroed();
    GetWindowRect(dlg, &mut r);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let mut bmi: BITMAPINFO = zeroed();
    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = w;
    bmi.bmiHeader.biHeight = -h;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;
    let mut bits: *mut core::ffi::c_void = null_mut();
    let dc = CreateCompatibleDC(null_mut());
    let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    let old = SelectObject(dc, bmp);
    let src = GetWindowDC(dlg);
    BitBlt(dc, 0, 0, w, h, src, 0, 0, SRCCOPY);
    ReleaseDC(dlg, src);
    GdiFlush();
    write_bmp(file, &bmi, bits, w, h);
    SelectObject(dc, old);
    DeleteObject(bmp);
    DeleteDC(dc);
}
