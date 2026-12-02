//! User-adjustable display options, persisted in HKCU\Software\Kaista.

use crate::graph::rgb;
use crate::settings;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// Download and upload drawn over each other in one graph.
    Overlap,
    /// Upload at the bottom, download on top of it; the height is the total.
    Stacked,
    /// Download grows up from a middle line, upload grows down.
    Split,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Area,
    Line,
    /// Solid blocks, each averaging `BAR_SECONDS` of traffic.
    Bars,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    Auto,
    Dark,
    Light,
}

pub const LAYOUTS: [(Layout, &str); 3] = [
    (Layout::Overlap, "Download and upload in one graph"),
    (Layout::Stacked, "Stacked (total height = down + up)"),
    (Layout::Split, "Two graphs (download up, upload down)"),
];
pub const STYLES: [(Style, &str); 3] = [
    (Style::Area, "Filled curves"),
    (Style::Line, "Lines"),
    (Style::Bars, "Bars (10 s each)"),
];
pub const THEMES: [(Theme, &str); 3] = [
    (Theme::Auto, "Follow Windows"),
    (Theme::Dark, "Dark"),
    (Theme::Light, "Light"),
];
/// Fixed graph scales, as a connection speed in Mbit/s.
pub const SCALES_MBPS: [u32; 9] = [1, 5, 10, 25, 50, 100, 250, 500, 1000];
pub const GRID_SECS: [(u32, &str); 4] = [
    (0, "None"),
    (10, "Every 10 s"),
    (30, "Every 30 s"),
    (60, "Every minute"),
];
pub const TEXT_SIZES: [(u32, &str); 3] = [(8, "Small"), (9, "Medium"), (11, "Large")];
pub const BAR_SECONDS: i64 = 10;
pub const MAX_TRANSPARENCY: u32 = 80;

// Same convention as DU Meter: red download, green upload.
pub const DEFAULT_DOWN_COLOR: u32 = rgb(239, 83, 80);
pub const DEFAULT_UP_COLOR: u32 = rgb(76, 175, 80);

#[derive(Clone, Copy)]
pub struct Options {
    pub layout: Layout,
    pub style: Style,
    /// 0 = automatic.
    pub scale_mbps: u32,
    /// In the two-graph layout, give upload its own automatic scale.
    pub separate_up_scale: bool,
    /// Vertical grid line spacing in seconds; 0 = none.
    pub grid_secs: u32,
    pub scale_label: bool,
    pub down_color: u32,
    pub up_color: u32,
    /// Percent, 0 (solid) to MAX_TRANSPARENCY.
    pub transparency: u32,
    pub on_top: bool,
    pub click_through: bool,
    pub theme: Theme,
    pub text_pt: u32,
    pub bits: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            layout: Layout::Overlap,
            style: Style::Area,
            scale_mbps: 0,
            separate_up_scale: false,
            grid_secs: 0,
            scale_label: true,
            down_color: DEFAULT_DOWN_COLOR,
            up_color: DEFAULT_UP_COLOR,
            transparency: 10,
            on_top: true,
            click_through: false,
            theme: Theme::Auto,
            text_pt: 9,
            bits: false,
        }
    }
}

fn pick<T: Copy>(list: &[(T, &str)], index: Option<u32>, default: T) -> T {
    index
        .and_then(|i| list.get(i as usize))
        .map(|(v, _)| *v)
        .unwrap_or(default)
}

fn index_of<T: PartialEq>(list: &[(T, &str)], value: T) -> u32 {
    list.iter().position(|(v, _)| *v == value).unwrap_or(0) as u32
}

impl Options {
    pub fn load() -> Self {
        let d = Options::default();
        let get = settings::get_u32;
        let flag = |name: &str, default: bool| get(name).map(|v| v != 0).unwrap_or(default);
        Options {
            layout: pick(&LAYOUTS, get("Layout"), d.layout),
            style: pick(&STYLES, get("Style"), d.style),
            scale_mbps: get("ScaleMbps")
                .filter(|v| *v == 0 || SCALES_MBPS.contains(v))
                .unwrap_or(d.scale_mbps),
            separate_up_scale: flag("SeparateUpScale", d.separate_up_scale),
            grid_secs: get("GridSecs")
                .filter(|v| GRID_SECS.iter().any(|(s, _)| s == v))
                .unwrap_or(d.grid_secs),
            scale_label: flag("ScaleLabel", d.scale_label),
            down_color: get("DownColor")
                .map(|c| c & 0xFF_FF_FF)
                .unwrap_or(d.down_color),
            up_color: get("UpColor").map(|c| c & 0xFF_FF_FF).unwrap_or(d.up_color),
            transparency: get("Transparency")
                .map(|t| t.min(MAX_TRANSPARENCY))
                .unwrap_or(d.transparency),
            on_top: flag("OnTop", d.on_top),
            click_through: flag("ClickThrough", d.click_through),
            theme: pick(&THEMES, get("Theme"), d.theme),
            text_pt: get("TextPt")
                .filter(|v| TEXT_SIZES.iter().any(|(p, _)| p == v))
                .unwrap_or(d.text_pt),
            bits: flag("Bits", d.bits),
        }
    }

    pub fn save(&self) {
        let set = settings::set_u32;
        set("Layout", index_of(&LAYOUTS, self.layout));
        set("Style", index_of(&STYLES, self.style));
        set("ScaleMbps", self.scale_mbps);
        set("SeparateUpScale", self.separate_up_scale as u32);
        set("GridSecs", self.grid_secs);
        set("ScaleLabel", self.scale_label as u32);
        set("DownColor", self.down_color);
        set("UpColor", self.up_color);
        set("Transparency", self.transparency);
        set("OnTop", self.on_top as u32);
        set("ClickThrough", self.click_through as u32);
        set("Theme", index_of(&THEMES, self.theme));
        set("TextPt", self.text_pt);
        set("Bits", self.bits as u32);
    }

    pub fn alpha(&self) -> u8 {
        (255 * (100 - self.transparency.min(MAX_TRANSPARENCY)) / 100) as u8
    }

    /// Click-through only makes sense for a see-through window that stays on top;
    /// otherwise the window would be both unclickable and hard to see.
    pub fn click_through_allowed(&self) -> bool {
        self.on_top && self.transparency > 0
    }

    pub fn click_through_active(&self) -> bool {
        self.click_through && self.click_through_allowed()
    }

    pub fn light(&self) -> bool {
        match self.theme {
            Theme::Light => true,
            Theme::Dark => false,
            Theme::Auto => settings::windows_uses_light_theme(),
        }
    }
}
