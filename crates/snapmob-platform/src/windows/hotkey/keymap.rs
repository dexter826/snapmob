use snapmob_core::{
    domain::{HotkeyChord, HotkeyKey, HotkeyModifier},
    ports::HotkeyBackendKind,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VIRTUAL_KEY,
    VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT, VK_LCONTROL,
    VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_NEXT, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT,
    VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SPACE, VK_TAB, VK_UP, VK_V,
};

use crate::windows::PlatformError;

#[derive(Clone, Copy)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "The four modifier requirements are independent."
)]
pub(super) struct RawKeyChord {
    pub(super) win: bool,
    pub(super) ctrl: bool,
    pub(super) alt: bool,
    pub(super) shift: bool,
    pub(super) vk: u32,
}

impl RawKeyChord {
    pub(super) const WIN_V: Self = Self {
        win: true,
        ctrl: false,
        alt: false,
        shift: false,
        vk: VK_V.0 as u32,
    };

    pub(super) fn try_from_chord(chord: &HotkeyChord) -> Result<Self, PlatformError> {
        let vk = hotkey_key_to_vk(chord.key())?;
        let mods = chord.modifiers();
        Ok(Self {
            win: mods.contains(&HotkeyModifier::Win),
            ctrl: mods.contains(&HotkeyModifier::Ctrl),
            alt: mods.contains(&HotkeyModifier::Alt),
            shift: mods.contains(&HotkeyModifier::Shift),
            vk: u32::from(vk.0),
        })
    }
}

#[derive(Clone, Copy)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "The four modifiers can be held independently."
)]
pub(super) struct ModifiersState {
    pub(super) win: bool,
    pub(super) ctrl: bool,
    pub(super) alt: bool,
    pub(super) shift: bool,
}

pub(super) const fn matches_raw_chord(vk: u32, held: ModifiersState, target: RawKeyChord) -> bool {
    vk == target.vk
        && held.win == target.win
        && held.ctrl == target.ctrl
        && held.alt == target.alt
        && held.shift == target.shift
}

pub(super) const MODIFIER_KEYS: [VIRTUAL_KEY; 8] = [
    VK_LWIN,
    VK_RWIN,
    VK_LCONTROL,
    VK_RCONTROL,
    VK_LMENU,
    VK_RMENU,
    VK_LSHIFT,
    VK_RSHIFT,
];

/// Selects the Win32 hotkey backend for `chord`:
/// - Uses `WH_KEYBOARD_LL` only when the `Win` modifier is present (required to intercept `Win+V`).
/// - Uses standard `RegisterHotKey` for all non-`Win` shortcuts.
#[must_use]
pub fn select_backend(chord: &HotkeyChord) -> HotkeyBackendKind {
    if chord.modifiers().contains(&HotkeyModifier::Win) {
        HotkeyBackendKind::LowLevelHook
    } else {
        HotkeyBackendKind::RegisterHotKey
    }
}

pub(crate) fn hotkey_key_to_vk(key: &HotkeyKey) -> Result<VIRTUAL_KEY, PlatformError> {
    let raw = key.as_str();
    if let [b @ (b'A'..=b'Z' | b'0'..=b'9')] = raw.as_bytes() {
        return Ok(VIRTUAL_KEY(u16::from(*b)));
    }
    if let Some(rest) = raw.strip_prefix('F') {
        if let Ok(num) = rest.parse::<u16>() {
            if (1..=24).contains(&num) {
                return Ok(VIRTUAL_KEY(VK_F1.0 + (num - 1)));
            }
        }
    }
    let vk = match raw {
        "Space" => VK_SPACE,
        "Tab" => VK_TAB,
        "Enter" => VK_RETURN,
        "Escape" => VK_ESCAPE,
        "Backspace" => VK_BACK,
        "Delete" => VK_DELETE,
        "Insert" => VK_INSERT,
        "Home" => VK_HOME,
        "End" => VK_END,
        "PageUp" => VK_PRIOR,
        "PageDown" => VK_NEXT,
        "Up" => VK_UP,
        "Down" => VK_DOWN,
        "Left" => VK_LEFT,
        "Right" => VK_RIGHT,
        _ => return Err(PlatformError::InvalidArgument("unsupported hotkey key")),
    };
    Ok(vk)
}

pub(crate) fn hotkey_modifiers_to_win32(modifiers: &[HotkeyModifier]) -> HOT_KEY_MODIFIERS {
    let mut flags = MOD_NOREPEAT;
    for modifier in modifiers {
        match modifier {
            HotkeyModifier::Win => flags |= MOD_WIN,
            HotkeyModifier::Ctrl => flags |= MOD_CONTROL,
            HotkeyModifier::Alt => flags |= MOD_ALT,
            HotkeyModifier::Shift => flags |= MOD_SHIFT,
        }
    }
    flags
}
