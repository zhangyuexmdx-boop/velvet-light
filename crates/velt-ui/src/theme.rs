//! Amethyst-mist light theme tokens and accent palettes for Velt UI.

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccentColor {
    Mono = 0,
    Cobalt = 1,
    Emerald = 2,
    Orange = 3,
    Multi = 4,
    Violet = 5,
    Custom = 6,
    Amethyst = 7,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
    Npu,
    History,
}

impl AccentColor {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Cobalt,
            2 => Self::Emerald,
            3 => Self::Orange,
            4 => Self::Multi,
            5 => Self::Violet,
            6 => Self::Custom,
            7 => Self::Amethyst,
            _ => Self::Mono,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Mono => "纯黑白",
            Self::Cobalt => "电光蓝",
            Self::Emerald => "翡翠绿",
            Self::Orange => "博朗朱橙",
            Self::Multi => "多色",
            Self::Violet => "极光紫",
            Self::Custom => "自定义",
            Self::Amethyst => "晶雾紫",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub accent_color: AccentColor,
    pub custom_accent_hex: Option<u32>,
    pub surface: D2D1_COLOR_F,
    pub sidebar: D2D1_COLOR_F,
    pub panel: D2D1_COLOR_F,
    pub subtle: D2D1_COLOR_F,
    pub track: D2D1_COLOR_F,
    pub hover: D2D1_COLOR_F,
    pub selected: D2D1_COLOR_F,
    pub nav_active: D2D1_COLOR_F,
    pub border: D2D1_COLOR_F,
    pub border_strong: D2D1_COLOR_F,
    pub text_1: D2D1_COLOR_F,
    pub text_2: D2D1_COLOR_F,
    pub text_3: D2D1_COLOR_F,
    pub ink: D2D1_COLOR_F,
    pub ink_inv: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    /// A visible outline/text token even when the user's swatch matches the panel.
    pub focus: D2D1_COLOR_F,
    pub high_contrast: bool,
    pub accent_inv: D2D1_COLOR_F,
    pub accent_soft: D2D1_COLOR_F,
    /// Pale amethyst-mist gradient endpoints for small accent surfaces.
    pub accent_fill_a: D2D1_COLOR_F,
    pub accent_fill_b: D2D1_COLOR_F,
    /// Ink for text drawn on `accent_fill` gradients.
    pub accent_ink: D2D1_COLOR_F,
    /// Readable accent ink for labels/icons on neutral surfaces.
    pub accent_deep: D2D1_COLOR_F,
    /// Soft wash used behind the active sidebar item.
    pub nav_wash_a: D2D1_COLOR_F,
    pub nav_wash_b: D2D1_COLOR_F,
    pub accent_glow: D2D1_COLOR_F,
    /// Ambient vertical washes for the canvas and sidebar.
    pub bg_top: D2D1_COLOR_F,
    pub bg_bottom: D2D1_COLOR_F,
    pub sidebar_top: D2D1_COLOR_F,
    pub sidebar_bottom: D2D1_COLOR_F,
    pub success: D2D1_COLOR_F,
    pub amber: D2D1_COLOR_F,
    pub danger: D2D1_COLOR_F,
}

const fn rgb(hex: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a: 1.0,
    }
}

const fn rgba(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a,
    }
}

const fn accent_palette(accent: AccentColor) -> (D2D1_COLOR_F, D2D1_COLOR_F, D2D1_COLOR_F) {
    match accent {
        AccentColor::Mono => (rgb(0x18181b), rgb(0xffffff), rgba(0x18181b, 0.08)),
        AccentColor::Cobalt => (rgb(0x2563eb), rgb(0xffffff), rgba(0x2563eb, 0.12)),
        AccentColor::Emerald => (rgb(0x059669), rgb(0xffffff), rgba(0x059669, 0.12)),
        AccentColor::Orange => (rgb(0xea580c), rgb(0xffffff), rgba(0xea580c, 0.12)),
        AccentColor::Multi => (rgb(0x3a6898), rgb(0xffffff), rgba(0x3a6898, 0.10)),
        AccentColor::Violet => (rgb(0x7c3aed), rgb(0xffffff), rgba(0x7c3aed, 0.12)),
        AccentColor::Custom => (rgb(0x2563eb), rgb(0xffffff), rgba(0x2563eb, 0.12)),
        AccentColor::Amethyst => (rgb(0x6a52a0), rgb(0xffffff), rgba(0x8b6fd0, 0.15)),
    }
}

fn luminance(color: D2D1_COLOR_F) -> f32 {
    let channel = |s: f32| {
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
}

fn contrast(a: D2D1_COLOR_F, b: D2D1_COLOR_F) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn foreground(bg: D2D1_COLOR_F) -> D2D1_COLOR_F {
    if luminance(bg) > 0.179_129 {
        rgb(0)
    } else {
        rgb(0xffffff)
    }
}

#[derive(Clone, Copy)]
struct SystemColors {
    background: D2D1_COLOR_F,
    text: D2D1_COLOR_F,
    disabled: D2D1_COLOR_F,
    highlight: D2D1_COLOR_F,
    highlight_text: D2D1_COLOR_F,
}

#[cfg(windows)]
fn system_colors() -> Option<SystemColors> {
    use windows::Win32::{
        Graphics::Gdi::{
            COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT,
            GetSysColor,
        },
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW},
        },
    };
    let mut state = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: read-only SPI query, state lives for the call; the scheme pointer is not retained.
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            state.cbSize,
            Some((&raw mut state).cast()),
            Default::default(),
        )
        .ok()?;
    }
    if state.dwFlags.0 & HCF_HIGHCONTRASTON.0 == 0 {
        return None;
    }
    let color = |index| {
        // SAFETY: these are system-defined COLOR_* indices. COLORREF stores BGR.
        let bgr = unsafe { GetSysColor(index) };
        rgb(bgr.swap_bytes() >> 8)
    };
    Some(SystemColors {
        background: color(COLOR_WINDOW),
        text: color(COLOR_WINDOWTEXT),
        disabled: color(COLOR_GRAYTEXT),
        highlight: color(COLOR_HIGHLIGHT),
        highlight_text: color(COLOR_HIGHLIGHTTEXT),
    })
}

#[cfg(not(windows))]
fn system_colors() -> Option<SystemColors> {
    None
}

// No system calls on the hot drawing path. Tests inject deterministic palettes.
thread_local! {
    static SYSTEM: std::cell::Cell<Option<SystemColors>> =
        std::cell::Cell::new(if cfg!(test) { None } else { system_colors() });
}

impl Theme {
    pub fn refresh_system_colors() {
        SYSTEM.set(system_colors());
    }

    fn apply_system_colors(mut self, p: SystemColors) -> Self {
        self.high_contrast = true;
        self.surface = p.background;
        self.sidebar = p.background;
        self.panel = p.background;
        self.subtle = p.background;
        self.track = p.background;
        self.hover = p.background;
        self.selected = p.background;
        self.nav_active = p.background;
        self.border = p.text;
        self.border_strong = p.text;
        self.text_1 = p.text;
        self.text_2 = p.text;
        self.text_3 = if contrast(p.disabled, p.background) >= 4.5 {
            p.disabled
        } else {
            p.text
        };
        self.ink = p.text;
        self.ink_inv = p.background;
        self.accent = p.highlight;
        self.accent_inv = p.highlight_text;
        self.accent_soft = rgba(0, 0.);
        self.accent_fill_a = p.highlight;
        self.accent_fill_b = p.highlight;
        self.accent_ink = p.highlight_text;
        self.accent_deep = p.highlight;
        self.nav_wash_a = rgba(0, 0.);
        self.nav_wash_b = rgba(0, 0.);
        self.accent_glow = rgba(0, 0.);
        self.bg_top = p.background;
        self.bg_bottom = p.background;
        self.sidebar_top = p.background;
        self.sidebar_bottom = p.background;
        self.focus = if contrast(p.highlight, p.background) >= 4.5 {
            p.highlight
        } else {
            p.text
        };
        self.success = p.text;
        self.amber = p.text;
        self.danger = p.text;
        self
    }

    pub fn light() -> Self {
        Self::with_accent(AccentColor::Amethyst)
    }

    pub fn with_accent(accent_color: AccentColor) -> Self {
        Self::with_custom_accent(accent_color, None)
    }

    pub fn with_custom_accent(accent_color: AccentColor, custom_hex: Option<u32>) -> Self {
        let custom_accent_hex = custom_hex.map(|hex| hex & 0x00FF_FFFF);
        let (accent, _, accent_soft) = match (accent_color, custom_accent_hex) {
            (AccentColor::Custom, Some(hex)) => {
                let c = rgb(hex);
                let inv = foreground(c);
                (c, inv, rgba(hex, 0.12))
            }
            _ => accent_palette(accent_color),
        };
        let accent_inv = foreground(accent);
        let mist = accent_color == AccentColor::Amethyst && custom_accent_hex.is_none();
        let (accent_fill_a, accent_fill_b, accent_ink) = if mist {
            (rgb(0xdfd3f7), rgb(0xe8d6e6), rgb(0x3a2f52))
        } else {
            (accent, accent, accent_inv)
        };
        let (accent_deep, nav_wash_a, nav_wash_b, accent_glow) = if mist {
            (
                rgb(0x5d4c83),
                rgba(0xdfd3f7, 0.48),
                rgba(0xe8d6e6, 0.26),
                rgba(0xcbb5e6, 0.18),
            )
        } else {
            (accent, accent_soft, accent_soft, accent_soft)
        };
        let mut theme = Self {
            accent_color,
            custom_accent_hex,
            surface: rgb(0xf7f4fb),
            sidebar: rgb(0xf3edfa),
            panel: rgb(0xfefdff),
            subtle: rgb(0xf3eff8),
            track: rgb(0xece7f5),
            hover: rgb(0xf8f4fd),
            selected: rgb(0xeee8f8),
            nav_active: rgb(0xe9e2f6),
            border: rgba(0x342c4a, 0.08),
            border_strong: rgba(0x342c4a, 0.14),
            text_1: rgb(0x26232e),
            text_2: rgb(0x5b5568),
            text_3: rgb(0x666073),
            ink: rgb(0x1b1824),
            ink_inv: rgb(0xffffff),
            accent,
            focus: accent,
            high_contrast: false,
            accent_inv,
            accent_soft,
            accent_fill_a,
            accent_fill_b,
            accent_ink,
            accent_deep,
            nav_wash_a,
            nav_wash_b,
            accent_glow,
            bg_top: rgb(0xfbfafd),
            bg_bottom: rgb(0xf2edf9),
            sidebar_top: rgb(0xf6f1fc),
            sidebar_bottom: rgb(0xefe8f7),
            success: rgb(0x4e9a72),
            amber: rgb(0xb98548),
            danger: rgb(0xbf6262),
        };
        if let Some(p) = SYSTEM.get() {
            return theme.apply_system_colors(p);
        }
        // Use the composited selection, not just a bare panel, for contrast.
        let a = accent_soft.a;
        let sel = theme.selected;
        let selected = D2D1_COLOR_F {
            r: sel.r * (1. - a) + accent_soft.r * a,
            g: sel.g * (1. - a) + accent_soft.g * a,
            b: sel.b * (1. - a) + accent_soft.b * a,
            a: 1.,
        };
        if [
            theme.surface,
            theme.panel,
            theme.hover,
            theme.subtle,
            selected,
        ]
        .iter()
        .any(|bg| contrast(accent, *bg) < 4.5)
        {
            theme.focus = theme.ink;
        }
        if contrast(theme.text_3, selected) < 4.5 {
            theme.text_3 = theme.text_1;
        }
        theme
    }

    pub fn set_accent(&mut self, accent: AccentColor) {
        *self = Self::with_custom_accent(accent, self.custom_accent_hex);
    }

    pub const fn metric_color(&self, kind: MetricKind) -> D2D1_COLOR_F {
        if self.high_contrast || !matches!(self.accent_color, AccentColor::Multi) {
            return self.focus;
        }
        match kind {
            MetricKind::Cpu => rgb(0x3a6898),
            MetricKind::Memory => rgb(0x6b5c94),
            MetricKind::Disk => rgb(0x2f7a68),
            MetricKind::Network => rgb(0xb36b38),
            MetricKind::Gpu => rgb(0x9e4c5d),
            MetricKind::Npu => rgb(0x4b6a88),
            MetricKind::History => rgb(0x4a748a),
        }
    }

    pub const fn metric_soft(&self, kind: MetricKind) -> D2D1_COLOR_F {
        let c = self.metric_color(kind);
        D2D1_COLOR_F {
            r: c.r,
            g: c.g,
            b: c.b,
            a: 0.08,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_contrast_preserves_swatch_but_keeps_foreground_and_focus_visible() {
        for hex in [
            0x00ff00, 0xffffff, 0, 0x777777, 0xf7f7f8, 0x16171a, 0x25272d,
        ] {
            let t = Theme::with_custom_accent(AccentColor::Custom, Some(hex));
            assert_eq!(t.custom_accent_hex, Some(hex));
            assert!(contrast(t.accent, t.accent_inv) >= 4.5);
            for bg in [t.surface, t.panel, t.subtle, t.hover, t.selected] {
                assert!(contrast(t.focus, bg) >= 3.);
                assert!(contrast(t.text_3, bg) >= 4.5);
            }
        }
    }

    #[test]
    fn amethyst_mist_tokens_keep_body_ink_neutral() {
        let t = Theme::light();
        assert_eq!(t.accent_color, AccentColor::Amethyst);
        assert!(contrast(t.text_1, t.panel) >= 10.0);
        assert_eq!(t.accent_fill_a.r, 0xdf as f32 / 255.0);
        assert!(contrast(t.accent_ink, t.accent_fill_b) >= 4.5);
    }

    #[test]
    fn high_contrast_overrides_manual_accents_without_losing_user_settings() {
        for (bg, fg) in [(0, 0xffffff), (0xffffff, 0)] {
            let p = SystemColors {
                background: rgb(bg),
                text: rgb(fg),
                disabled: rgb(0x787878),
                highlight: rgb(fg),
                highlight_text: rgb(bg),
            };
            let t = Theme::with_custom_accent(AccentColor::Custom, Some(0xff00ff))
                .apply_system_colors(p);
            assert!(t.high_contrast);
            assert_eq!(t.custom_accent_hex, Some(0xff00ff));
            assert!(contrast(t.surface, t.focus) >= 4.5);
            assert!(contrast(t.accent, t.accent_inv) >= 4.5);
            assert_eq!(t.accent_soft.a, 0.);
        }
    }

    #[test]
    fn theme_set_accent_preserves_custom_accent_hex() {
        let mut t = Theme::with_custom_accent(AccentColor::Custom, Some(0xE11D48));
        assert_eq!(t.custom_accent_hex, Some(0xE11D48));
        let expected_r = (0xE1 as f32) / 255.0;
        assert!((t.accent.r - expected_r).abs() < 0.001);

        t.set_accent(AccentColor::Cobalt);
        assert_eq!(t.custom_accent_hex, Some(0xE11D48));
        t.set_accent(AccentColor::Custom);
        assert!((t.accent.r - expected_r).abs() < 0.001);
    }

    #[test]
    fn accent_color_from_u8_maps_all_variants() {
        assert_eq!(AccentColor::from_u8(0), AccentColor::Mono);
        assert_eq!(AccentColor::from_u8(1), AccentColor::Cobalt);
        assert_eq!(AccentColor::from_u8(2), AccentColor::Emerald);
        assert_eq!(AccentColor::from_u8(3), AccentColor::Orange);
        assert_eq!(AccentColor::from_u8(4), AccentColor::Multi);
        assert_eq!(AccentColor::from_u8(5), AccentColor::Violet);
        assert_eq!(AccentColor::from_u8(7), AccentColor::Amethyst);
        assert_eq!(AccentColor::from_u8(99), AccentColor::Mono);
    }
}
