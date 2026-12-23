use gpui::{App, Hsla, hsla};
use gpui_component::{Theme, ThemeMode as GpuiThemeMode};
use snapmob_core::config::{BackdropMode, ThemeMode};

pub const MONO_FONT_PRIMARY: &str = "Cascadia Mono";
pub const MONO_FONT_FALLBACK: &str = "Consolas";

#[must_use]
pub fn resolve_mono_font(available_fonts: &[String]) -> &'static str {
    if available_fonts
        .iter()
        .any(|font| font.eq_ignore_ascii_case(MONO_FONT_PRIMARY))
    {
        MONO_FONT_PRIMARY
    } else {
        MONO_FONT_FALLBACK
    }
}

#[must_use]
pub fn detect_mono_font(cx: &App) -> &'static str {
    resolve_mono_font(&cx.text_system().all_font_names())
}

#[derive(Clone, Copy, Debug)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub mono_font: &'static str,
    pub surface: Hsla,
    pub surface_elevated: Hsla,
    pub surface_subtle: Hsla,
    pub border: Hsla,
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub selection_bg: Hsla,
    pub hover_bg: Hsla,
    pub keycap_bg: Hsla,
    pub accent: Hsla,
    pub danger: Hsla,
    pub warning: Hsla,
    pub badge_link: Hsla,
    pub badge_email: Hsla,
}

impl ThemePalette {
    #[must_use]
    pub fn resolve(mode: ThemeMode, system_is_dark: bool) -> Self {
        let use_dark = match mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => system_is_dark,
        };
        if use_dark {
            Self::dark()
        } else {
            Self::light()
        }
    }

    #[must_use]
    pub const fn with_mono_font(mut self, mono_font: &'static str) -> Self {
        self.mono_font = mono_font;
        self
    }

    #[must_use]
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            mono_font: MONO_FONT_FALLBACK,
            surface: hsla(225.0 / 360.0, 0.14, 0.11, 1.0),
            surface_elevated: hsla(225.0 / 360.0, 0.14, 0.145, 1.0),
            surface_subtle: hsla(225.0 / 360.0, 0.12, 0.18, 0.65),
            border: hsla(225.0 / 360.0, 0.12, 1.0, 0.09),
            text_primary: hsla(220.0 / 360.0, 0.16, 0.94, 1.0),
            text_secondary: hsla(220.0 / 360.0, 0.10, 0.72, 1.0),
            text_muted: hsla(220.0 / 360.0, 0.08, 0.52, 1.0),
            selection_bg: hsla(214.0 / 360.0, 0.65, 0.56, 0.22),
            hover_bg: hsla(220.0 / 360.0, 0.15, 1.0, 0.06),
            keycap_bg: hsla(220.0 / 360.0, 0.14, 1.0, 0.09),
            accent: hsla(212.0 / 360.0, 0.92, 0.62, 1.0),
            danger: hsla(0.0, 0.78, 0.62, 1.0),
            warning: hsla(38.0 / 360.0, 0.92, 0.56, 1.0),
            badge_link: hsla(206.0 / 360.0, 0.88, 0.60, 1.0),
            badge_email: hsla(168.0 / 360.0, 0.68, 0.52, 1.0),
        }
    }

    #[must_use]
    pub fn light() -> Self {
        Self {
            is_dark: false,
            mono_font: MONO_FONT_FALLBACK,
            surface: hsla(220.0 / 360.0, 0.20, 0.97, 1.0),
            surface_elevated: hsla(220.0 / 360.0, 0.18, 0.935, 1.0),
            surface_subtle: hsla(220.0 / 360.0, 0.14, 0.89, 0.70),
            border: hsla(225.0 / 360.0, 0.16, 0.14, 0.11),
            text_primary: hsla(224.0 / 360.0, 0.24, 0.13, 1.0),
            text_secondary: hsla(222.0 / 360.0, 0.14, 0.34, 1.0),
            text_muted: hsla(220.0 / 360.0, 0.10, 0.50, 1.0),
            selection_bg: hsla(212.0 / 360.0, 0.82, 0.50, 0.15),
            hover_bg: hsla(225.0 / 360.0, 0.20, 0.14, 0.05),
            keycap_bg: hsla(225.0 / 360.0, 0.16, 0.14, 0.08),
            accent: hsla(212.0 / 360.0, 0.84, 0.46, 1.0),
            danger: hsla(0.0, 0.72, 0.48, 1.0),
            warning: hsla(34.0 / 360.0, 0.90, 0.42, 1.0),
            badge_link: hsla(208.0 / 360.0, 0.84, 0.44, 1.0),
            badge_email: hsla(168.0 / 360.0, 0.70, 0.36, 1.0),
        }
    }

    #[must_use]
    pub fn window_surface(&self, backdrop: BackdropMode) -> Hsla {
        let alpha = match (backdrop, self.is_dark) {
            (BackdropMode::Solid, _) => return self.surface,
            (BackdropMode::Mica, true) => 0.72,
            (BackdropMode::Mica, false) => 0.80,
            (BackdropMode::Acrylic, true) => 0.55,
            (BackdropMode::Acrylic, false) => 0.68,
        };
        self.surface.opacity(alpha)
    }

    pub fn apply_to_gpui_theme(&self, backdrop: BackdropMode, cx: &mut App) {
        let gpui_mode = if self.is_dark {
            GpuiThemeMode::Dark
        } else {
            GpuiThemeMode::Light
        };
        Theme::change(gpui_mode, None, cx);
        let theme = Theme::global_mut(cx);
        theme.background = self.window_surface(backdrop);
        theme.foreground = self.text_primary;
        theme.muted_foreground = self.text_muted;
        theme.border = self.border;
        theme.accent = self.accent;
        theme.selection = self.accent.opacity(0.32);
        theme.mono_font_family = self.mono_font.into();
    }
}

#[cfg(test)]
mod tests {
    use snapmob_core::config::{BackdropMode, ThemeMode};

    use super::{MONO_FONT_FALLBACK, MONO_FONT_PRIMARY, ThemePalette, resolve_mono_font};

    #[test]
    fn test_window_surface_opacity_follows_backdrop_material() {
        let dark = ThemePalette::dark();
        assert!((dark.window_surface(BackdropMode::Solid).a - 1.0).abs() < 1e-6);
        let dark_mica = dark.window_surface(BackdropMode::Mica);
        let dark_acrylic = dark.window_surface(BackdropMode::Acrylic);
        assert!((dark_mica.a - 0.72).abs() < 1e-6);
        assert!((dark_acrylic.a - 0.55).abs() < 1e-6);
        assert!(dark_acrylic.a < dark_mica.a);

        let light = ThemePalette::light();
        let light_mica = light.window_surface(BackdropMode::Mica);
        let light_acrylic = light.window_surface(BackdropMode::Acrylic);
        assert!((light_mica.a - 0.80).abs() < 1e-6);
        assert!((light_acrylic.a - 0.68).abs() < 1e-6);
        assert!(dark_mica.a < light_mica.a);
        assert!(dark_acrylic.a < light_acrylic.a);
    }

    #[test]
    fn test_theme_resolution_dark_light_system() {
        let dark = ThemePalette::resolve(ThemeMode::Dark, false);
        assert!(dark.is_dark);
        assert!(dark.surface.l < 0.25);
        assert!(dark.text_primary.l > 0.75);

        let light = ThemePalette::resolve(ThemeMode::Light, true);
        assert!(!light.is_dark);
        assert!(light.surface.l > 0.85);
        assert!(light.text_primary.l < 0.25);

        let sys_dark = ThemePalette::resolve(ThemeMode::System, true);
        assert!(sys_dark.is_dark);
        assert_eq!(sys_dark.surface, dark.surface);

        let sys_light = ThemePalette::resolve(ThemeMode::System, false);
        assert!(!sys_light.is_dark);
        assert_eq!(sys_light.surface, light.surface);
    }

    #[test]
    fn test_resolve_mono_font_prefers_cascadia_mono_with_consolas_fallback() {
        let with_cascadia = vec![
            "Segoe UI Variable".to_owned(),
            "Cascadia Mono".to_owned(),
            "Consolas".to_owned(),
        ];
        assert_eq!(resolve_mono_font(&with_cascadia), MONO_FONT_PRIMARY);

        let case_insensitive = vec!["cascadia mono".to_owned()];
        assert_eq!(resolve_mono_font(&case_insensitive), MONO_FONT_PRIMARY);

        let without_cascadia = vec!["Segoe UI".to_owned(), "Consolas".to_owned()];
        assert_eq!(resolve_mono_font(&without_cascadia), MONO_FONT_FALLBACK);

        assert_eq!(resolve_mono_font(&[]), MONO_FONT_FALLBACK);
    }
}
