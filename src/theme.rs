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
///
/// When a plugin theme override is active, colors the protocol has no field
/// for (panel, bg_deep, surface_hover, text_dim, border) are derived from
/// the override colors instead of falling back to the built-in palette —
/// otherwise a plugin theme only half-applies and e.g. a light plugin theme
/// keeps dark panels. With no override the built-in palette is unchanged.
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
    pub fn has_override() -> bool {
        OVERRIDE.lock().unwrap().is_some()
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
        if Self::has_override() { return shift(Self::bg(), -0.035); }
        if Self::is_dark() { rgb(0x080808) } else { rgb(0xe8e8ec) }
    }
    pub fn panel() -> Hsla {
        if Self::has_override() {
            return mix(Self::bg(), Self::surface(), 0.5)
                .alpha(if Self::is_dark() { 0.8 } else { 0.87 });
        }
        if Self::is_dark() { rgba(0x1a1a1acc) } else { rgba(0xffffffdd) }
    }
    pub fn panel_solid() -> Hsla {
        if Self::has_override() { return mix(Self::bg(), Self::surface(), 0.5); }
        if Self::is_dark() { rgb(0x1c1c1c) } else { rgb(0xffffff) }
    }
    pub fn surface() -> Hsla {
        if let Some(c) = Self::over().and_then(|o| o.surface) { return rgb(c); }
        // A theme that only sets bg still gets a matching surface.
        if let Some(c) = Self::over().and_then(|o| o.bg) {
            let base = rgb(c);
            return shift(base, if base.l > 0.5 { -0.045 } else { 0.06 });
        }
        if Self::is_dark() { rgb(0x252525) } else { rgb(0xe4e4e8) }
    }
    pub fn surface_hover() -> Hsla {
        if Self::has_override() {
            let base = Self::surface();
            return shift(base, if base.l > 0.5 { -0.05 } else { 0.05 });
        }
        if Self::is_dark() { rgb(0x323232) } else { rgb(0xd6d6dc) }
    }

    // ----- accent ---------------------------------------------------------
    pub fn accent() -> Hsla {
        rgb(Self::over().and_then(|o| o.accent).unwrap_or(Self::accent_hex().0))
    }
    pub fn accent_hover() -> Hsla {
        if let Some(c) = Self::over().and_then(|o| o.accent_hover) { return rgb(c); }
        if let Some(c) = Self::over().and_then(|o| o.accent) {
            let base = rgb(c);
            return shift(base, if base.l > 0.5 { -0.05 } else { 0.05 });
        }
        rgb(Self::accent_hex().1)
    }
    /// Text drawn on top of an accent-colored surface. White, unless a
    /// plugin accent is so light that white would vanish on it.
    pub fn on_accent() -> Hsla {
        if Self::over().and_then(|o| o.accent).is_some() && Self::accent().l > 0.6 {
            return rgb(0x1a1a1a);
        }
        rgb(0xffffff)
    }

    // ----- text -----------------------------------------------------------
    pub fn text() -> Hsla {
        if let Some(c) = Self::over().and_then(|o| o.text) { return rgb(c); }
        if Self::is_dark() { rgb(0xf5f5f5) } else { rgb(0x1a1a1a) }
    }
    pub fn text_secondary() -> Hsla {
        if let Some(c) = Self::over().and_then(|o| o.text_secondary) { return rgb(c); }
        if let Some(c) = Self::over().and_then(|o| o.text) {
            return mix(rgb(c), Self::bg(), 0.4);
        }
        if Self::is_dark() { rgb(0x9a9a9a) } else { rgb(0x55555a) }
    }
    pub fn text_dim() -> Hsla {
        if Self::has_override() {
            return mix(Self::text_secondary(), Self::bg(), 0.35);
        }
        if Self::is_dark() { rgb(0x6a6a6a) } else { rgb(0x909098) }
    }

    pub fn border() -> Hsla {
        if Self::has_override() { return Self::text().alpha(0.1); }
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

/// Same hue/saturation, lightness moved by `dl` (clamped).
fn shift(c: Hsla, dl: f32) -> Hsla {
    Hsla { l: (c.l + dl).clamp(0.0, 1.0), ..c }
}

/// Blend two colors in HSL space; `t` is the weight of `b`. Hue takes the
/// short way around the wheel. Alpha comes from `a`.
fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let mut dh = b.h - a.h;
    if dh > 0.5 { dh -= 1.0; }
    if dh < -0.5 { dh += 1.0; }
    Hsla {
        h: (a.h + dh * t).rem_euclid(1.0),
        s: a.s + (b.s - a.s) * t,
        l: a.l + (b.l - a.l) * t,
        a: a.a,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test only: the palette lives in globals, parallel tests would race.
    #[test]
    fn plugin_override_derives_uncovered_colors() {
        GrooveTheme::set_dark(true);
        GrooveTheme::set_override(None);
        let builtin_panel = GrooveTheme::panel_solid();
        let builtin_hover = GrooveTheme::surface_hover();

        // Light plugin theme while the built-in mode is dark.
        GrooveTheme::set_dark(false);
        GrooveTheme::set_override(Some(ThemeOverride {
            accent: Some(0xffd54f),
            bg: Some(0xfdf6e3),
            surface: Some(0xeee8d5),
            text: Some(0x073642),
            ..Default::default()
        }));
        assert!(GrooveTheme::has_override());
        // Derived colors follow the override, not the dark built-in palette.
        assert!(GrooveTheme::panel_solid().l > 0.8);
        assert_ne!(GrooveTheme::panel_solid(), builtin_panel);
        assert!(GrooveTheme::bg_deep().l < GrooveTheme::bg().l);
        assert!(GrooveTheme::surface_hover().l < GrooveTheme::surface().l);
        assert_ne!(GrooveTheme::surface_hover(), builtin_hover);
        // text_secondary / text_dim derived from text, progressively dimmer
        // (closer to the light bg).
        assert!(GrooveTheme::text_secondary().l > GrooveTheme::text().l);
        assert!(GrooveTheme::text_dim().l > GrooveTheme::text_secondary().l);
        // Very light accent gets dark on-accent text.
        assert!(GrooveTheme::on_accent().l < 0.5);
        // accent_hover derived when not provided.
        assert_ne!(GrooveTheme::accent_hover(), GrooveTheme::accent());

        GrooveTheme::set_override(None);
        GrooveTheme::set_dark(true);
        assert!(!GrooveTheme::has_override());
        assert_eq!(GrooveTheme::panel_solid(), builtin_panel);
    }
}
