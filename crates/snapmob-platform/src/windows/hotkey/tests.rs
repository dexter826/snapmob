use snapmob_core::{
    domain::{HotkeyChord, HotkeyKey, HotkeyModifier},
    ports::{HotkeyBackendKind, HotkeyManager},
};
use windows::Win32::UI::{
    Input::KeyboardAndMouse::{
        MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LMENU,
        VK_LWIN, VK_MENU, VK_RCONTROL, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_V,
    },
    WindowsAndMessaging::{KBDLLHOOKSTRUCT, KBDLLHOOKSTRUCT_FLAGS, LLKHF_EXTENDED, LLKHF_INJECTED},
};

use super::{
    WinHotkeyManager,
    keymap::{
        ModifiersState, RawKeyChord, hotkey_key_to_vk, hotkey_modifiers_to_win32,
        matches_raw_chord, select_backend,
    },
    ll_hook::{KeyDisposition, ShortcutState},
};

fn key(vk: VIRTUAL_KEY, scan_code: u32, flags: KBDLLHOOKSTRUCT_FLAGS) -> KBDLLHOOKSTRUCT {
    KBDLLHOOKSTRUCT {
        vkCode: u32::from(vk.0),
        scanCode: scan_code,
        flags,
        ..Default::default()
    }
}

#[test]
fn injected_modifiers_block_the_exact_shortcut_until_released() {
    let plain = KBDLLHOOKSTRUCT_FLAGS(0);
    let win = key(VK_LWIN, 0, plain);
    let v = key(VK_V, 0, plain);
    for (press, release) in [
        (
            key(VK_LCONTROL, 0, LLKHF_INJECTED),
            key(VK_LCONTROL, 0, plain),
        ),
        (
            key(VK_CONTROL, 0, LLKHF_INJECTED | LLKHF_EXTENDED),
            key(VK_RCONTROL, 0, plain),
        ),
        (key(VK_MENU, 0, plain), key(VK_LMENU, 0, LLKHF_INJECTED)),
        (
            key(VK_SHIFT, 0x36, LLKHF_INJECTED),
            key(VK_RSHIFT, 0, plain),
        ),
    ] {
        let mut state = ShortcutState::default();
        assert_eq!(state.event(&win, true), KeyDisposition::Forward);
        assert_eq!(state.event(&press, true), KeyDisposition::Forward);
        assert_eq!(state.event(&v, true), KeyDisposition::Forward);
        assert_eq!(state.event(&v, false), KeyDisposition::Forward);
        assert_eq!(state.event(&release, false), KeyDisposition::Forward);
        assert_eq!(state.event(&v, true), KeyDisposition::Candidate);
    }
}

#[test]
fn injected_v_is_forwarded_and_a_consumed_physical_press_is_paired() {
    let plain = KBDLLHOOKSTRUCT_FLAGS(0);
    let win = key(VK_RWIN, 0, plain);
    let v = key(VK_V, 0, plain);
    let injected_v = key(VK_V, 0, LLKHF_INJECTED);
    let mut state = ShortcutState::default();
    assert_eq!(state.event(&win, true), KeyDisposition::Forward);
    assert_eq!(state.event(&injected_v, true), KeyDisposition::Forward);
    assert_eq!(state.event(&injected_v, false), KeyDisposition::Forward);
    assert_eq!(state.event(&v, true), KeyDisposition::Candidate);
    state.target_consumed = true;
    assert_eq!(state.event(&injected_v, false), KeyDisposition::Forward);
    assert_eq!(state.event(&win, false), KeyDisposition::Forward);
    assert_eq!(state.event(&v, true), KeyDisposition::Consume);
    assert_eq!(state.event(&v, false), KeyDisposition::Consume);
    assert_eq!(state.event(&v, true), KeyDisposition::Forward);
}

#[test]
fn test_win_v_chord_matches_only_exact_modifiers() {
    let held = ModifiersState {
        win: true,
        ctrl: false,
        alt: false,
        shift: false,
    };
    let target = RawKeyChord {
        win: true,
        ctrl: false,
        alt: false,
        shift: false,
        vk: 0x56,
    };
    assert!(matches_raw_chord(0x56, held, target));
    assert!(!matches_raw_chord(0x43, held, target));
    for different in [
        ModifiersState { win: false, ..held },
        ModifiersState { ctrl: true, ..held },
        ModifiersState { alt: true, ..held },
        ModifiersState {
            shift: true,
            ..held
        },
    ] {
        assert!(!matches_raw_chord(0x56, different, target));
    }
}

#[test]
fn test_backend_selection_uses_ll_hook_only_for_win_modifier() {
    let v = HotkeyKey::parse("V").expect("valid key");
    let win_v = HotkeyChord::new(vec![HotkeyModifier::Win], v.clone()).expect("valid chord");
    let alt_v = HotkeyChord::new(vec![HotkeyModifier::Alt], v.clone()).expect("valid chord");
    let ctrl_shift_v = HotkeyChord::new(vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift], v)
        .expect("valid chord");

    assert_eq!(select_backend(&win_v), HotkeyBackendKind::LowLevelHook);
    assert_eq!(select_backend(&alt_v), HotkeyBackendKind::RegisterHotKey);
    assert_eq!(
        select_backend(&ctrl_shift_v),
        HotkeyBackendKind::RegisterHotKey
    );
}

#[test]
fn test_hotkey_key_mapping_covers_letters_digits_fkeys_and_named_keys() {
    assert_eq!(
        hotkey_key_to_vk(&HotkeyKey::parse("V").expect("V")).expect("vk"),
        VK_V
    );
    assert_eq!(
        hotkey_key_to_vk(&HotkeyKey::parse("0").expect("0")).expect("vk"),
        VIRTUAL_KEY(0x30)
    );
    assert_eq!(
        hotkey_key_to_vk(&HotkeyKey::parse("F1").expect("F1")).expect("vk"),
        VIRTUAL_KEY(0x70)
    );
    assert_eq!(
        hotkey_key_to_vk(&HotkeyKey::parse("F24").expect("F24")).expect("vk"),
        VIRTUAL_KEY(0x87)
    );
    for name in [
        "Space",
        "Tab",
        "Enter",
        "Escape",
        "Backspace",
        "Delete",
        "Insert",
        "Home",
        "End",
        "PageUp",
        "PageDown",
        "Up",
        "Down",
        "Left",
        "Right",
    ] {
        let key = HotkeyKey::parse(name).expect("valid named key");
        assert!(hotkey_key_to_vk(&key).is_ok(), "key {name} must map");
    }
    assert_eq!(
        hotkey_modifiers_to_win32(&[HotkeyModifier::Ctrl, HotkeyModifier::Shift]),
        MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT
    );
}

#[test]
fn test_hotkey_manager_registers_rebinds_and_stops_cleanly() {
    let initial = HotkeyChord::new(
        vec![
            HotkeyModifier::Ctrl,
            HotkeyModifier::Alt,
            HotkeyModifier::Shift,
        ],
        HotkeyKey::parse("F24").expect("F24"),
    )
    .expect("valid chord");
    let rebound = HotkeyChord::new(
        vec![
            HotkeyModifier::Ctrl,
            HotkeyModifier::Alt,
            HotkeyModifier::Shift,
        ],
        HotkeyKey::parse("F23").expect("F23"),
    )
    .expect("valid chord");

    let manager = WinHotkeyManager::start(&initial).expect("start RegisterHotKey manager");
    assert_eq!(manager.active_backend(), HotkeyBackendKind::RegisterHotKey);
    let new_backend = manager.rebind(&rebound).expect("rebind hotkey");
    assert_eq!(new_backend, HotkeyBackendKind::RegisterHotKey);
    assert_eq!(manager.active_backend(), HotkeyBackendKind::RegisterHotKey);
    assert!(manager.events().try_recv().is_err());
    drop(manager);
}
