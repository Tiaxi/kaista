//! Drawing: the graph window, the live tray icon, and number formatting.

use std::collections::VecDeque;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{POINT, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DrawIconEx, GetSystemMetrics, DI_NORMAL, HICON, ICONINFO, SM_CXSMICON,
};

use crate::apps::{Apps, Status};
use crate::options::{Layout, Options, Style, BAR_SECONDS};
use crate::wide;

/// One second of traffic: bytes/s (down, up).
pub type Sample = (f64, f64);

/// A GDI COLORREF (0x00BBGGRR).
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

/// `t` of `a` blended with `1 - t` of `b`.
fn mix(a: u32, b: u32, t: f64) -> u32 {
    let ch = |c: u32, shift: u32| ((c >> shift) & 0xFF) as f64;
    let blend = |shift| ((ch(a, shift) * t + ch(b, shift) * (1.0 - t)).round() as u32) << shift;
    blend(0) | blend(8) | blend(16)
}

/// Combines two colors channel by channel, e.g. with `u32::max` to lighten.
fn channelwise(a: u32, b: u32, pick: fn(u32, u32) -> u32) -> u32 {
    (0..3)
        .map(|i| pick((a >> (8 * i)) & 0xFF, (b >> (8 * i)) & 0xFF) << (8 * i))
        .sum()
}

struct Palette {
    bg: u32,
    grid: u32,
    axis: u32,
    muted: u32,
    /// Ordinary text, e.g. app names.
    fg: u32,
    down: u32,
    up: u32,
    down_fill: u32,
    up_fill: u32,
    /// Where download and upload areas overlap in the one-graph layout.
    both_fill: u32,
    down_text: u32,
    up_text: u32,
}

/// How strongly area fills show their color over the background (1.0 = solid), as in DU Meter.
const FILL_STRENGTH: f64 = 0.85;

/// The overlap of download and upload: the brighter of the two in each channel, so DU Meter's
/// red and green make orange.
fn overlap(down: u32, up: u32, bg: u32) -> u32 {
    channelwise(
        mix(down, bg, FILL_STRENGTH),
        mix(up, bg, FILL_STRENGTH),
        u32::max,
    )
}

fn palette(o: &Options, light: bool) -> Palette {
    let (down, up) = (o.down_color, o.up_color);
    if light {
        let bg = rgb(250, 250, 251);
        let ink = rgb(0, 0, 0);
        Palette {
            bg,
            grid: rgb(226, 229, 233),
            axis: rgb(180, 186, 194),
            muted: rgb(96, 102, 110),
            fg: rgb(32, 36, 42),
            down,
            up,
            down_fill: mix(down, bg, FILL_STRENGTH),
            up_fill: mix(up, bg, FILL_STRENGTH),
            both_fill: overlap(down, up, bg),
            down_text: mix(down, ink, 0.70),
            up_text: mix(up, ink, 0.70),
        }
    } else {
        let bg = rgb(16, 20, 24);
        let white = rgb(255, 255, 255);
        Palette {
            bg,
            grid: rgb(42, 48, 56),
            axis: rgb(78, 86, 96),
            muted: rgb(130, 138, 148),
            fg: rgb(222, 226, 231),
            down,
            up,
            down_fill: mix(down, bg, FILL_STRENGTH),
            up_fill: mix(up, bg, FILL_STRENGTH),
            both_fill: overlap(down, up, bg),
            down_text: mix(down, white, 0.80),
            up_text: mix(up, white, 0.80),
        }
    }
}

pub fn scale(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

fn header_height(dpi: u32, text_pt: u32) -> i32 {
    scale((text_pt as i32 * 22 + 4) / 9, dpi)
}

/// The "Apps"/"Graph" switch left of the "×", in client coordinates.
pub fn view_switch_rect(width: i32, dpi: u32, text_pt: u32) -> RECT {
    let close = close_rect(width, dpi, text_pt);
    RECT {
        left: close.left - scale(text_pt as i32 * 5, dpi),
        right: close.left,
        ..close
    }
}

/// The "Restart as administrator" button of the per-app view, in client coordinates.
pub fn restart_rect(width: i32, height: i32, dpi: u32, text_pt: u32) -> RECT {
    let hh = header_height(dpi, text_pt);
    let bottom = height - scale(4, dpi);
    let w = (width - scale(16, dpi)).min(scale(text_pt as i32 * 20, dpi));
    let top = (hh + (bottom - hh) / 2).min(bottom - hh);
    RECT {
        left: (width - w) / 2,
        top,
        right: (width + w) / 2,
        bottom: top + hh,
    }
}

/// The "×" hide button in the top-right corner, in client coordinates.
pub fn close_rect(width: i32, dpi: u32, text_pt: u32) -> RECT {
    let hh = header_height(dpi, text_pt);
    RECT {
        left: width - hh,
        top: 0,
        right: width,
        bottom: hh,
    }
}

// ---------- formatting ----------

/// Picks a display unit for a rate in bytes/s: (bytes per unit, label, is_base_unit).
fn rate_unit(bytes_per_sec: f64, bits: bool) -> (f64, &'static str, bool) {
    if bits {
        let b = bytes_per_sec * 8.0;
        if b < 1e3 {
            (1.0 / 8.0, "bps", true)
        } else if b < 1e6 {
            (1e3 / 8.0, "Kbps", false)
        } else if b < 1e9 {
            (1e6 / 8.0, "Mbps", false)
        } else {
            (1e9 / 8.0, "Gbps", false)
        }
    } else {
        const K: f64 = 1024.0;
        if bytes_per_sec < K {
            (1.0, "B/s", true)
        } else if bytes_per_sec < K * K {
            (K, "KB/s", false)
        } else if bytes_per_sec < K * K * K {
            (K * K, "MB/s", false)
        } else {
            (K * K * K, "GB/s", false)
        }
    }
}

pub fn fmt_rate(bytes_per_sec: f64, bits: bool) -> String {
    let (div, label, base) = rate_unit(bytes_per_sec, bits);
    let x = bytes_per_sec / div;
    if x < 10.0 && !base {
        format!("{x:.1} {label}")
    } else {
        format!("{x:.0} {label}")
    }
}

pub fn fmt_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// Rounds the peak up to a 1/2/5 step in its display unit, so the scale label reads cleanly.
pub fn nice_scale(peak: f64, bits: bool) -> f64 {
    let floor = if bits { 100_000.0 / 8.0 } else { 10.0 * 1024.0 };
    let v = peak.max(floor);
    let (div, _, _) = rate_unit(v, bits);
    let x = v / div;
    let mag = 10f64.powf(x.log10().floor());
    let f = x / mag;
    let step = if f <= 1.0 {
        1.0
    } else if f <= 2.0 {
        2.0
    } else if f <= 5.0 {
        5.0
    } else {
        10.0
    };
    step * mag * div
}

fn peak(samples: impl Iterator<Item = f64>) -> f64 {
    samples.fold(0.0, f64::max)
}

/// The newest `n` samples, newest first.
fn newest(history: &VecDeque<Sample>, n: usize) -> Vec<Sample> {
    history.iter().rev().take(n).copied().collect()
}

/// Full-scale values (download, upload) in bytes/s.
fn scales(visible: &[Sample], o: &Options) -> (f64, f64) {
    let fixed = (o.scale_mbps > 0).then(|| o.scale_mbps as f64 * 1e6 / 8.0);
    let auto = |p: f64| nice_scale(p, o.bits);
    let down = peak(visible.iter().map(|s| s.0));
    let up = peak(visible.iter().map(|s| s.1));
    match o.layout {
        Layout::Stacked => {
            let s = fixed.unwrap_or_else(|| auto(peak(visible.iter().map(|s| s.0 + s.1))));
            (s, s)
        }
        Layout::Split if o.separate_up_scale => (fixed.unwrap_or_else(|| auto(down)), auto(up)),
        _ => {
            let s = fixed.unwrap_or_else(|| auto(down.max(up)));
            (s, s)
        }
    }
}

// ---------- graph window ----------

pub struct View<'a> {
    pub history: &'a VecDeque<Sample>,
    /// Set to show the per-app list instead of the graph.
    pub apps: Option<&'a Apps>,
    /// Samples recorded since start; keeps bars and grid lines aligned as the graph scrolls.
    pub ticks: u64,
    pub opts: &'a Options,
    pub light: bool,
}

/// Where one sample (or bar) lands: x range plus (base, edge) y for download and upload.
struct Column {
    left: i32,
    right: i32,
    down: (i32, i32),
    up: (i32, i32),
}

struct Plot {
    rect: RECT,
    /// Baseline: the bottom, or the middle line in the two-graph layout.
    mid: i32,
    scale_down: f64,
    scale_up: f64,
    layout: Layout,
}

impl Plot {
    fn map(&self, (d, u): Sample) -> ((i32, i32), (i32, i32)) {
        let m =
            |v: f64, sc: f64, span: i32| ((v / sc).clamp(0.0, 1.0) * span as f64).round() as i32;
        let (top, bottom, mid) = (self.rect.top, self.rect.bottom, self.mid);
        let h = bottom - top;
        match self.layout {
            Layout::Overlap => (
                (bottom, bottom - m(d, self.scale_down, h)),
                (bottom, bottom - m(u, self.scale_down, h)),
            ),
            Layout::Stacked => {
                let uy = bottom - m(u, self.scale_down, h);
                ((uy, bottom - m(d + u, self.scale_down, h)), (bottom, uy))
            }
            Layout::Split => (
                (mid, mid - m(d, self.scale_down, mid - top)),
                (mid, mid + m(u, self.scale_up, bottom - mid)),
            ),
        }
    }
}

pub unsafe fn draw(dc: HDC, w: i32, h: i32, dpi: u32, v: &View) {
    let o = v.opts;
    let p = palette(o, v.light);
    let s = |x: i32| scale(x, dpi);
    fill(
        dc,
        RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        },
        p.bg,
    );

    let hh = header_height(dpi, o.text_pt);
    let pad = s(4);
    let rect = RECT {
        left: pad,
        top: hh,
        right: w - pad,
        bottom: (h - pad).max(hh + 2),
    };
    let scales = match v.apps {
        Some(apps) => {
            draw_apps(dc, w, h, dpi, apps, o, &p);
            None
        }
        None => Some(draw_plot(dc, rect, dpi, v, &p)),
    };

    // Header: current speeds, scale, view switch, hide button.
    let font = ui_font(dpi, o.text_pt, FW_SEMIBOLD as i32);
    let old_font = SelectObject(dc, font);
    SetBkMode(dc, TRANSPARENT as _);

    let cur = v.history.back().copied().unwrap_or((0.0, 0.0));
    let down = utf16(&format!("↓ {}", fmt_rate(cur.0, o.bits)));
    let up = utf16(&format!("↑ {}", fmt_rate(cur.1, o.bits)));
    let text_h = extent(dc, &down).cy;
    let ty = (hh - text_h) / 2;

    let mut x = s(6);
    text(dc, x, ty, &down, p.down_text);
    x += extent(dc, &down).cx + s(12);
    text(dc, x, ty, &up, p.up_text);
    x += extent(dc, &up).cx + s(12);

    let close = close_rect(w, dpi, o.text_pt);
    let switch = view_switch_rect(w, dpi, o.text_pt);
    let switch_label = utf16(if v.apps.is_some() { "Graph" } else { "Apps" });
    let sx = switch.left + (switch.right - switch.left - extent(dc, &switch_label).cx) / 2;
    if sx >= x {
        text(dc, sx, ty, &switch_label, p.muted);
    }
    if let (true, Some((scale_down, scale_up))) = (o.scale_label, scales) {
        let label = utf16(&fmt_rate(scale_down, o.bits));
        let label_x = switch.left - extent(dc, &label).cx;
        if label_x >= x {
            text(dc, label_x, ty, &label, p.muted);
        }
        if o.layout == Layout::Split && o.separate_up_scale {
            // Bottom-left, over the oldest data, on a backing so the bars don't run through it.
            let label = utf16(&fmt_rate(scale_up, o.bits));
            let size = extent(dc, &label);
            let (lx, ly) = (rect.left + s(2), rect.bottom - text_h - s(1));
            fill(
                dc,
                RECT {
                    left: lx - s(2),
                    top: ly,
                    right: lx + size.cx + s(2),
                    bottom: ly + size.cy,
                },
                p.bg,
            );
            text(dc, lx, ly, &label, p.muted);
        }
    }
    let cross = utf16("×");
    let cx = close.left + (close.right - close.left - extent(dc, &cross).cx) / 2;
    text(dc, cx, ty, &cross, p.muted);

    SelectObject(dc, old_font);
    DeleteObject(font);
}

/// The per-app view: one row per app with its download and upload speed.
unsafe fn draw_apps(dc: HDC, w: i32, h: i32, dpi: u32, apps: &Apps, o: &Options, p: &Palette) {
    let s = |x: i32| scale(x, dpi);
    let hh = header_height(dpi, o.text_pt);
    let body = RECT {
        left: s(6),
        top: hh,
        right: w - s(6),
        bottom: h - s(4),
    };
    let font = ui_font(dpi, o.text_pt, FW_NORMAL as i32);
    let old_font = SelectObject(dc, font);
    SetBkMode(dc, TRANSPARENT as _);

    let message = |text: &str, r: RECT, color: u32| {
        let t = utf16(text);
        let mut r = r;
        SetTextColor(dc, color);
        DrawTextW(
            dc,
            t.as_ptr(),
            t.len() as i32,
            &mut r,
            DT_CENTER | DT_WORDBREAK | DT_NOPREFIX,
        );
    };
    match apps.status {
        Status::NeedsAdmin => {
            let button = restart_rect(w, h, dpi, o.text_pt);
            let above = RECT {
                top: body.top + s(4),
                bottom: button.top - s(4),
                ..body
            };
            message("Per-app speeds need administrator rights.", above, p.muted);
            let frame = CreateSolidBrush(p.axis);
            FrameRect(dc, &button, frame);
            DeleteObject(frame);
            let label = utf16("Restart as administrator");
            let mut r = button;
            SetTextColor(dc, p.fg);
            DrawTextW(
                dc,
                label.as_ptr(),
                label.len() as i32,
                &mut r,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        }
        Status::Failed(err) => {
            let text = format!("Couldn't start per-app monitoring (Windows error {err}).");
            message(&text, body, p.muted);
        }
        Status::Running if apps.rows.is_empty() => {
            message("No apps are using the network.", body, p.muted);
        }
        Status::Running => {
            let sample = utf16(&format!("{}  ", fmt_rate(999.9 * 1024.0 * 1024.0, o.bits)));
            let text_h = extent(dc, &sample).cy;
            let col_w = extent(dc, &sample).cx;
            let row_h = text_h + s(4);
            let icon = s(16);
            let up_right = body.right;
            let down_right = up_right - col_w;
            let name_left = body.left + icon + s(6);
            let mut y = body.top + s(2);
            for row in &apps.rows {
                if y + row_h > body.bottom {
                    break;
                }
                if !row.icon.is_null() {
                    DrawIconEx(
                        dc,
                        body.left,
                        y + (row_h - icon) / 2,
                        row.icon,
                        icon,
                        icon,
                        0,
                        null_mut(),
                        DI_NORMAL,
                    );
                }
                let ty = y + (row_h - text_h) / 2;
                let mut name_rect = RECT {
                    left: name_left,
                    top: ty,
                    right: down_right - col_w - s(4),
                    bottom: ty + text_h,
                };
                if name_rect.right > name_rect.left {
                    let name = utf16(&row.name);
                    SetTextColor(dc, p.fg);
                    DrawTextW(
                        dc,
                        name.as_ptr(),
                        name.len() as i32,
                        &mut name_rect,
                        DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                    );
                }
                for (rate, right, color) in [
                    (row.down, down_right, p.down_text),
                    (row.up, up_right, p.up_text),
                ] {
                    let (label, color) = if rate > 0.0 {
                        (utf16(&fmt_rate(rate, o.bits)), color)
                    } else {
                        (utf16("–"), p.muted)
                    };
                    text(dc, right - extent(dc, &label).cx, ty, &label, color);
                }
                y += row_h;
            }
        }
    }
    SelectObject(dc, old_font);
    DeleteObject(font);
}

/// Draws the graph itself into `rect`; returns the (download, upload) full-scale values.
unsafe fn draw_plot(dc: HDC, rect: RECT, dpi: u32, v: &View, p: &Palette) -> (f64, f64) {
    let o = v.opts;
    let s = |x: i32| scale(x, dpi);
    let plot_h = rect.bottom - rect.top;
    let step = s(2).max(1);
    let n = ((rect.right - rect.left) / step + 1).max(1) as usize;
    let visible = newest(v.history, n);
    let (scale_down, scale_up) = scales(&visible, o);
    let mid = if o.layout == Layout::Split {
        rect.top + plot_h / 2
    } else {
        rect.bottom
    };
    let plot = Plot {
        rect,
        mid,
        scale_down,
        scale_up,
        layout: o.layout,
    };

    // Sample i (0 = newest) has absolute index ticks-1-i; this is its right edge.
    let x_of = |abs: i64| rect.right - (v.ticks as i64 - 1 - abs) as i32 * step;

    // Grid.
    if o.layout == Layout::Split {
        hline(dc, rect.left, rect.right, (rect.top + mid) / 2, p.grid);
        hline(dc, rect.left, rect.right, (mid + rect.bottom) / 2, p.grid);
    } else {
        for i in 1..4 {
            hline(
                dc,
                rect.left,
                rect.right,
                rect.bottom - plot_h * i / 4,
                p.grid,
            );
        }
    }
    if o.grid_secs > 0 {
        let newest_abs = v.ticks as i64 - 1;
        for i in 0..n as i64 {
            let abs = newest_abs - i;
            if abs.rem_euclid(o.grid_secs as i64) == 0 {
                let x = x_of(abs);
                fill(
                    dc,
                    RECT {
                        left: x,
                        top: rect.top,
                        right: x + 1,
                        bottom: rect.bottom,
                    },
                    p.grid,
                );
            }
        }
    }
    if o.layout == Layout::Split {
        hline(dc, rect.left, rect.right, mid, p.axis);
    }

    // Data.
    if !visible.is_empty() {
        match o.style {
            Style::Area | Style::Line => {
                let cols: Vec<Column> = visible
                    .iter()
                    .enumerate()
                    .map(|(i, smp)| {
                        let x = rect.right - i as i32 * step;
                        let (down, up) = plot.map(*smp);
                        Column {
                            left: x,
                            right: x,
                            down,
                            up,
                        }
                    })
                    .collect();
                if o.style == Style::Area {
                    area(dc, &cols, |c| c.down, p.down_fill);
                    area(dc, &cols, |c| c.up, p.up_fill);
                    if o.layout == Layout::Overlap {
                        // The part under both curves (the lower of the two) gets the mixed color.
                        area(dc, &cols, |c| (c.down.0, c.down.1.max(c.up.1)), p.both_fill);
                    }
                    edge(dc, &cols, |c| c.down, p.down, 1);
                    edge(dc, &cols, |c| c.up, p.up, 1);
                } else {
                    edge(dc, &cols, |c| c.down, p.down, s(2).max(1));
                    edge(dc, &cols, |c| c.up, p.up, s(2).max(1));
                }
            }
            Style::Bars => {
                let gap = s(1).max(1);
                for col in bars(&visible, v.ticks, &plot, x_of, step) {
                    let (left, right) = (col.left + gap, col.right);
                    if right <= left {
                        continue;
                    }
                    if o.layout == Layout::Overlap {
                        // Side by side: download left half, upload right half.
                        let half = left + (right - left) / 2;
                        bar(dc, left, half, col.down, p.down);
                        bar(dc, half, right, col.up, p.up);
                    } else {
                        bar(dc, left, right, col.down, p.down);
                        bar(dc, left, right, col.up, p.up);
                    }
                }
            }
        }
    }

    (scale_down, scale_up)
}

/// Groups samples into BAR_SECONDS-wide bars aligned to absolute time, averaging each.
fn bars(
    visible: &[Sample],
    ticks: u64,
    plot: &Plot,
    x_of: impl Fn(i64) -> i32,
    step: i32,
) -> Vec<Column> {
    let mut groups: Vec<(i64, f64, f64, u32)> = Vec::new();
    for (i, (d, u)) in visible.iter().enumerate() {
        let id = (ticks as i64 - 1 - i as i64).div_euclid(BAR_SECONDS);
        match groups.last_mut() {
            Some(g) if g.0 == id => {
                g.1 += d;
                g.2 += u;
                g.3 += 1;
            }
            _ => groups.push((id, *d, *u, 1)),
        }
    }
    groups
        .into_iter()
        .map(|(id, d, u, count)| {
            let first = id * BAR_SECONDS;
            let left = (x_of(first) - step).max(plot.rect.left);
            let right = x_of(first + BAR_SECONDS - 1).min(plot.rect.right);
            let (down, up) = plot.map((d / count as f64, u / count as f64));
            Column {
                left,
                right,
                down,
                up,
            }
        })
        .collect()
}

unsafe fn fill(dc: HDC, r: RECT, color: u32) {
    let brush = CreateSolidBrush(color);
    FillRect(dc, &r, brush);
    DeleteObject(brush);
}

unsafe fn hline(dc: HDC, left: i32, right: i32, y: i32, color: u32) {
    fill(
        dc,
        RECT {
            left,
            top: y,
            right,
            bottom: y + 1,
        },
        color,
    );
}

unsafe fn bar(dc: HDC, left: i32, right: i32, (base, edge): (i32, i32), color: u32) {
    if base != edge {
        fill(
            dc,
            RECT {
                left,
                top: base.min(edge),
                right,
                bottom: base.max(edge),
            },
            color,
        );
    }
}

/// Fills between each column's base and edge.
unsafe fn area(dc: HDC, cols: &[Column], ys: impl Fn(&Column) -> (i32, i32), color: u32) {
    let mut pts: Vec<POINT> = cols
        .iter()
        .map(|c| POINT {
            x: c.right,
            y: ys(c).1,
        })
        .collect();
    pts.extend(cols.iter().rev().map(|c| POINT {
        x: c.right,
        y: ys(c).0,
    }));
    let brush = CreateSolidBrush(color);
    let old_brush = SelectObject(dc, brush);
    let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
    Polygon(dc, pts.as_ptr(), pts.len() as i32);
    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
    DeleteObject(brush);
}

/// Draws the line along each column's edge.
unsafe fn edge(
    dc: HDC,
    cols: &[Column],
    ys: impl Fn(&Column) -> (i32, i32),
    color: u32,
    width: i32,
) {
    let pts: Vec<POINT> = cols
        .iter()
        .map(|c| POINT {
            x: c.right,
            y: ys(c).1,
        })
        .collect();
    let pen = CreatePen(PS_SOLID, width, color);
    let old = SelectObject(dc, pen);
    Polyline(dc, pts.as_ptr(), pts.len() as i32);
    SelectObject(dc, old);
    DeleteObject(pen);
}

unsafe fn ui_font(dpi: u32, pt: u32, weight: i32) -> HFONT {
    let face = wide("Segoe UI");
    CreateFontW(
        -((pt as i32 * dpi as i32 + 36) / 72),
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        OUT_DEFAULT_PRECIS as u32,
        CLIP_DEFAULT_PRECIS as u32,
        ANTIALIASED_QUALITY as u32,
        (DEFAULT_PITCH | FF_DONTCARE) as u32,
        face.as_ptr(),
    )
}

unsafe fn text(dc: HDC, x: i32, y: i32, s: &[u16], color: u32) {
    SetTextColor(dc, color);
    TextOutW(dc, x, y, s.as_ptr(), s.len() as i32);
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

unsafe fn extent(dc: HDC, text: &[u16]) -> SIZE {
    let mut size: SIZE = zeroed();
    GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32, &mut size);
    size
}

// ---------- tray icon ----------

/// COLORREF (0x00BBGGRR) to an opaque 0xAARRGGBB pixel.
fn pixel(c: u32) -> u32 {
    0xFF00_0000 | (c & 0xFF) << 16 | (c & 0xFF00) | (c >> 16) & 0xFF
}

/// A tiny live graph for the notification area: download bars with upload dots on top.
pub unsafe fn tray_icon(history: &VecDeque<Sample>, down_color: u32, up_color: u32) -> HICON {
    let size = GetSystemMetrics(SM_CXSMICON).max(16);
    let n = size as usize;
    let visible = newest(history, n);
    let max = nice_scale(peak(visible.iter().map(|s| s.0.max(s.1))), false);
    let (down_px, up_px) = (pixel(down_color), pixel(up_color));

    // 0xAARRGGBB, top-down rows.
    let mut px = vec![0xE0_10_14_18u32; n * n];
    for (i, (d, u)) in visible.iter().enumerate() {
        let x = n - 1 - i;
        let hd = ((d / max).min(1.0) * n as f64).round() as usize;
        for y in n - hd..n {
            px[y * n + x] = down_px;
        }
        // Upload too small to rise above the bottom row is left out, so an idle icon stays clean.
        let hu = ((u / max).min(1.0) * (n - 1) as f64).round() as usize;
        if hu > 0 {
            px[(n - 1 - hu) * n + x] = up_px;
        }
    }

    let mut bmi: BITMAPINFO = zeroed();
    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = size;
    bmi.bmiHeader.biHeight = -size;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;

    let mut bits: *mut core::ffi::c_void = null_mut();
    let screen = GetDC(null_mut());
    let color = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    ReleaseDC(null_mut(), screen);
    if color.is_null() || bits.is_null() {
        return null_mut();
    }
    std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());

    // Monochrome rows are WORD-aligned; an all-zero mask lets the alpha channel decide.
    let mask_bits = vec![0u8; n.div_ceil(16) * 2 * n];
    let mask = CreateBitmap(size, size, 1, 1, mask_bits.as_ptr() as *const _);

    let info = ICONINFO {
        fIcon: 1,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: color,
    };
    let icon = CreateIconIndirect(&info);
    DeleteObject(mask);
    DeleteObject(color);
    icon
}
