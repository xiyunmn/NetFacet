//! theme palette with neutral
//! charcoal dark surfaces, fixed desaturated semantic chart colors, unified GPUI Kit component
//! tokens (buttons, switches, inputs, popovers, tooltips, calendars, tables, focus rings), and
//! consistent Windows sans-serif CJK + Latin typography (`Microsoft YaHei UI` + `Segoe UI`).
//!
//! UI accent ONLY affects interactive selection highlights, primary buttons, and active nav
//! indicators; chart semantic colors (download/upload/proxy/ok/error) NEVER change with UI accent.

use gpui_kit::{
    App, FontFallbacks, Hsla, Pixels, Rems, SharedString, Window,
    component::{Size, Theme, ThemeMode as KitThemeMode, set_locale},
    px, rems, rgb,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeMode {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemePreference {
    System,
    Dark,
    Light,
}

impl ThemePreference {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Dark => "深色",
            Self::Light => "浅色",
        }
    }

    pub fn resolve(self, system_mode: ThemeMode) -> ThemeMode {
        match self {
            Self::System => system_mode,
            Self::Dark => ThemeMode::Dark,
            Self::Light => ThemeMode::Light,
        }
    }
}

/// Legacy font scale enum retained for lossless one-time migration of older `prefs.json` files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FontScale {
    Small,
    Standard,
    Large,
}

impl FontScale {
    pub const ALL: [Self; 3] = [Self::Small, Self::Standard, Self::Large];

    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "较小 (92%)",
            Self::Standard => "标准 (100%)",
            Self::Large => "较大 (110%)",
        }
    }

    pub fn rem_px(self) -> f32 {
        match self {
            Self::Small => 14.72,
            Self::Standard => 16.0,
            Self::Large => 17.6,
        }
    }

    /// Proportional scale factor relative to `FontScale::Standard` (`16px` base rem).
    pub fn scale_factor(self) -> f32 {
        self.rem_px() / 16.0
    }
}

/// Unified bounded UI scale (`85%`–`115%`, step `5%`, default `100%`) replacing separate
/// `font_scale` + `density` settings. Scales BOTH typography (`rem_size`) AND real layout metrics
/// (row heights, paddings, gaps, chrome heights, icon sizes, GPUI Kit component size).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UiScale(u8);

impl UiScale {
    pub const MIN_PCT: u8 = 85;
    pub const MAX_PCT: u8 = 115;
    pub const DEFAULT_PCT: u8 = 100;
    pub const STEP_PCT: u8 = 5;
    pub const PRESETS: [Self; 7] = [
        Self(85),
        Self(90),
        Self(95),
        Self(100),
        Self(105),
        Self(110),
        Self(115),
    ];

    pub const fn new(pct: u8) -> Self {
        let clamped = if pct < Self::MIN_PCT {
            Self::MIN_PCT
        } else if pct > Self::MAX_PCT {
            Self::MAX_PCT
        } else {
            pct
        };
        Self(clamped)
    }

    pub const fn default_scale() -> Self {
        Self(Self::DEFAULT_PCT)
    }

    pub const fn pct(self) -> u8 {
        self.0
    }

    pub const fn is_default(self) -> bool {
        self.0 == Self::DEFAULT_PCT
    }

    /// The 100% reference is the 110% layout of version 0.1.3.
    #[inline]
    pub const fn factor(self) -> f32 {
        self.0 as f32 * 11.0 / 1000.0
    }

    /// Root GPUI `rem_size` in logical pixels.
    #[inline]
    pub fn rem_px(self) -> f32 {
        16.0 * self.factor()
    }

    pub fn step_down(self) -> Self {
        let snapped = (self.0 / Self::STEP_PCT) * Self::STEP_PCT;
        let next = if snapped < self.0 {
            snapped
        } else {
            self.0.saturating_sub(Self::STEP_PCT)
        };
        Self::new(next)
    }

    pub fn step_up(self) -> Self {
        let rem = self.0 % Self::STEP_PCT;
        let next = if rem == 0 {
            self.0.saturating_add(Self::STEP_PCT)
        } else {
            self.0.saturating_add(Self::STEP_PCT - rem)
        };
        Self::new(next)
    }

    pub fn short_label(self) -> String {
        format!("{}%", self.0)
    }

    pub fn label(self) -> String {
        if self.is_default() {
            "100%（默认）".to_string()
        } else {
            format!("{}%", self.0)
        }
    }

    /// One-time lossless migration from legacy `(FontScale, density_offset)` where
    /// `density_offset` is `-5` (Compact), `0` (Standard), or `+5` (Relaxed).
    pub const fn from_legacy_font_and_density_offset(font: FontScale, density_offset: i8) -> Self {
        let base: i16 = match font {
            FontScale::Small => 90,
            FontScale::Standard => 100,
            FontScale::Large => 110,
        };
        let combined = base + density_offset as i16;
        let pct = if combined < Self::MIN_PCT as i16 {
            Self::MIN_PCT
        } else if combined > Self::MAX_PCT as i16 {
            Self::MAX_PCT
        } else {
            combined as u8
        };
        Self(pct)
    }

    /// Best-matching legacy `FontScale` projection (for serialization compatibility fields).
    pub const fn to_legacy_font_scale(self) -> FontScale {
        if self.factor() <= 0.92 {
            FontScale::Small
        } else if self.factor() >= 1.08 {
            FontScale::Large
        } else {
            FontScale::Standard
        }
    }
}

impl Default for UiScale {
    fn default() -> Self {
        Self::default_scale()
    }
}

/// Unified typography token hierarchy with descender-safe line heights for Windows
/// `Microsoft YaHei UI` + `Segoe UI` (prevents `g/j/p/q/y` descender clipping).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeToken {
    /// Page heading (`15.5px / lh 21px` at 100%)
    PageTitle,
    /// Section / panel heading (`13.5px / lh 18.5px` at 100%)
    SectionTitle,
    /// Card header title (`12.5px / lh 17px` at 100%)
    CardTitle,
    /// Primary KPI numeric display (`19px / lh 23px` at 100%)
    KpiValue,
    /// Compact summary strip numeric display (`15.5px / lh 20px` at 100%)
    KpiCompact,
    /// Standard body / table cell text (`12.5px / lh 18px` at 100%)
    Body,
    /// Dense table / chip / toolbar text (`12px / lh 17px` at 100%)
    BodyCompact,
    /// Secondary metadata / timestamps / paths (`11px / lh 15.5px` at 100%)
    Meta,
    /// Axis ticks / callout secondary / tiny badges (`10px / lh 14px` at 100%)
    Micro,
}

impl TypeToken {
    #[inline]
    pub const fn base_px(self) -> f32 {
        match self {
            Self::PageTitle => 15.5,
            Self::SectionTitle => 13.5,
            Self::CardTitle => 12.5,
            Self::KpiValue => 19.0,
            Self::KpiCompact => 15.5,
            Self::Body => 12.5,
            Self::BodyCompact => 12.0,
            Self::Meta => 11.0,
            Self::Micro => 10.0,
        }
    }

    #[inline]
    pub const fn base_line_height_px(self) -> f32 {
        match self {
            Self::PageTitle => 21.0,
            Self::SectionTitle => 18.5,
            Self::CardTitle => 17.0,
            Self::KpiValue => 23.0,
            Self::KpiCompact => 20.0,
            Self::Body => 18.0,
            Self::BodyCompact => 17.0,
            Self::Meta => 15.5,
            Self::Micro => 14.0,
        }
    }

    #[inline]
    pub fn rem(self) -> Rems {
        text_rem(self.base_px())
    }

    #[inline]
    pub fn line_height_rem(self) -> Rems {
        text_rem(self.base_line_height_px())
    }

    #[inline]
    pub fn px_at(self, scale: UiScale) -> Pixels {
        px((self.base_px() * scale.factor()).max(9.0))
    }

    #[inline]
    pub fn line_height_px_at(self, scale: UiScale) -> Pixels {
        px((self.base_line_height_px() * scale.factor()).ceil().max(13.0))
    }
}

/// Real layout metrics derived from `UiScale` so scaling adjusts row heights, paddings, gaps,
/// chrome heights, and GPUI Kit component sizing — never just font size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UiMetrics {
    pub scale: UiScale,
    pub factor: f32,
    pub titlebar_h: f32,
    pub page_header_h: f32,
    pub toolbar_h: f32,
    pub control_h: f32,
    pub control_h_sm: f32,
    pub table_row_h: f32,
    pub table_row_dense_h: f32,
    pub nav_item_h: f32,
    pub page_pad_x: f32,
    pub page_pad_y: f32,
    pub card_pad_x: f32,
    pub card_pad_y: f32,
    pub section_gap: f32,
    pub item_gap: f32,
    pub radius: f32,
    pub radius_lg: f32,
    pub icon_sm: f32,
    pub icon_md: f32,
}

impl UiMetrics {
    pub fn from_scale(scale: UiScale) -> Self {
        let f = scale.factor();
        Self {
            scale,
            factor: f,
            titlebar_h: (34.0 * f).round().clamp(30.0, 40.0),
            page_header_h: (30.0 * f).round().clamp(26.0, 36.0),
            toolbar_h: (30.0 * f).round().clamp(26.0, 36.0),
            control_h: (26.0 * f).round().clamp(22.0, 31.0),
            control_h_sm: (22.0 * f).round().clamp(19.0, 26.0),
            table_row_h: (32.0 * f).round().clamp(27.0, 38.0),
            table_row_dense_h: (28.0 * f).round().clamp(24.0, 33.0),
            nav_item_h: (30.0 * f).round().clamp(26.0, 35.0),
            page_pad_x: (12.0 * f).round().clamp(10.0, 15.0),
            page_pad_y: (9.0 * f).round().clamp(7.0, 12.0),
            card_pad_x: (10.0 * f).round().clamp(8.0, 13.0),
            card_pad_y: (8.0 * f).round().clamp(6.0, 11.0),
            section_gap: (8.0 * f).round().clamp(6.0, 11.0),
            item_gap: (6.0 * f).round().clamp(4.0, 8.0),
            radius: (6.0 * f).round().clamp(5.0, 8.0),
            radius_lg: (8.0 * f).round().clamp(7.0, 10.0),
            icon_sm: (13.0 * f).round().clamp(11.0, 16.0),
            icon_md: (16.0 * f).round().clamp(14.0, 19.0),
        }
    }

    /// Maps `UiScale` to the nearest `gpui-kit` component `Size` so `DataTable`, `Input`,
    /// `Button`, and `Switch` physically adjust row/control density alongside our layout metrics.
    pub fn kit_size(self) -> Size {
        if self.factor <= 0.90 {
            Size::XSmall
        } else if self.factor <= 1.05 {
            Size::Small
        } else {
            Size::Medium
        }
    }
}

/// Recommended minimum logical window size `(width_px, height_px)` for the active `UiScale`.
/// Exposed for optional `shell.rs` OS minimum-window synchronization.
pub fn recommended_min_window_size(scale: UiScale) -> (f32, f32) {
    let f = scale.factor();
    ((860.0 * f).round().max(800.0), (580.0 * f).round().max(540.0))
}

/// Converts a standard-scale (`16px` base) typographic size into GPUI `Rems` so all text scales
/// uniformly with `UiScale` (`85%..=115%`) via `window.rem_size()`.
#[inline]
pub fn text_rem(std_px: f32) -> Rems {
    rems(std_px / 16.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccentChoice {
    Blue,
    Neutral,
    Purple,
    Teal,
    Amber,
    Sky,
    Green,
    Lime,
    Orange,
    Coral,
    Rose,
    Orchid,
}

impl AccentChoice {
    pub const ALL: [Self; 12] = [
        Self::Blue,
        Self::Sky,
        Self::Teal,
        Self::Green,
        Self::Lime,
        Self::Amber,
        Self::Orange,
        Self::Coral,
        Self::Rose,
        Self::Orchid,
        Self::Purple,
        Self::Neutral,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Blue => "蓝色",
            Self::Neutral => "中性灰",
            Self::Purple => "紫色",
            Self::Teal => "青色",
            Self::Amber => "琥珀",
            Self::Sky => "天蓝",
            Self::Green => "翠绿",
            Self::Lime => "草绿",
            Self::Orange => "橙色",
            Self::Coral => "珊瑚红",
            Self::Rose => "玫红",
            Self::Orchid => "兰紫",
        }
    }

    pub fn color(self) -> Hsla {
        self.color_for_mode(ThemeMode::Dark)
    }

    pub fn color_for_mode(self, mode: ThemeMode) -> Hsla {
        let (light, dark) = match self {
            Self::Blue => (0x0067c0, 0x3b78e7),
            Self::Sky => (0x007897, 0x219dc8),
            Self::Teal => (0x0f766e, 0x1f9d8e),
            Self::Green => (0x16763b, 0x36a558),
            Self::Lime => (0x587512, 0x90aa35),
            Self::Amber => (0x996600, 0xc28424),
            Self::Orange => (0xc2410c, 0xe07532),
            Self::Coral => (0xc32f3b, 0xe55e61),
            Self::Rose => (0xb52065, 0xdb5796),
            Self::Orchid => (0x9739ac, 0xbc63d1),
            Self::Purple => (0x6d4cc2, 0x8969e7),
            Self::Neutral => (0x4b5565, 0x777f8e),
        };
        rgb(match mode {
            ThemeMode::Light => light,
            ThemeMode::Dark => dark,
        })
        .into()
    }

    pub fn primary_button_colors(self, mode: ThemeMode) -> (Hsla, Hsla, Hsla, Hsla) {
        let [base, hover, active, foreground] = match (self, mode) {
            (Self::Blue, ThemeMode::Dark) => [0x284e8a, 0x315da3, 0x214275, 0xedf3ff],
            (Self::Sky, ThemeMode::Dark) => [0x125b78, 0x176e8f, 0x104b63, 0xe9f9ff],
            (Self::Teal, ThemeMode::Dark) => [0x186159, 0x1f766c, 0x134f48, 0xe6fbf8],
            (Self::Green, ThemeMode::Dark) => [0x205f37, 0x267243, 0x184e2d, 0xeaffef],
            (Self::Lime, ThemeMode::Dark) => [0x4a5e19, 0x596f20, 0x394a13, 0xf5ffdf],
            (Self::Amber, ThemeMode::Dark) => [0x785219, 0x8e621f, 0x634314, 0xfff4db],
            (Self::Orange, ThemeMode::Dark) => [0x883f17, 0xa04d1e, 0x723413, 0xfff2e8],
            (Self::Coral, ThemeMode::Dark) => [0x88343f, 0xa43e49, 0x732934, 0xffeff0],
            (Self::Rose, ThemeMode::Dark) => [0x7d3058, 0x973b69, 0x682649, 0xffedf7],
            (Self::Orchid, ThemeMode::Dark) => [0x693479, 0x804091, 0x562b63, 0xfbeeff],
            (Self::Purple, ThemeMode::Dark) => [0x4d3a8a, 0x5b45a3, 0x413075, 0xf2edff],
            (Self::Neutral, ThemeMode::Dark) => [0x3a3f4a, 0x464c59, 0x30353f, 0xf0f2f6],
            (Self::Blue, ThemeMode::Light) => [0x0067c0, 0x0058a6, 0x004a8c, 0xffffff],
            (Self::Sky, ThemeMode::Light) => [0x007897, 0x00627e, 0x00516a, 0xffffff],
            (Self::Teal, ThemeMode::Light) => [0x0f766e, 0x0d655e, 0x0b544e, 0xffffff],
            (Self::Green, ThemeMode::Light) => [0x16763b, 0x10642f, 0x0b5226, 0xffffff],
            (Self::Lime, ThemeMode::Light) => [0x587512, 0x475f0d, 0x384e09, 0xffffff],
            (Self::Amber, ThemeMode::Light) => [0x996600, 0x815400, 0x6a4500, 0xffffff],
            (Self::Orange, ThemeMode::Light) => [0xc2410c, 0x9a3412, 0x7c2d12, 0xffffff],
            (Self::Coral, ThemeMode::Light) => [0xc32f3b, 0xa02430, 0x851e29, 0xffffff],
            (Self::Rose, ThemeMode::Light) => [0xb52065, 0x991653, 0x801143, 0xffffff],
            (Self::Orchid, ThemeMode::Light) => [0x9739ac, 0x802d94, 0x692479, 0xffffff],
            (Self::Purple, ThemeMode::Light) => [0x6d4cc2, 0x5b3ab0, 0x4d2f99, 0xffffff],
            (Self::Neutral, ThemeMode::Light) => [0x374151, 0x27303d, 0x1f2733, 0xffffff],
        }
        .map(|color| Hsla::from(rgb(color)));
        (base, hover, active, foreground)
    }

    pub fn text_color_for_mode(self, mode: ThemeMode) -> Hsla {
        match (self, mode) {
            (Self::Blue, ThemeMode::Light) => rgb(0x0058a6).into(),
            (Self::Blue, ThemeMode::Dark) => rgb(0x8cb8ff).into(),
            (Self::Neutral, ThemeMode::Light) => rgb(0x374151).into(),
            (Self::Neutral, ThemeMode::Dark) => rgb(0xd4d8e1).into(),
            (Self::Purple, ThemeMode::Light) => rgb(0x5b3ab0).into(),
            (Self::Purple, ThemeMode::Dark) => rgb(0xc4b5fd).into(),
            (Self::Teal, ThemeMode::Light) => rgb(0x0d655e).into(),
            (Self::Teal, ThemeMode::Dark) => rgb(0x5eead4).into(),
            (Self::Amber, ThemeMode::Light) => rgb(0x815400).into(),
            (Self::Amber, ThemeMode::Dark) => rgb(0xfcd34d).into(),
            (Self::Sky, ThemeMode::Light) => rgb(0x00627e).into(),
            (Self::Sky, ThemeMode::Dark) => rgb(0x82daf8).into(),
            (Self::Green, ThemeMode::Light) => rgb(0x10642f).into(),
            (Self::Green, ThemeMode::Dark) => rgb(0x87e7a5).into(),
            (Self::Lime, ThemeMode::Light) => rgb(0x475f0d).into(),
            (Self::Lime, ThemeMode::Dark) => rgb(0xc7e782).into(),
            (Self::Orange, ThemeMode::Light) => rgb(0x9a3412).into(),
            (Self::Orange, ThemeMode::Dark) => rgb(0xffb783).into(),
            (Self::Coral, ThemeMode::Light) => rgb(0xa02430).into(),
            (Self::Coral, ThemeMode::Dark) => rgb(0xffa6aa).into(),
            (Self::Rose, ThemeMode::Light) => rgb(0x991653).into(),
            (Self::Rose, ThemeMode::Dark) => rgb(0xffabd3).into(),
            (Self::Orchid, ThemeMode::Light) => rgb(0x802d94).into(),
            (Self::Orchid, ThemeMode::Dark) => rgb(0xe6acf7).into(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub is_dark: bool,
    pub bg_chrome: Hsla,
    pub bg_sidebar: Hsla,
    pub bg_canvas: Hsla,
    pub bg_card: Hsla,
    pub bg_subtle: Hsla,
    pub bg_hover: Hsla,
    pub bg_selected: Hsla,
    pub bg_popover: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub text_1: Hsla,
    pub text_2: Hsla,
    pub text_3: Hsla,
    pub grid_line: Hsla,
    pub bar_track: Hsla,
    // Fixed semantic chart & status colors
    pub down: Hsla,
    pub down_fill: Hsla,
    pub up: Hsla,
    pub up_fill: Hsla,
    pub proxy: Hsla,
    pub proxy_soft: Hsla,
    pub ok: Hsla,
    pub ok_soft: Hsla,
    pub err: Hsla,
    pub err_soft: Hsla,
    // UI interactive accent
    pub accent: Hsla,
    pub accent_soft: Hsla,
    pub accent_text: Hsla,
}

impl Palette {
    pub fn accent_foreground(&self) -> Hsla {
        rgb(if self.is_dark { 0x0d0e10 } else { 0xffffff }).into()
    }

    pub fn resolve(mode: ThemeMode, accent: AccentChoice) -> Self {
        let acc = accent.color_for_mode(mode);
        let acc_text = accent.text_color_for_mode(mode);
        match mode {
            ThemeMode::Dark => {
                // Neutral charcoal hierarchy:
                // subtle lightness steps, crisp 1px neutral hairlines, soft off-white text,
                // zero blue cast on surfaces.
                let down: Hsla = rgb(0x5b9cf6).into();
                let up: Hsla = rgb(0xdfa249).into();
                let proxy: Hsla = rgb(0xa485f6).into();
                let ok: Hsla = rgb(0x47c979).into();
                let err: Hsla = rgb(0xf06c6c).into();
                Self {
                    is_dark: true,
                    bg_chrome: rgb(0x141517).into(),
                    bg_sidebar: rgb(0x141517).into(),
                    bg_canvas: rgb(0x18191c).into(),
                    bg_card: rgb(0x1f2125).into(),
                    bg_subtle: rgb(0x1a1c20).into(),
                    bg_hover: rgb(0x282b31).into(),
                    bg_selected: Hsla { a: 0.22, ..acc },
                    bg_popover: rgb(0x24262b).into(),
                    border: rgb(0x2e3138).into(),
                    border_strong: rgb(0x414650).into(),
                    text_1: rgb(0xeceef2).into(),
                    text_2: rgb(0xa3a9b5).into(),
                    text_3: rgb(0x7c828f).into(),
                    grid_line: Hsla {
                        a: 0.08,
                        ..Hsla::from(rgb(0xffffff))
                    },
                    bar_track: Hsla {
                        a: 0.085,
                        ..Hsla::from(rgb(0xffffff))
                    },
                    down,
                    down_fill: Hsla { a: 0.16, ..down },
                    up,
                    up_fill: Hsla { a: 0.14, ..up },
                    proxy,
                    proxy_soft: Hsla { a: 0.16, ..proxy },
                    ok,
                    ok_soft: Hsla { a: 0.14, ..ok },
                    err,
                    err_soft: Hsla { a: 0.15, ..err },
                    accent: acc,
                    accent_soft: Hsla { a: 0.18, ..acc },
                    accent_text: acc_text,
                }
            }
            ThemeMode::Light => {
                let down: Hsla = rgb(0x1d6fd6).into();
                let up: Hsla = rgb(0xc27816).into();
                let proxy: Hsla = rgb(0x7c3aed).into();
                let ok: Hsla = rgb(0x15803d).into();
                let err: Hsla = rgb(0xdc2626).into();
                Self {
                    is_dark: false,
                    bg_chrome: rgb(0xeff3f8).into(),
                    bg_sidebar: rgb(0xeff3f8).into(),
                    bg_canvas: rgb(0xf5f7fb).into(),
                    bg_card: rgb(0xffffff).into(),
                    bg_subtle: rgb(0xf1f4f9).into(),
                    bg_hover: rgb(0xe7ecf4).into(),
                    bg_selected: Hsla { a: 0.12, ..acc },
                    bg_popover: rgb(0xffffff).into(),
                    border: rgb(0xe1e6ef).into(),
                    border_strong: rgb(0xc5cfde).into(),
                    text_1: rgb(0x161a22).into(),
                    text_2: rgb(0x4b5566).into(),
                    text_3: rgb(0x647085).into(),
                    grid_line: Hsla {
                        a: 0.075,
                        ..Hsla::from(rgb(0x0f172a))
                    },
                    bar_track: Hsla {
                        a: 0.08,
                        ..Hsla::from(rgb(0x0f172a))
                    },
                    down,
                    down_fill: Hsla { a: 0.13, ..down },
                    up,
                    up_fill: Hsla { a: 0.13, ..up },
                    proxy,
                    proxy_soft: Hsla { a: 0.10, ..proxy },
                    ok,
                    ok_soft: Hsla { a: 0.11, ..ok },
                    err,
                    err_soft: Hsla { a: 0.10, ..err },
                    accent: acc,
                    accent_soft: Hsla { a: 0.11, ..acc },
                    accent_text: acc_text,
                }
            }
        }
    }

    /// Categorical palette shared identically between Overview App Ranking dots and Pie Chart slices.
    /// `is_other` maps to a calm neutral slate; `is_unknown` maps to a distinct muted stone-gray.
    pub fn pie_series_color(&self, color_index: usize, is_other: bool) -> Hsla {
        self.pie_slice_color(color_index, is_other, false)
    }

    pub fn pie_slice_color(&self, color_index: usize, is_other: bool, is_unknown: bool) -> Hsla {
        if is_unknown {
            return if self.is_dark {
                rgb(0x4d5360).into()
            } else {
                rgb(0xcbd5e1).into()
            };
        }
        if is_other {
            return if self.is_dark {
                rgb(0x6b7280).into()
            } else {
                rgb(0x94a3b8).into()
            };
        }
        const DARK_SERIES: [u32; 12] = [
            0x5b9cf6, // Cobalt Blue
            0x2dc7b5, // Teal
            0xdfa249, // Amber
            0xa485f6, // Violet
            0xe8739e, // Rose
            0x45b6e8, // Sky
            0x55c47f, // Emerald
            0xe88a55, // Coral
            0x819cf0, // Periwinkle
            0xa3c258, // Olive
            0xc77de2, // Orchid
            0x57b8a8, // Seafoam
        ];
        const LIGHT_SERIES: [u32; 12] = [
            0x1d6fd6, // Cobalt Blue
            0x0d9488, // Teal
            0xd97706, // Amber
            0x7c3aed, // Violet
            0xdb2777, // Rose
            0x0284c7, // Sky
            0x16a34a, // Emerald
            0xea580c, // Orange
            0x4f46e5, // Indigo
            0x65a30d, // Lime
            0x9333ea, // Purple
            0x0891b2, // Cyan
        ];
        let table = if self.is_dark {
            &DARK_SERIES
        } else {
            &LIGHT_SERIES
        };
        rgb(table[color_index % table.len()]).into()
    }
}

/// Resolves the best installed Windows sans-serif font family that natively carries BOTH crisp
/// CJK and Latin glyphs (`Microsoft YaHei UI` -> `Microsoft YaHei` -> `Segoe UI Variable Text` ->
/// `Segoe UI`).
///
/// GPUI Kit's standalone overlay layers (`Root`, `Tooltip`, `Popover`, `Dialog`, `PopupMenu`,
/// `Calendar`) apply `cx.theme().font_family` without custom fallback lists. Using a CJK-capable
/// Windows sans-serif primary family guarantees Tooltip/Popover Chinese text never falls back to
/// SimSun (宋体).
pub fn resolve_ui_font_family(cx: &App) -> SharedString {
    const PREFERRED: [&str; 5] = [
        "Microsoft YaHei UI",
        "Microsoft YaHei",
        "微软雅黑",
        "Segoe UI Variable Text",
        "Segoe UI",
    ];
    let installed = cx.text_system().all_font_names();
    for candidate in PREFERRED {
        if installed.iter().any(|f| f.eq_ignore_ascii_case(candidate)) {
            return candidate.into();
        }
    }
    "Microsoft YaHei UI".into()
}

/// Ordered CJK + Latin sans-serif fallback stack attached to the root element and custom popovers.
pub fn ui_font_fallbacks() -> FontFallbacks {
    FontFallbacks::from_fonts(vec![
        "Microsoft YaHei UI".to_string(),
        "微软雅黑".to_string(),
        "Segoe UI Variable Text".to_string(),
        "Segoe UI".to_string(),
    ])
}

/// Complete UI `Font` combining resolved Windows sans-serif primary family with explicit
/// `Microsoft YaHei UI` + `Segoe UI` fallbacks.
pub fn ui_font(cx: &App) -> gpui_kit::Font {
    // Font discovery belongs to theme initialization, never the render loop.
    let mut f = gpui_kit::font(cx.global::<Theme>().font_family.clone());
    f.fallbacks = Some(ui_font_fallbacks());
    f
}

/// Monospace tabular `Font` for numeric readouts, timestamps, PIDs, IP:port endpoints, and paths,
/// paired with the standard CJK sans-serif fallback stack so Chinese labels never fall back to SimSun.
pub fn mono_font(cx: &App) -> gpui_kit::Font {
    let mut f = gpui_kit::font(cx.global::<Theme>().mono_font_family.clone());
    f.fallbacks = Some(FontFallbacks::from_fonts(vec![
        "Cascadia Mono".to_string(),
        "Consolas".to_string(),
        "Microsoft YaHei UI".to_string(),
        "Segoe UI".to_string(),
    ]));
    f
}

pub fn resolve_mono_font_family(cx: &App) -> SharedString {
    const PREFERRED: [&str; 3] = ["Cascadia Mono", "Consolas", "Courier New"];
    let installed = cx.text_system().all_font_names();
    for candidate in PREFERRED {
        if installed.iter().any(|f| f.eq_ignore_ascii_case(candidate)) {
            return candidate.into();
        }
    }
    "Consolas".into()
}

/// Synchronizes GPUI Kit's global `Theme` (and reconciled `tokens` + `gpui_base::Theme`) with our
/// palette, chosen accent, Windows sans-serif font family, Chinese component locale,
/// and bounded `UiScale` (`85%`–`115%`).
pub fn sync_kit_theme(
    mode: ThemeMode,
    accent: AccentChoice,
    ui_scale: UiScale,
    window: &mut Window,
    cx: &mut App,
) {
    set_locale("zh-CN");
    let kit_mode = match mode {
        ThemeMode::Dark => KitThemeMode::Dark,
        ThemeMode::Light => KitThemeMode::Light,
    };
    Theme::change(kit_mode, Some(window), cx);
    let pal = Palette::resolve(mode, accent);
    let metrics = UiMetrics::from_scale(ui_scale);
    let (btn_pri, btn_pri_hover, btn_pri_active, btn_pri_fg) =
        accent.primary_button_colors(mode);
    let ui_font = resolve_ui_font_family(cx);
    let mono_family = resolve_mono_font_family(cx);
    let rem_px = px(ui_scale.rem_px());

    let (switch_track, switch_thumb, scroll_thumb, scroll_thumb_hover, overlay_bg) = if pal.is_dark
    {
        (
            Hsla::from(rgb(0x363a44)),
            Hsla::from(rgb(0xeceef2)),
            Hsla {
                a: 0.24,
                ..Hsla::from(rgb(0x9aa1b0))
            },
            Hsla {
                a: 0.42,
                ..Hsla::from(rgb(0xb8bfcc))
            },
            Hsla {
                a: 0.56,
                ..Hsla::from(rgb(0x000000))
            },
        )
    } else {
        (
            Hsla::from(rgb(0xcbd3df)),
            Hsla::from(rgb(0xffffff)),
            Hsla {
                a: 0.25,
                ..Hsla::from(rgb(0x647085))
            },
            Hsla {
                a: 0.45,
                ..Hsla::from(rgb(0x4b5566))
            },
            Hsla {
                a: 0.32,
                ..Hsla::from(rgb(0x0f172a))
            },
        )
    };

    let (btn_surface, btn_hover, btn_active) = if pal.is_dark {
        (
            Hsla::from(rgb(0x25282e)),
            Hsla::from(rgb(0x2f333b)),
            Hsla::from(rgb(0x212329)),
        )
    } else {
        (pal.bg_card, pal.bg_hover, pal.bg_selected)
    };

    Theme::update(cx, |theme| {
        theme.font_family = ui_font;
        theme.mono_font_family = mono_family;
        theme.font_size = rem_px;
        theme.radius = px(metrics.radius);
        theme.radius_lg = px(metrics.radius_lg);

        theme.colors.background = pal.bg_canvas;
        theme.colors.foreground = pal.text_1;
        theme.colors.border = pal.border;
        theme.colors.input = pal.border_strong;
        theme.colors.ring = pal.accent;
        theme.colors.caret = pal.accent_text;
        theme.colors.selection = pal.bg_selected;
        theme.colors.drag_border = pal.accent;
        theme.colors.drop_target = pal.accent_soft;
        theme.colors.overlay = overlay_bg;

        theme.colors.muted = pal.bg_subtle;
        theme.colors.muted_foreground = pal.text_2;
        theme.colors.popover = pal.bg_popover;
        theme.colors.popover_foreground = pal.text_1;

        // Primary semantic surface (Switch checked track, Calendar endpoints, focus cues)
        theme.colors.primary = pal.accent;
        theme.colors.primary_hover = btn_pri_hover;
        theme.colors.primary_active = btn_pri_active;
        theme.colors.primary_foreground = pal.accent_foreground();

        // Explicit button tokens so dark-mode active pills and primary buttons stay low-glare
        // instead of falling back to GPUI Kit's default bright white dark-theme primary button.
        theme.colors.button_primary = btn_pri;
        theme.colors.button_primary_hover = btn_pri_hover;
        theme.colors.button_primary_active = btn_pri_active;
        theme.colors.button_primary_foreground = btn_pri_fg;

        theme.colors.button = btn_surface;
        theme.colors.button_hover = btn_hover;
        theme.colors.button_active = btn_active;
        theme.colors.button_foreground = pal.text_1;

        theme.colors.secondary = btn_surface;
        theme.colors.secondary_hover = btn_hover;
        theme.colors.secondary_active = btn_active;
        theme.colors.secondary_foreground = pal.text_1;
        theme.colors.button_secondary = btn_surface;
        theme.colors.button_secondary_hover = btn_hover;
        theme.colors.button_secondary_active = btn_active;
        theme.colors.button_secondary_foreground = pal.text_1;

        theme.colors.accent = pal.bg_hover;
        theme.colors.accent_foreground = pal.text_1;

        // Semantic status tokens (Switch, Danger, Warning, Success, Info)
        theme.colors.switch = switch_track;
        theme.colors.switch_thumb = switch_thumb;

        theme.colors.danger = pal.err;
        theme.colors.danger_hover = pal.err;
        theme.colors.danger_active = pal.err;
        theme.colors.danger_foreground = rgb(0xffffff).into();
        theme.colors.button_danger = if pal.is_dark {
            rgb(0x8c2d32).into()
        } else {
            pal.err
        };
        theme.colors.button_danger_hover = if pal.is_dark {
            rgb(0xa3363b).into()
        } else {
            rgb(0xb91c1c).into()
        };
        theme.colors.button_danger_active = if pal.is_dark {
            rgb(0x752529).into()
        } else {
            rgb(0x991b1b).into()
        };
        theme.colors.button_danger_foreground = rgb(0xffffff).into();

        theme.colors.warning = pal.up;
        theme.colors.warning_hover = pal.up;
        theme.colors.warning_active = pal.up;
        theme.colors.warning_foreground = pal.text_1;

        theme.colors.success = pal.ok;
        theme.colors.success_hover = pal.ok;
        theme.colors.success_active = pal.ok;
        theme.colors.success_foreground = rgb(0xffffff).into();

        theme.colors.info = pal.down;
        theme.colors.info_hover = pal.down;
        theme.colors.info_active = pal.down;
        theme.colors.info_foreground = rgb(0xffffff).into();

        // Chrome, sidebar, status bar
        theme.colors.title_bar = pal.bg_chrome;
        theme.colors.title_bar_border = pal.border;
        theme.colors.sidebar = pal.bg_sidebar;
        theme.colors.sidebar_border = pal.border;
        theme.colors.sidebar_foreground = pal.text_1;
        theme.colors.sidebar_accent = pal.bg_hover;
        theme.colors.sidebar_accent_foreground = pal.text_1;
        theme.colors.sidebar_primary = pal.accent;
        theme.colors.sidebar_primary_foreground = pal.accent_foreground();
        theme.colors.status_bar = pal.bg_chrome;
        theme.colors.status_bar_border = pal.border;

        // Scrollbar
        theme.colors.scrollbar = gpui_kit::Hsla::transparent_black();
        theme.colors.scrollbar_thumb = scroll_thumb;
        theme.colors.scrollbar_thumb_hover = scroll_thumb_hover;

        // Lists, menus, tables
        theme.colors.list = pal.bg_card;
        theme.colors.list_even = pal.bg_card;
        theme.colors.list_head = pal.bg_subtle;
        theme.colors.list_hover = pal.bg_hover;
        theme.colors.list_active = pal.bg_selected;
        theme.colors.list_active_border = pal.accent;
        theme.colors.list_highlight_foreground = pal.accent_text;

        theme.colors.table = pal.bg_card;
        theme.colors.table_even = pal.bg_card;
        theme.colors.table_head = pal.bg_subtle;
        theme.colors.table_head_foreground = pal.text_2;
        theme.colors.table_foot = pal.bg_subtle;
        theme.colors.table_foot_foreground = pal.text_2;
        theme.colors.table_hover = pal.bg_hover;
        theme.colors.table_active = pal.bg_selected;
        theme.colors.table_active_border = pal.accent;
        theme.colors.table_row_border = pal.border;
    });
    window.set_rem_size(rem_px);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_scale_is_strictly_bounded_and_migrates_legacy_font_and_density() {
        assert_eq!(UiScale::new(10).pct(), UiScale::MIN_PCT);
        assert_eq!(UiScale::new(250).pct(), UiScale::MAX_PCT);
        assert_eq!(UiScale::default().pct(), 100);
        assert!(UiScale::default().is_default());

        // Monotonic legacy migration from (FontScale, Density offset)
        assert_eq!(
            UiScale::from_legacy_font_and_density_offset(FontScale::Small, -5).pct(),
            85
        );
        assert_eq!(
            UiScale::from_legacy_font_and_density_offset(FontScale::Standard, -5).pct(),
            95
        );
        assert_eq!(
            UiScale::from_legacy_font_and_density_offset(FontScale::Standard, 0).pct(),
            100
        );
        assert_eq!(
            UiScale::from_legacy_font_and_density_offset(FontScale::Large, 0).pct(),
            110
        );
        assert_eq!(
            UiScale::from_legacy_font_and_density_offset(FontScale::Large, 5).pct(),
            115
        );

        // Layout metrics genuinely scale row heights, paddings, and chrome heights (not just fonts)
        let m85 = UiMetrics::from_scale(UiScale::new(85));
        let m100 = UiMetrics::from_scale(UiScale::new(100));
        let m115 = UiMetrics::from_scale(UiScale::new(115));
        assert!(m85.table_row_h < m100.table_row_h && m100.table_row_h < m115.table_row_h);
        assert!(m85.control_h < m100.control_h && m100.control_h < m115.control_h);
        assert!(m85.card_pad_x < m100.card_pad_x && m100.card_pad_x < m115.card_pad_x);
        assert!(m85.titlebar_h < m100.titlebar_h && m100.titlebar_h < m115.titlebar_h);
    }
}
