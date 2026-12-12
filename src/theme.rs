//! Dark, light and automatic color palettes, spacing, text styles and bundled
//! monospace font (UI-SPEC).
//!
//! Colors are read through accessor functions instead of constants so the whole
//! UI — including custom-painted editors, tabs and scrollbars — follows the
//! active [`ThemeMode`] without threading a palette through every view. Layout
//! constants stay constant.

use eframe::egui::{self, Color32, FontFamily, FontId, TextStyle};
use std::sync::atomic::{AtomicU8, Ordering};

/// The built-in appearances. Persisted by label in the config file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
    /// Match the light or dark setting of the operating system. This is the
    /// first-run default, so a new install looks like the rest of the desktop.
    #[default]
    Auto,
}

impl ThemeMode {
    /// Stable config label; also accepted case-insensitively when loading.
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::Auto => "auto",
        }
    }

    /// Parses a persisted label. Unknown values fall back to the default at the
    /// call site so a newer config never makes Whim unreadable. `system` is
    /// accepted as an alias for `auto`, the name an earlier build wrote.
    pub fn from_label(label: &str) -> Option<Self> {
        match label.trim().to_ascii_lowercase().as_str() {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            "auto" | "system" => Some(Self::Auto),
            _ => None,
        }
    }

    /// The appearance to paint with. `Auto` follows `system_theme`, and falls
    /// back to dark when the OS does not report a setting.
    pub fn resolve(self, system_theme: Option<egui::Theme>) -> ThemeMode {
        match self {
            Self::Dark => Self::Dark,
            Self::Light => Self::Light,
            Self::Auto => match system_theme {
                Some(egui::Theme::Light) => Self::Light,
                _ => Self::Dark,
            },
        }
    }

    /// True when the user asked Whim to follow the OS.
    pub fn is_auto(self) -> bool {
        matches!(self, Self::Auto)
    }

    /// Stored form of the painted mode; `Auto` is resolved before it is
    /// stored, so the process never paints with a choice it cannot see.
    fn key(self) -> u8 {
        match self.resolve(None) {
            Self::Light => 1,
            _ => 0,
        }
    }
}

/// Syntax colors for fenced code blocks in the Markdown preview. The config
/// stores one choice for light mode and one for dark mode, by stable label.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CodeTheme {
    /// The shipped pair: InspiredGitHub for light, base16-ocean for dark.
    #[default]
    Whim,
    Solarized,
    Ocean,
}

impl CodeTheme {
    /// Every choice, in menu order.
    pub const ALL: [Self; 3] = [Self::Whim, Self::Solarized, Self::Ocean];

    /// Stable config label; also accepted case-insensitively when loading.
    pub fn label(self) -> &'static str {
        match self {
            Self::Whim => "whim",
            Self::Solarized => "solarized",
            Self::Ocean => "ocean",
        }
    }

    /// Name shown in Settings.
    pub fn name(self) -> &'static str {
        match self {
            Self::Whim => "Whim",
            Self::Solarized => "Solarized",
            Self::Ocean => "Ocean",
        }
    }

    /// Parses a persisted label; an unknown value maps to `None`.
    pub fn from_label(label: &str) -> Option<Self> {
        match label.trim().to_ascii_lowercase().as_str() {
            "whim" => Some(Self::Whim),
            "solarized" => Some(Self::Solarized),
            "ocean" => Some(Self::Ocean),
            _ => None,
        }
    }
}

/// One complete set of UI colors. Keep text pairs above 4.5:1 contrast.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dominant: Color32,
    pub secondary: Color32,
    pub separator: Color32,
    pub accent: Color32,
    pub destructive: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub muted_dim: Color32,
    pub selection: Color32,
    pub selection_inactive: Color32,
    pub overlay_scrim: Color32,
    pub drop_fill: Color32,
}

impl Palette {
    pub const DARK: Self = Self {
        dominant: Color32::from_rgb(0x1E, 0x1F, 0x22),
        secondary: Color32::from_rgb(0x2B, 0x2D, 0x31),
        separator: Color32::from_rgb(0x3A, 0x3C, 0x41),
        accent: Color32::from_rgb(0x4C, 0x9A, 0xFF),
        destructive: Color32::from_rgb(0xF2, 0x55, 0x5A),
        text: Color32::from_rgb(0xD8, 0xDA, 0xDF),
        muted: Color32::from_rgb(0x8B, 0x8F, 0x98),
        muted_dim: Color32::from_rgba_unmultiplied_const(0x8B, 0x8F, 0x98, 153),
        selection: Color32::from_rgba_unmultiplied_const(0x4C, 0x9A, 0xFF, 89),
        selection_inactive: Color32::from_rgba_unmultiplied_const(0x4C, 0x9A, 0xFF, 51),
        overlay_scrim: Color32::from_black_alpha(128),
        drop_fill: Color32::from_rgba_unmultiplied_const(0x4C, 0x9A, 0xFF, 26),
    };

    pub const LIGHT: Self = Self {
        dominant: Color32::from_rgb(0xFA, 0xFA, 0xFA),
        secondary: Color32::from_rgb(0xF1, 0xF3, 0xF5),
        separator: Color32::from_rgb(0xD8, 0xDD, 0xE3),
        accent: Color32::from_rgb(0x1D, 0x4E, 0xD8),
        destructive: Color32::from_rgb(0xB4, 0x23, 0x18),
        text: Color32::from_rgb(0x1F, 0x23, 0x28),
        muted: Color32::from_rgb(0x57, 0x60, 0x6A),
        muted_dim: Color32::from_rgba_unmultiplied_const(0x57, 0x60, 0x6A, 153),
        selection: Color32::from_rgba_unmultiplied_const(0x1D, 0x4E, 0xD8, 64),
        selection_inactive: Color32::from_rgba_unmultiplied_const(0x1D, 0x4E, 0xD8, 36),
        overlay_scrim: Color32::from_black_alpha(96),
        drop_fill: Color32::from_rgba_unmultiplied_const(0x1D, 0x4E, 0xD8, 28),
    };
}

/// Process-wide appearance. A single-window desktop app has exactly one active
/// theme, and keeping it here lets paint-only helpers (syntax spans, scrollbars)
/// stay palette-free.
static MODE: AtomicU8 = AtomicU8::new(0);

pub fn mode() -> ThemeMode {
    match MODE.load(Ordering::Relaxed) {
        1 => ThemeMode::Light,
        _ => ThemeMode::Dark,
    }
}

pub fn set_mode(mode: ThemeMode) {
    MODE.store(mode.key(), Ordering::Relaxed);
}

pub fn palette_for(mode: ThemeMode) -> &'static Palette {
    match mode.resolve(None) {
        ThemeMode::Light => &Palette::LIGHT,
        _ => &Palette::DARK,
    }
}

pub fn palette() -> &'static Palette {
    palette_for(mode())
}

pub fn dominant() -> Color32 {
    palette().dominant
}

pub fn secondary() -> Color32 {
    palette().secondary
}

pub fn separator() -> Color32 {
    palette().separator
}

pub fn accent() -> Color32 {
    palette().accent
}

pub fn destructive() -> Color32 {
    palette().destructive
}

pub fn text() -> Color32 {
    palette().text
}

pub fn muted() -> Color32 {
    palette().muted
}

pub fn muted_dim() -> Color32 {
    palette().muted_dim
}

pub fn selection() -> Color32 {
    palette().selection
}

pub fn selection_inactive() -> Color32 {
    palette().selection_inactive
}

pub fn overlay_scrim() -> Color32 {
    palette().overlay_scrim
}

pub fn drop_fill() -> Color32 {
    palette().drop_fill
}

/// Active find-match overlay. Light mode uses a little less of the accent so
/// dark document text keeps at least 4.5:1 contrast over the tinted row.
pub fn search_active_fill() -> Color32 {
    search_active_fill_for(mode())
}

fn search_active_fill_for(mode: ThemeMode) -> Color32 {
    palette_for(mode)
        .accent
        .gamma_multiply(match mode.resolve(None) {
            ThemeMode::Light => 0.45,
            _ => 0.55,
        })
}

/// Non-active find matches.
pub fn search_inactive_fill() -> Color32 {
    accent().gamma_multiply(match mode() {
        ThemeMode::Light => 0.20,
        _ => 0.22,
    })
}

/// Every occurrence of the selected text, in the source view and in the preview.
/// Lighter than a Find match so the two can sit on screen together.
pub fn occurrence_fill() -> Color32 {
    accent().gamma_multiply(0.16)
}

/// WCAG relative-luminance contrast between two opaque colors.
pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    fn channel(v: u8) -> f32 {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }

    fn luminance(c: Color32) -> f32 {
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    }

    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

pub const ROW_HEIGHT: f32 = 20.0;
pub const MONO_SIZE: f32 = 14.0;
pub const BANNER_H: f32 = 24.0;
pub const TAB_H: f32 = 24.0;

/// Applies spacing, text styles, the bundled font and one appearance. Call
/// once at startup with the saved preference; [`apply_theme`] alone is enough
/// for a theme switch.
pub fn apply(ctx: &egui::Context, mode: ThemeMode) {
    apply_theme(ctx, mode);
    configure_styles(ctx);

    #[cfg(feature = "bundled-mono")]
    {
        use std::sync::Arc;
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert(
            "jetbrains-mono".to_owned(),
            Arc::new(egui::FontData::from_static(include_bytes!(
                "../assets/fonts/JetBrainsMono-Regular.ttf"
            ))),
        );
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "jetbrains-mono".to_owned());
        ctx.set_fonts(fonts);
    }
}

/// Applies one mode and refreshes both style slots. Dark and Light become an
/// explicit egui preference so Whim's custom painting and egui's widgets always
/// agree. `Auto` passes egui its own `System` preference instead, so a change
/// in the OS reaches the standard widgets without the user picking again.
///
/// Fonts and spacing are handled by [`apply`]; this function is enough for a
/// theme switch.
pub fn apply_theme(ctx: &egui::Context, mode: ThemeMode) {
    ctx.set_visuals_of(egui::Theme::Dark, visuals_for(ThemeMode::Dark));
    ctx.set_visuals_of(egui::Theme::Light, visuals_for(ThemeMode::Light));
    match mode {
        ThemeMode::Auto => ctx.set_theme(egui::ThemePreference::System),
        explicit => ctx.set_theme(egui_theme(explicit)),
    }
}

/// egui's selection for a mode. `Auto` has no fixed selection, so it maps to
/// dark here and [`apply_theme`] asks egui to follow the OS instead.
pub fn egui_theme(mode: ThemeMode) -> egui::Theme {
    match mode.resolve(None) {
        ThemeMode::Light => egui::Theme::Light,
        _ => egui::Theme::Dark,
    }
}

fn configure_styles(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 4.0);
        style.spacing.button_padding = egui::vec2(8.0, 4.0);
        style
            .text_styles
            .insert(TextStyle::Body, FontId::new(14.0, FontFamily::Proportional));
        style.text_styles.insert(
            TextStyle::Small,
            FontId::new(12.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(14.0, FontFamily::Monospace),
        );
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(14.0, FontFamily::Proportional),
        );
    });
}

/// Builds the standard-widget appearance for one mode. Split from
/// [`apply_theme`] so it can be checked without touching the process theme.
pub fn visuals_for(mode: ThemeMode) -> egui::Visuals {
    let mode = mode.resolve(None);
    let p = palette_for(mode);
    let mut v = match mode {
        ThemeMode::Light => egui::Visuals::light(),
        _ => egui::Visuals::dark(),
    };
    v.panel_fill = p.dominant;
    v.window_fill = p.dominant;
    v.override_text_color = Some(p.text);
    v.selection.bg_fill = p.selection;
    v.selection.stroke = egui::Stroke::new(1.0, p.accent);

    // Keep the established dark widget look; only the new light palette needs
    // its own standard-widget fills and borders.
    if mode == ThemeMode::Light {
        v.hyperlink_color = p.accent;
        v.window_stroke = egui::Stroke::new(1.0, p.separator);

        v.widgets.noninteractive.bg_fill = p.dominant;
        v.widgets.noninteractive.weak_bg_fill = p.dominant;
        v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, p.separator);
        v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, p.text);

        v.widgets.inactive.bg_fill = p.secondary;
        v.widgets.inactive.weak_bg_fill = p.secondary;
        v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, p.separator);
        v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, p.text);

        v.widgets.hovered.bg_fill = p.separator;
        v.widgets.hovered.weak_bg_fill = p.separator;
        v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, p.accent);
        v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, p.text);

        v.widgets.active.bg_fill = p.separator;
        v.widgets.active.weak_bg_fill = p.separator;
        v.widgets.active.bg_stroke = egui::Stroke::new(1.0, p.accent);
        v.widgets.active.fg_stroke = egui::Stroke::new(1.0, p.text);

        v.widgets.open.bg_fill = p.secondary;
        v.widgets.open.weak_bg_fill = p.secondary;
        v.widgets.open.bg_stroke = egui::Stroke::new(1.0, p.separator);
        v.widgets.open.fg_stroke = egui::Stroke::new(1.0, p.text);
    }

    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alphas() {
        let dark = Palette::DARK;
        assert_eq!(dark.muted_dim.a(), 153);
        assert_eq!(dark.selection_inactive.a(), 51);
        assert_eq!(dark.overlay_scrim.a(), 128);
        let light = Palette::LIGHT;
        assert_eq!(light.muted_dim.a(), 153);
        assert_eq!(light.selection_inactive.a(), 36);
        assert_eq!(light.overlay_scrim.a(), 96);
    }

    #[test]
    fn explicit_preference_beats_a_light_system_on_the_first_pass() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            system_theme: Some(egui::Theme::Light),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let ctx = ui.ctx();
            apply_theme(ctx, ThemeMode::Dark);
            assert_eq!(ctx.theme(), egui::Theme::Dark);
            assert_eq!(
                ctx.global_style().visuals.panel_fill,
                Palette::DARK.dominant
            );

            apply_theme(ctx, ThemeMode::Light);
            assert_eq!(ctx.theme(), egui::Theme::Light);
            assert_eq!(
                ctx.global_style().visuals.panel_fill,
                Palette::LIGHT.dominant
            );
        });
        // This test has no painter to consume the font atlas; dropping unapplied
        // texture deltas panics by design in epaint.
        output.textures_delta.clear();
    }

    #[test]
    fn styles_are_configured_for_both_slots() {
        let ctx = egui::Context::default();
        configure_styles(&ctx);
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            let style = ctx.style_of(theme);
            assert_eq!(style.spacing.item_spacing, egui::vec2(8.0, 4.0));
            assert_eq!(style.spacing.button_padding, egui::vec2(8.0, 4.0));
            assert_eq!(style.text_styles[&TextStyle::Body].size, 14.0);
        }
    }

    #[test]
    fn visuals_follow_the_requested_mode() {
        let light = visuals_for(ThemeMode::Light);
        assert!(!light.dark_mode);
        assert_eq!(light.panel_fill, Palette::LIGHT.dominant);
        assert_eq!(light.window_fill, Palette::LIGHT.dominant);
        assert_eq!(light.widgets.inactive.bg_fill, Palette::LIGHT.secondary);
        assert_eq!(light.selection.bg_fill, Palette::LIGHT.selection);

        let dark = visuals_for(ThemeMode::Dark);
        assert!(dark.dark_mode);
        assert_eq!(dark.panel_fill, Palette::DARK.dominant);
        assert_eq!(dark.selection.bg_fill, Palette::DARK.selection);
    }

    #[test]
    fn labels_roundtrip_and_unknown_values_are_rejected() {
        assert_eq!(ThemeMode::from_label("dark"), Some(ThemeMode::Dark));
        assert_eq!(ThemeMode::from_label(" LIGHT "), Some(ThemeMode::Light));
        assert_eq!(ThemeMode::from_label("Auto"), Some(ThemeMode::Auto));
        assert_eq!(
            ThemeMode::from_label("system"),
            Some(ThemeMode::Auto),
            "the label an earlier build wrote still loads"
        );
        assert_eq!(ThemeMode::from_label("solarized"), None);
        for mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::Auto] {
            assert_eq!(ThemeMode::from_label(mode.label()), Some(mode));
        }
    }

    #[test]
    fn auto_matches_the_os_and_falls_back_to_dark() {
        assert_eq!(
            ThemeMode::Auto.resolve(Some(egui::Theme::Light)),
            ThemeMode::Light
        );
        assert_eq!(
            ThemeMode::Auto.resolve(Some(egui::Theme::Dark)),
            ThemeMode::Dark
        );
        assert_eq!(
            ThemeMode::Auto.resolve(None),
            ThemeMode::Dark,
            "an OS that reports no setting paints dark"
        );
        assert!(ThemeMode::Auto.is_auto());
        assert!(!ThemeMode::Light.is_auto());
        // An explicit choice ignores the OS.
        assert_eq!(
            ThemeMode::Light.resolve(Some(egui::Theme::Dark)),
            ThemeMode::Light
        );
        assert_eq!(
            ThemeMode::Dark.resolve(Some(egui::Theme::Light)),
            ThemeMode::Dark
        );
        assert_eq!(
            palette_for(ThemeMode::Auto).dominant,
            Palette::DARK.dominant
        );
    }

    #[test]
    fn auto_preference_hands_the_os_theme_to_egui() {
        for (os, want) in [
            (egui::Theme::Light, egui::Theme::Light),
            (egui::Theme::Dark, egui::Theme::Dark),
        ] {
            let ctx = egui::Context::default();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    system_theme: Some(os),
                    ..Default::default()
                },
                |ui| {
                    apply_theme(ui.ctx(), ThemeMode::Auto);
                    assert_eq!(ui.ctx().theme(), want);
                },
            );
            output.textures_delta.clear();
        }
    }

    fn blend_over(fg: Color32, bg: Color32) -> Color32 {
        let a = f32::from(fg.a()) / 255.0;
        let mix = |f: u8, b: u8| (f32::from(f) * a + f32::from(b) * (1.0 - a)).round() as u8;
        Color32::from_rgb(
            mix(fg.r(), bg.r()),
            mix(fg.g(), bg.g()),
            mix(fg.b(), bg.b()),
        )
    }

    #[test]
    fn light_text_meets_contrast_on_every_surface() {
        let p = Palette::LIGHT;
        for bg in [p.dominant, p.secondary] {
            assert!(contrast_ratio(p.text, bg) >= 7.0, "body text on {bg:?}");
            assert!(contrast_ratio(p.muted, bg) >= 4.5, "muted text on {bg:?}");
            assert!(contrast_ratio(p.accent, bg) >= 4.5, "accent text on {bg:?}");
            assert!(
                contrast_ratio(p.destructive, bg) >= 4.5,
                "destructive text on {bg:?}"
            );
        }
        // The selection is translucent, so judge the composited background.
        let selected_bg = blend_over(p.selection, p.dominant);
        assert!(
            contrast_ratio(p.text, selected_bg) >= 4.5,
            "selected text stays readable"
        );
    }

    #[test]
    fn light_active_search_text_stays_readable() {
        let fill = search_active_fill_for(ThemeMode::Light);
        let background = blend_over(fill, Palette::LIGHT.secondary);
        assert!(contrast_ratio(Palette::LIGHT.text, background) >= 4.5);
    }

    #[test]
    fn dark_text_keeps_its_existing_contrast() {
        let p = Palette::DARK;
        assert!(contrast_ratio(p.text, p.dominant) >= 7.0);
        assert!(contrast_ratio(p.muted, p.dominant) >= 4.5);
        assert!(contrast_ratio(p.accent, p.dominant) >= 4.5);
        assert!(contrast_ratio(p.destructive, p.dominant) >= 4.5);
    }
}

#[cfg(test)]
mod glyph_tests {
    use super::*;

    /// Every non-ASCII character the UI paints, with the family it is painted in.
    ///
    /// The bundled fonts are `Ubuntu-Light` (proportional), Hack (monospace),
    /// JetBrains Mono (monospace, `bundled-mono`) and epaint's five special emoji.
    /// `NotoEmoji` and the full emoji font only come with the `monochrome_emoji_fonts`
    /// feature, which this crate does not enable. A character in none of them is drawn
    /// as an empty box, which is what the search panel's arrows, every check mark and
    /// the blockquote bar did while they asked the proportional family for glyphs only
    /// the monospace fonts have.
    const UI_GLYPHS: &[(FontFamily, char)] = &[
        (FontFamily::Monospace, '\u{25b2}'),    // search: previous match
        (FontFamily::Monospace, '\u{25bc}'),    // search: next match
        (FontFamily::Monospace, '\u{2715}'),    // close and cancel buttons
        (FontFamily::Monospace, '\u{2713}'),    // View menu check marks
        (FontFamily::Monospace, '\u{2502}'),    // rendered blockquote bar
        (FontFamily::Proportional, '\u{2014}'), // em dash in labels
        (FontFamily::Proportional, '\u{2026}'), // ellipsis
        (FontFamily::Proportional, '\u{00b7}'), // middle dot
        (FontFamily::Proportional, '\u{2022}'), // bullet
        (FontFamily::Proportional, '\u{00d7}'), // line-number overflow marker
    ];

    fn frame(ctx: &egui::Context, mut check: impl FnMut(&mut egui::Ui)) {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 200.0),
                )),
                ..Default::default()
            },
            |ui| check(ui),
        );
        output.textures_delta.clear();
    }

    #[test]
    fn ui_glyphs_have_a_bundled_font() {
        let ctx = egui::Context::default();
        // The stack the app installs, bundled monospace and all: the monospace glyphs
        // below live in JetBrains Mono, which is what `bundled-mono` adds.
        apply(&ctx, ThemeMode::Dark);
        frame(&ctx, |_| {}); // builds the font stacks

        let mut missing = Vec::new();
        frame(&ctx, |ui| {
            for (family, ch) in UI_GLYPHS {
                let font_id = FontId::new(12.0, family.clone());
                if !ui.ctx().fonts_mut(|fonts| fonts.has_glyph(&font_id, *ch)) {
                    missing.push(*ch);
                }
            }
        });
        assert!(
            missing.is_empty(),
            "no bundled font has these UI glyphs: {missing:?}"
        );
    }
}
