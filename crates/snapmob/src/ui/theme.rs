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

fn elevated_base(is_dark: bool) -> Hsla {
    if is_dark {
        hsla(225.0 / 360.0, 0.14, 0.145, 1.0)
    } else {
        hsla(220.0 / 360.0, 0.18, 0.935, 1.0)
    }
}

fn frosted_tint(is_dark: bool) -> Hsla {
    if is_dark {
        hsla(220.0 / 360.0, 0.16, 0.96, 1.0)
    } else {
        hsla(220.0 / 360.0, 0.20, 1.0, 1.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub mono_font: &'static str,
    pub backdrop: BackdropMode,
    pub surface: Hsla,
    pub surface_elevated: Hsla,
    /// Control fill (chips, toggle rows, input wrappers): frosted tint + border over translucent
    /// glass, opaque base `surface` for Solid.
    pub surface_control: Hsla,
    /// Opaque surface for floating overlays above app content (menus, popovers, dialogs).
    pub surface_overlay: Hsla,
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
    pub fn resolve(mode: ThemeMode, system_is_dark: bool, backdrop: BackdropMode) -> Self {
        let use_dark = match mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => system_is_dark,
        };
        if use_dark {
            Self::dark().with_backdrop(backdrop)
        } else {
            Self::light().with_backdrop(backdrop)
        }
    }

    #[must_use]
    pub const fn with_mono_font(mut self, mono_font: &'static str) -> Self {
        self.mono_font = mono_font;
        self
    }

    /// Applies the active backdrop material. GPUI accumulates destination alpha additively, so
    /// stacked layers only let the backdrop through while their total alpha stays below 1.0:
    /// `window_surface + surface_elevated + surface_control < 1.0`. The elevated and control
    /// layers are low-alpha frosted light tints rather than opaque dark blocks; in translucent
    /// dark modes the window surface is darkened to keep light text readable and `hover_bg` is
    /// strengthened so hover feedback stays distinct from the frosted control fill.
    #[must_use]
    pub fn with_backdrop(mut self, backdrop: BackdropMode) -> Self {
        self.backdrop = backdrop;
        // Derive hover_bg from (is_dark, backdrop) so repeated calls stay idempotent.
        self.hover_bg = if self.is_dark {
            hsla(
                220.0 / 360.0,
                0.15,
                1.0,
                if backdrop == BackdropMode::Solid {
                    0.06
                } else {
                    0.14
                },
            )
        } else {
            hsla(225.0 / 360.0, 0.20, 0.14, 0.05)
        };
        let alpha = match backdrop {
            BackdropMode::Solid => {
                self.surface_elevated = elevated_base(self.is_dark);
                self.surface_control = self.surface;
                return self;
            }
            BackdropMode::Mica if self.is_dark => 0.12,
            BackdropMode::Mica => 0.07,
            BackdropMode::Acrylic if self.is_dark => 0.16,
            BackdropMode::Acrylic => 0.10,
        };
        self.surface_elevated = frosted_tint(self.is_dark).opacity(alpha);
        self.surface_control =
            frosted_tint(self.is_dark).opacity(if self.is_dark { 0.06 } else { 0.05 });
        self
    }

    #[must_use]
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            mono_font: MONO_FONT_FALLBACK,
            backdrop: BackdropMode::Solid,
            surface: hsla(225.0 / 360.0, 0.14, 0.11, 1.0),
            surface_elevated: elevated_base(true),
            surface_control: hsla(225.0 / 360.0, 0.14, 0.11, 1.0),
            surface_overlay: elevated_base(true),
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
            backdrop: BackdropMode::Solid,
            surface: hsla(220.0 / 360.0, 0.20, 0.97, 1.0),
            surface_elevated: elevated_base(false),
            surface_control: hsla(220.0 / 360.0, 0.20, 0.97, 1.0),
            surface_overlay: elevated_base(false),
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
    pub fn window_surface(&self) -> Hsla {
        let alpha = match (self.backdrop, self.is_dark) {
            (BackdropMode::Solid, _) => return self.surface,
            (BackdropMode::Mica, true) => 0.78,
            (BackdropMode::Mica, false) => 0.80,
            (BackdropMode::Acrylic, true) => 0.62,
            (BackdropMode::Acrylic, false) => 0.68,
        };
        self.surface.opacity(alpha)
    }

    pub fn apply_to_gpui_theme(&self, cx: &mut App) {
        let gpui_mode = if self.is_dark {
            GpuiThemeMode::Dark
        } else {
            GpuiThemeMode::Light
        };
        Theme::change(gpui_mode, None, cx);
        let theme = Theme::global_mut(cx);
        theme.background = self.window_surface();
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
        let dark_solid = ThemePalette::resolve(ThemeMode::Dark, false, BackdropMode::Solid);
        assert!((dark_solid.window_surface().a - 1.0).abs() < 1e-6);
        let light_solid = ThemePalette::resolve(ThemeMode::Light, true, BackdropMode::Solid);
        assert!((light_solid.window_surface().a - 1.0).abs() < 1e-6);

        let dark_mica = ThemePalette::resolve(ThemeMode::Dark, false, BackdropMode::Mica);
        let dark_acrylic = ThemePalette::resolve(ThemeMode::Dark, false, BackdropMode::Acrylic);
        assert!((dark_mica.window_surface().a - 0.78).abs() < 1e-6);
        assert!((dark_acrylic.window_surface().a - 0.62).abs() < 1e-6);
        assert!(dark_acrylic.window_surface().a < dark_mica.window_surface().a);

        let light_mica = ThemePalette::resolve(ThemeMode::Light, true, BackdropMode::Mica);
        let light_acrylic = ThemePalette::resolve(ThemeMode::Light, true, BackdropMode::Acrylic);
        assert!((light_mica.window_surface().a - 0.80).abs() < 1e-6);
        assert!((light_acrylic.window_surface().a - 0.68).abs() < 1e-6);
        assert!(light_acrylic.window_surface().a < light_mica.window_surface().a);
        assert!(dark_mica.window_surface().a < light_mica.window_surface().a);
        assert!(dark_acrylic.window_surface().a < light_acrylic.window_surface().a);
    }

    #[test]
    fn test_elevated_surface_follows_backdrop_material() {
        let solid = ThemePalette::resolve(ThemeMode::Dark, false, BackdropMode::Solid);
        assert!((solid.surface_elevated.a - 1.0).abs() < 1e-6);

        let dark_mica = ThemePalette::resolve(ThemeMode::Dark, false, BackdropMode::Mica);
        let dark_acrylic = ThemePalette::resolve(ThemeMode::Dark, false, BackdropMode::Acrylic);
        let light_mica = ThemePalette::resolve(ThemeMode::Light, true, BackdropMode::Mica);
        let light_acrylic = ThemePalette::resolve(ThemeMode::Light, true, BackdropMode::Acrylic);
        assert!((dark_mica.surface_elevated.a - 0.12).abs() < 1e-6);
        assert!((dark_acrylic.surface_elevated.a - 0.16).abs() < 1e-6);
        assert!((light_mica.surface_elevated.a - 0.07).abs() < 1e-6);
        assert!((light_acrylic.surface_elevated.a - 0.10).abs() < 1e-6);

        for palette in [dark_mica, dark_acrylic, light_mica, light_acrylic] {
            let stacked = palette.window_surface().a + palette.surface_elevated.a;
            assert!(stacked < 1.0, "stacked alphas must leave backdrop visible");
            assert!(stacked >= 0.70, "elevated surface must stay readable");
            assert!(
                palette.surface_elevated.l > palette.surface.l,
                "elevated layer must read lighter than the window surface"
            );
        }
        let mica_bleed = 1.0 - (dark_mica.window_surface().a + dark_mica.surface_elevated.a);
        let acrylic_bleed =
            1.0 - (dark_acrylic.window_surface().a + dark_acrylic.surface_elevated.a);
        assert!(acrylic_bleed > mica_bleed);
    }

    #[test]
    fn test_overlay_surface_stays_opaque_for_all_materials() {
        for use_dark in [true, false] {
            let solid = ThemePalette::resolve(
                if use_dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                },
                !use_dark,
                BackdropMode::Solid,
            );
            for backdrop in [
                BackdropMode::Solid,
                BackdropMode::Mica,
                BackdropMode::Acrylic,
            ] {
                let palette = ThemePalette::resolve(
                    if use_dark {
                        ThemeMode::Dark
                    } else {
                        ThemeMode::Light
                    },
                    !use_dark,
                    backdrop,
                );
                assert!(
                    (palette.surface_overlay.a - 1.0).abs() < 1e-6,
                    "floating overlays must stay opaque so content beneath cannot bleed through"
                );
                assert_eq!(palette.surface_overlay, solid.surface_overlay);
            }
        }
    }

    #[test]
    fn test_control_surface_follows_material_within_alpha_budget() {
        let dark_solid = ThemePalette::resolve(ThemeMode::Dark, false, BackdropMode::Solid);
        let light_solid = ThemePalette::resolve(ThemeMode::Light, true, BackdropMode::Solid);
        assert_eq!(dark_solid.surface_control, dark_solid.surface);
        assert_eq!(light_solid.surface_control, light_solid.surface);
        assert!((dark_solid.hover_bg.a - 0.06).abs() < 1e-6);
        assert!((light_solid.hover_bg.a - 0.05).abs() < 1e-6);

        for use_dark in [true, false] {
            let mode = if use_dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            for backdrop in [BackdropMode::Mica, BackdropMode::Acrylic] {
                let p = ThemePalette::resolve(mode, !use_dark, backdrop);
                let stacked = p.window_surface().a + p.surface_elevated.a + p.surface_control.a;
                assert!(
                    stacked < 1.0,
                    "window + card + control alpha must stay below 1.0"
                );
                assert!(
                    p.surface_control.l > p.surface.l,
                    "control must be frosted, not a dark block"
                );
                if use_dark {
                    assert!(
                        (p.hover_bg.a - 0.14).abs() < 1e-6,
                        "dark translucent hover must be strengthened to 0.14"
                    );
                    assert!(
                        p.hover_bg.a > p.surface_control.a,
                        "hover must stay visible on frosted control"
                    );
                } else {
                    assert_eq!(p.hover_bg, light_solid.hover_bg);
                }
            }
        }
        assert_eq!(
            ThemePalette::dark()
                .with_backdrop(BackdropMode::Mica)
                .with_backdrop(BackdropMode::Solid)
                .hover_bg,
            dark_solid.hover_bg,
            "with_backdrop must be reversible back to Solid"
        );
    }

    #[test]
    fn test_theme_resolution_dark_light_system() {
        let dark = ThemePalette::resolve(ThemeMode::Dark, false, BackdropMode::Solid);
        assert!(dark.is_dark);
        assert!(dark.surface.l < 0.25);
        assert!(dark.text_primary.l > 0.75);

        let light = ThemePalette::resolve(ThemeMode::Light, true, BackdropMode::Solid);
        assert!(!light.is_dark);
        assert!(light.surface.l > 0.85);
        assert!(light.text_primary.l < 0.25);

        let sys_dark = ThemePalette::resolve(ThemeMode::System, true, BackdropMode::Solid);
        assert!(sys_dark.is_dark);
        assert_eq!(sys_dark.surface, dark.surface);

        let sys_light = ThemePalette::resolve(ThemeMode::System, false, BackdropMode::Solid);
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
