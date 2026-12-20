use gpui::{App, Hsla, hsla};
use gpui_component::{Theme, ThemeMode as GpuiThemeMode};
use raymob_core::{config::ThemeMode, domain::ContentType};

#[derive(Clone, Copy, Debug)]
pub struct ThemePalette {
    pub is_dark: bool,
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
    pub badge_text: Hsla,
    pub badge_link: Hsla,
    pub badge_email: Hsla,
    pub badge_color: Hsla,
    pub badge_image: Hsla,
    pub badge_file: Hsla,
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
    pub fn dark() -> Self {
        Self {
            is_dark: true,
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
            badge_text: hsla(215.0 / 360.0, 0.16, 0.64, 1.0),
            badge_link: hsla(206.0 / 360.0, 0.88, 0.60, 1.0),
            badge_email: hsla(168.0 / 360.0, 0.68, 0.52, 1.0),
            badge_color: hsla(332.0 / 360.0, 0.78, 0.62, 1.0),
            badge_image: hsla(142.0 / 360.0, 0.62, 0.54, 1.0),
            badge_file: hsla(34.0 / 360.0, 0.86, 0.58, 1.0),
        }
    }

    #[must_use]
    pub fn light() -> Self {
        Self {
            is_dark: false,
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
            badge_text: hsla(215.0 / 360.0, 0.18, 0.42, 1.0),
            badge_link: hsla(208.0 / 360.0, 0.84, 0.44, 1.0),
            badge_email: hsla(168.0 / 360.0, 0.70, 0.36, 1.0),
            badge_color: hsla(332.0 / 360.0, 0.72, 0.48, 1.0),
            badge_image: hsla(142.0 / 360.0, 0.60, 0.36, 1.0),
            badge_file: hsla(30.0 / 360.0, 0.86, 0.42, 1.0),
        }
    }

    #[must_use]
    pub fn window_surface(&self, backdrop_active: bool) -> Hsla {
        if backdrop_active {
            let alpha = if self.is_dark { 0.84 } else { 0.86 };
            self.surface.opacity(alpha)
        } else {
            self.surface
        }
    }

    #[must_use]
    pub const fn badge_color(&self, content_type: ContentType) -> Hsla {
        match content_type {
            ContentType::Text => self.badge_text,
            ContentType::Link => self.badge_link,
            ContentType::Email => self.badge_email,
            ContentType::Color => self.badge_color,
            ContentType::Image => self.badge_image,
            ContentType::File => self.badge_file,
        }
    }

    pub fn apply_to_gpui_theme(&self, backdrop_active: bool, cx: &mut App) {
        let gpui_mode = if self.is_dark {
            GpuiThemeMode::Dark
        } else {
            GpuiThemeMode::Light
        };
        Theme::change(gpui_mode, None, cx);
        let theme = Theme::global_mut(cx);
        theme.background = self.window_surface(backdrop_active);
        theme.foreground = self.text_primary;
        theme.muted_foreground = self.text_muted;
        theme.border = self.border;
        theme.accent = self.accent;
    }
}

#[cfg(test)]
mod tests {
    use raymob_core::config::ThemeMode;

    use super::ThemePalette;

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
}
