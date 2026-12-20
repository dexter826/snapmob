use gpui::{
    App, ClickEvent, FontWeight, IntoElement, Keystroke, Modifiers, ParentElement, Styled, Window,
    div, prelude::*, px,
};
use snapmob_core::{
    domain::{HotkeyChord, HotkeyKey, HotkeyModifier},
    ports::HotkeyBackendKind,
};
use snapmob_platform::select_backend;

use crate::ui::theme::ThemePalette;

/// Returns the default `Win+V` global shortcut chord.
#[must_use]
pub fn default_win_v_chord() -> HotkeyChord {
    snapmob_core::config::Config::default().hotkey
}

/// Formats a [`HotkeyChord`] into a readable Windows shortcut string (e.g., `"Win+V"`).
#[must_use]
pub fn format_hotkey_chord(chord: &HotkeyChord) -> String {
    let mut parts: Vec<&str> = chord
        .modifiers()
        .iter()
        .map(|modifier| match modifier {
            HotkeyModifier::Win => "Win",
            HotkeyModifier::Ctrl => "Ctrl",
            HotkeyModifier::Alt => "Alt",
            HotkeyModifier::Shift => "Shift",
        })
        .collect();
    parts.push(chord.key().as_str());
    parts.join("+")
}

/// Returns the user-visible backend badge label for a [`HotkeyBackendKind`].
#[must_use]
pub const fn hotkey_backend_label(backend: HotkeyBackendKind) -> &'static str {
    match backend {
        HotkeyBackendKind::LowLevelHook => "WH_KEYBOARD_LL",
        HotkeyBackendKind::RegisterHotKey => "RegisterHotKey",
    }
}

/// Maps a GPUI key name (e.g., `"v"`, `"f1"`, `"pageup"`) into a validated [`HotkeyKey`].
///
/// # Errors
/// Returns a user-facing English validation message if the key is unsupported.
pub fn map_gpui_key_to_hotkey_key(gpui_key: &str) -> Result<HotkeyKey, &'static str> {
    let canonical = match gpui_key.to_ascii_lowercase().as_str() {
        "control" | "ctrl" | "shift" | "alt" | "platform" | "super" | "win" | "meta" => {
            return Err("Press a non-modifier key together with a modifier");
        }
        "space" => "Space",
        "tab" => "Tab",
        "enter" | "return" => "Enter",
        "escape" => "Escape",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        other => {
            if let Some(rest) = other.strip_prefix('f')
                && matches!(rest.parse::<u8>(), Ok(1..=24))
            {
                let upper = format!("F{rest}");
                return HotkeyKey::parse(&upper).map_err(|_| "Unsupported key for global shortcut");
            }
            return HotkeyKey::parse(other).map_err(
                |_| "Unsupported key — use A-Z, 0-9, F1-F24, Space, Tab, Enter, or navigation keys",
            );
        }
    };

    HotkeyKey::parse(canonical).map_err(|_| "Unsupported key for global shortcut")
}

/// Converts a key name and GPUI [`Modifiers`] into a validated [`HotkeyChord`].
///
/// # Errors
/// Returns a user-facing English message if no modifier is held or the key is unsupported.
pub fn keystroke_to_hotkey_chord(
    key: &str,
    modifiers_state: Modifiers,
) -> Result<HotkeyChord, &'static str> {
    let mut modifiers = Vec::with_capacity(4);
    if modifiers_state.platform {
        modifiers.push(HotkeyModifier::Win);
    }
    if modifiers_state.control {
        modifiers.push(HotkeyModifier::Ctrl);
    }
    if modifiers_state.alt {
        modifiers.push(HotkeyModifier::Alt);
    }
    if modifiers_state.shift {
        modifiers.push(HotkeyModifier::Shift);
    }
    if modifiers.is_empty() {
        return Err("Include at least one modifier (Win, Ctrl, Alt, or Shift)");
    }
    let parsed_key = map_gpui_key_to_hotkey_key(key)?;
    HotkeyChord::new(modifiers, parsed_key)
        .map_err(|_| "Invalid shortcut combination — try another modifier and key")
}

/// Converts a GPUI [`Keystroke`] directly into a validated [`HotkeyChord`].
///
/// # Errors
/// Returns a user-facing English message if no modifier is held or the key is unsupported.
pub fn gpui_keystroke_to_chord(keystroke: &Keystroke) -> Result<HotkeyChord, &'static str> {
    keystroke_to_hotkey_chord(keystroke.key.as_str(), keystroke.modifiers)
}

#[must_use]
pub fn backend_for_chord(chord: &HotkeyChord) -> HotkeyBackendKind {
    select_backend(chord)
}

pub fn render_hotkey_recorder(
    chord: &HotkeyChord,
    active_backend: Option<HotkeyBackendKind>,
    is_recording: bool,
    error_message: Option<&str>,
    palette: &ThemePalette,
    on_toggle_record: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_reset_default: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let backend = active_backend.unwrap_or_else(|| backend_for_chord(chord));
    let is_default = *chord == default_win_v_chord();

    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(render_hotkey_badge_group(
                    chord,
                    backend,
                    is_recording,
                    palette,
                ))
                .child(render_hotkey_controls(
                    is_recording,
                    is_default,
                    palette,
                    on_toggle_record,
                    on_reset_default,
                )),
        )
        .when_some(error_message, |el, msg| {
            el.child(
                div()
                    .text_size(px(11.0))
                    .text_color(palette.danger)
                    .child(msg.to_owned()),
            )
        })
}

fn render_hotkey_badge_group(
    chord: &HotkeyChord,
    backend: HotkeyBackendKind,
    is_recording: bool,
    palette: &ThemePalette,
) -> impl IntoElement {
    let backend_color = match backend {
        HotkeyBackendKind::LowLevelHook => palette.warning,
        HotkeyBackendKind::RegisterHotKey => palette.accent,
    };
    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .bg(palette.keycap_bg)
                .border_1()
                .border_color(if is_recording {
                    palette.accent
                } else {
                    palette.border
                })
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child(format_hotkey_chord(chord)),
        )
        .child(
            div()
                .px(px(7.0))
                .py(px(3.0))
                .rounded(px(4.0))
                .bg(backend_color.opacity(0.16))
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(backend_color)
                .child(hotkey_backend_label(backend)),
        )
}

fn render_hotkey_controls(
    is_recording: bool,
    is_default: bool,
    palette: &ThemePalette,
    on_toggle_record: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_reset_default: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .id("hotkey-record-btn")
                .h(px(30.0))
                .px(px(12.0))
                .rounded(px(6.0))
                .bg(if is_recording {
                    palette.accent.opacity(0.22)
                } else {
                    palette.surface_subtle
                })
                .border_1()
                .border_color(if is_recording {
                    palette.accent
                } else {
                    palette.border
                })
                .cursor_pointer()
                .on_click(on_toggle_record)
                .flex()
                .items_center()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_recording {
                    palette.accent
                } else {
                    palette.text_primary
                })
                .child(if is_recording {
                    "Press shortcut... (Esc to cancel)"
                } else {
                    "Record Shortcut"
                }),
        )
        .child(
            div()
                .id("hotkey-reset-btn")
                .h(px(30.0))
                .px(px(10.0))
                .rounded(px(6.0))
                .bg(palette.surface_subtle)
                .border_1()
                .border_color(palette.border)
                .when(!is_default, |el| {
                    el.cursor_pointer().on_click(on_reset_default)
                })
                .flex()
                .items_center()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_default {
                    palette.text_muted
                } else {
                    palette.text_secondary
                })
                .child("Reset to Win+V"),
        )
}

#[cfg(test)]
mod tests {
    use gpui::Modifiers;
    use snapmob_core::{
        domain::{HotkeyKey, HotkeyModifier},
        ports::HotkeyBackendKind,
    };

    use super::{
        backend_for_chord, format_hotkey_chord, hotkey_backend_label, keystroke_to_hotkey_chord,
    };

    #[test]
    fn test_hotkey_recorder_maps_gpui_keystroke_to_chord_and_backend() {
        let win_mods = Modifiers {
            platform: true,
            ..Modifiers::default()
        };
        let win_v = keystroke_to_hotkey_chord("v", win_mods).expect("Win+V must map cleanly");
        assert_eq!(win_v.modifiers(), &[HotkeyModifier::Win]);
        assert_eq!(win_v.key(), &HotkeyKey::parse("V").expect("valid key"));
        assert_eq!(backend_for_chord(&win_v), HotkeyBackendKind::LowLevelHook);
        assert_eq!(format_hotkey_chord(&win_v), "Win+V");
        assert_eq!(
            hotkey_backend_label(backend_for_chord(&win_v)),
            "WH_KEYBOARD_LL"
        );

        let ctrl_shift_mods = Modifiers {
            control: true,
            shift: true,
            ..Modifiers::default()
        };
        let ctrl_shift_v =
            keystroke_to_hotkey_chord("v", ctrl_shift_mods).expect("Ctrl+Shift+V must map cleanly");
        assert_eq!(
            ctrl_shift_v.modifiers(),
            &[HotkeyModifier::Ctrl, HotkeyModifier::Shift]
        );
        assert_eq!(
            ctrl_shift_v.key(),
            &HotkeyKey::parse("V").expect("valid key")
        );
        assert_eq!(
            backend_for_chord(&ctrl_shift_v),
            HotkeyBackendKind::RegisterHotKey
        );
        assert_eq!(format_hotkey_chord(&ctrl_shift_v), "Ctrl+Shift+V");
        assert_eq!(
            hotkey_backend_label(backend_for_chord(&ctrl_shift_v)),
            "RegisterHotKey"
        );

        let ctrl_alt_mods = Modifiers {
            control: true,
            alt: true,
            ..Modifiers::default()
        };
        let f12 =
            keystroke_to_hotkey_chord("f12", ctrl_alt_mods).expect("Ctrl+Alt+F12 must map cleanly");
        assert_eq!(format_hotkey_chord(&f12), "Ctrl+Alt+F12");

        let bare = keystroke_to_hotkey_chord("v", Modifiers::default());
        assert!(bare.is_err(), "bare key without modifier must be rejected");
    }
}
