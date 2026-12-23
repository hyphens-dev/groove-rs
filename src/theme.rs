use gpui_kit::Hsla;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

/// Accent color presets available in Settings. (label, base, hover)
pub const ACCENTS: &[(&str, u32, u32)] = &[
    ("Groove 蓝", 0x0078d7, 0x1a86dc),
    ("靛紫", 0x7160e8, 0x8b7cf6),
    ("青碧", 0x00897b, 0x1aa99a),
    ("珊瑚红", 0xd1434f, 0xe85b66),
    ("琥珀金", 0xc77d18, 0xdb922e),
];

static ACCENT: AtomicUsize = AtomicUsize::new(0);

/// Color overrides from a plugin theme (validated #RRGGBB values).
#[derive(Clone, Copy, Default)]
pub struct ThemeOverride {
    pub accent: Option<u32>,
    pub accent_hover: Option<u32>,
    pub bg: Option<u32>,
    pub surface: Option<u32>,
    pub text: Option<u32>,
    pub text_secondary: Option<u32>,
}

static OVERRIDE: Mutex<Option<ThemeOverride>> = Mutex::new(None);
static DARK: AtomicBool = AtomicBool::new(true);

/// Groove-inspired palette. Colors are resolved from a global preset + mode so
/// the whole app can be re-skinned from Settings without touching any view.
pub struct GrooveTheme;

impl GrooveTheme {
    // ----- theme controls -------------------------------------------------
    pub fn set_accent(i: usize) {
        ACCENT.store(i.min(ACCENTS.len() - 1), Ordering::Relaxed);
    }
    pub fn accent_index() -> usize {
        ACCENT.load(Ordering::Relaxed)
    }
    pub fn accent_name() -> &'static str {
        ACCENTS[Self::accent_index()].0
    }
    pub fn set_dark(v: bool) {
        DARK.store(v, Ordering::Relaxed);
    }
    pub fn is_dark() -> bool {
        DARK.load(Ordering::Relaxed)
    }

    fn accent_hex() -> (u32, u32) {
        let (_, base, hover) = ACCENTS[Self::accent_index()];
        (base, hover)
    }

    pub fn set_override(v: Option<ThemeOverride>) {
        *OVERRIDE.lock().unwrap() = v;
    }
    fn over() -> Option<ThemeOverride> {
        *OVERRIDE.lock().unwrap()
    }

    // ----- backgrounds / surfaces ----------------------------------------
    pub fn bg() -> Hsla {
        if let Some(c) = Self::over().and_then(|o| o.bg) { return rgb(c); }
        if Self::is_dark() { rgb(0x101010) } else { rgb(0xf4f4f6) }
    }
    pub fn bg_deep() -> Hsla {
        if Self::is_dark() { rgb(0x080808) } else { rgb(0xe8e8ec) }
    }
    pub fn panel() -> Hsla {
        if Self::is_dark() { rgba(0x1a1a1acc) } else { rgba(0xffffffdd) }
    }
    pub fn panel_solid() -> Hsla {
        if Self::is_dark() { rgb(0x1c1c1c) } else { rgb(0xffffff) }
    }
    pub fn surface() -> Hsla {
        if let Some(c) = Self::over().and_then(|o| o.surface) { return rgb(c); }
        if Self::is_dark() { rgb(0x252525) } else { rgb(0xe4e4e8) }
    }
    pub fn surface_hover() -> Hsla {
        if Self::is_dark() { rgb(0x323232) } else { rgb(0xd6d6dc) }
    }

    // ----- accent ---------------------------------------------------------
    pub fn accent() -> Hsla {
        rgb(Self::over().and_then(|o| o.accent).unwrap_or(Self::accent_hex().0))
    }
    pub fn accent_hover() -> Hsla {
        rgb(Self::over().and_then(|o| o.accent_hover)
            .unwrap_or_else(|| Self::over().and_then(|o| o.accent).unwrap_or(Self::accent_hex().1)))
    }
    /// Text drawn on top of an accent-colored surface (always light).
    pub fn on_accent() -> Hsla {
        rgb(0xffffff)
    }

    // ----- text -----------------------------------------------------------
    pub fn text() -> Hsla {
        if let Some(c) = Self::over().and_then(|o| o.text) { return rgb(c); }
        if Self::is_dark() { rgb(0xf5f5f5) } else { rgb(0x1a1a1a) }
    }
    pub fn text_secondary() -> Hsla {
        if let Some(c) = Self::over().and_then(|o| o.text_secondary) { return rgb(c); }
        if Self::is_dark() { rgb(0x9a9a9a) } else { rgb(0x55555a) }
    }
    pub fn text_dim() -> Hsla {
        if Self::is_dark() { rgb(0x6a6a6a) } else { rgb(0x909098) }
    }

    pub fn border() -> Hsla {
        if Self::is_dark() { rgba(0xffffff14) } else { rgba(0x0000001a) }
    }
    pub fn shadow() -> Hsla {
        rgba(0x00000080)
    }
}

fn rgb(hex: u32) -> Hsla {
    gpui_kit::rgb(hex).into()
}

fn rgba(hex: u32) -> Hsla {
    gpui_kit::rgba(hex).into()
}
