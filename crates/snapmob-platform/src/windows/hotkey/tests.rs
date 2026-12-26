use snapmob_core::{
    domain::{HotkeyChord, HotkeyKey, HotkeyModifier},
    ports::{HotkeyBackendKind, HotkeyManager},
};
use windows::Win32::UI::{
    Input::KeyboardAndMouse::{
        MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VIRTUAL_KEY, VK_C, VK_CONTROL, VK_L, VK_LCONTROL,
        VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_V,
    },
    WindowsAndMessaging::{KBDLLHOOKSTRUCT, KBDLLHOOKSTRUCT_FLAGS, LLKHF_EXTENDED, LLKHF_INJECTED},
};

use super::{
    PlatformError, WinHotkeyManager,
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
        assert_eq!(
            state.event_with(&win, true, |_| true),
            KeyDisposition::Forward
        );
        assert_eq!(
            state.event_with(&press, true, |_| true),
            KeyDisposition::Forward
        );
        assert_eq!(
            state.event_with(&v, true, |_| true),
            KeyDisposition::Forward
        );
        assert_eq!(
            state.event_with(&v, false, |_| true),
            KeyDisposition::Forward
        );
        assert_eq!(
            state.event_with(&release, false, |_| true),
            KeyDisposition::Forward
        );
        assert_eq!(
            state.event_with(&v, true, |vk| vk == VK_LWIN),
            KeyDisposition::Candidate
        );
    }
}

#[test]
fn injected_v_is_forwarded_and_a_consumed_physical_press_is_paired() {
    let plain = KBDLLHOOKSTRUCT_FLAGS(0);
    let win = key(VK_RWIN, 0, plain);
    let v = key(VK_V, 0, plain);
    let injected_v = key(VK_V, 0, LLKHF_INJECTED);
    let mut state = ShortcutState::default();
    assert_eq!(
        state.event_with(&win, true, |vk| vk == VK_RWIN),
        KeyDisposition::Forward
    );
    assert_eq!(
        state.event_with(&injected_v, true, |vk| vk == VK_RWIN),
        KeyDisposition::Forward
    );
    assert_eq!(
        state.event_with(&injected_v, false, |vk| vk == VK_RWIN),
        KeyDisposition::Forward
    );
    assert_eq!(
        state.event_with(&v, true, |vk| vk == VK_RWIN),
        KeyDisposition::Candidate
    );
    state.target_consumed = true;
    assert_eq!(
        state.event_with(&injected_v, false, |vk| vk == VK_RWIN),
        KeyDisposition::Forward
    );
    // Genuine auto-repeat while RWin is still held stays consumed.
    assert_eq!(
        state.event_with(&v, true, |vk| vk == VK_RWIN),
        KeyDisposition::Consume
    );
    // Releasing RWin before releasing V still consumes the paired V key-up.
    assert_eq!(
        state.event_with(&win, false, |_| false),
        KeyDisposition::Forward
    );
    assert_eq!(
        state.event_with(&v, false, |_| false),
        KeyDisposition::Consume
    );
    assert_eq!(
        state.event_with(&v, true, |_| false),
        KeyDisposition::Forward
    );
}

#[test]
fn stuck_lwin_after_win_l_reconciles_and_forwards_plain_v() {
    let plain = KBDLLHOOKSTRUCT_FLAGS(0);
    let lwin = key(VK_LWIN, 0, plain);
    let l = key(VK_L, 0, plain);
    let v = key(VK_V, 0, plain);
    let mut state = ShortcutState::default();

    // Simulate Win+L locking the session: LWin key-up is never delivered to WH_KEYBOARD_LL.
    assert_eq!(
        state.event_with(&lwin, true, |vk| vk == VK_LWIN),
        KeyDisposition::Forward
    );
    assert_eq!(
        state.event_with(&l, true, |vk| vk == VK_LWIN),
        KeyDisposition::Forward
    );

    // After unlock, OS reports LWin is no longer down; plain V must forward instead of firing Win+V.
    assert_eq!(
        state.event_with(&v, true, |_| false),
        KeyDisposition::Forward
    );
    assert_eq!(
        state.event_with(&v, false, |_| false),
        KeyDisposition::Forward
    );
}

#[test]
fn stuck_target_consumed_recovers_after_missed_keyup_while_preserving_autorepeat() {
    let plain = KBDLLHOOKSTRUCT_FLAGS(0);
    let lwin = key(VK_LWIN, 0, plain);
    let v = key(VK_V, 0, plain);
    let mut state = ShortcutState::default();

    assert_eq!(
        state.event_with(&lwin, true, |vk| vk == VK_LWIN),
        KeyDisposition::Forward
    );
    assert_eq!(
        state.event_with(&v, true, |vk| vk == VK_LWIN),
        KeyDisposition::Candidate
    );
    state.target_consumed = true;

    // Genuine auto-repeat while LWin is still physically held remains Consume.
    assert_eq!(
        state.event_with(&v, true, |vk| vk == VK_LWIN),
        KeyDisposition::Consume
    );

    // Simulate V key-up lost across UAC/elevated window, then LWin released (or its key-up lost).
    assert_eq!(
        state.event_with(&lwin, false, |_| false),
        KeyDisposition::Forward
    );
    // Next plain V press reconciles stuck target_down/target_consumed and forwards normally.
    assert_eq!(
        state.event_with(&v, true, |_| false),
        KeyDisposition::Forward
    );
    assert_eq!(
        state.event_with(&v, false, |_| false),
        KeyDisposition::Forward
    );

    // Also verify recovery when BOTH V key-up AND LWin key-up were lost simultaneously.
    assert_eq!(
        state.event_with(&lwin, true, |vk| vk == VK_LWIN),
        KeyDisposition::Forward
    );
    assert_eq!(
        state.event_with(&v, true, |vk| vk == VK_LWIN),
        KeyDisposition::Candidate
    );
    state.target_consumed = true;
    assert_eq!(
        state.event_with(&v, true, |_| false),
        KeyDisposition::Forward
    );
}

#[test]
fn stuck_unconsumed_target_down_recovers_on_next_chord_press() {
    let plain = KBDLLHOOKSTRUCT_FLAGS(0);
    let lwin = key(VK_LWIN, 0, plain);
    let v = key(VK_V, 0, plain);
    let mut state = ShortcutState::default();

    // Plain V down whose key-up is lost on an elevated window.
    assert_eq!(
        state.event_with(&v, true, |_| false),
        KeyDisposition::Forward
    );
    // Later user presses Win+V; oracle reports LWin down and V not previously down.
    assert_eq!(
        state.event_with(&lwin, true, |vk| vk == VK_LWIN),
        KeyDisposition::Forward
    );
    assert_eq!(
        state.event_with(&v, true, |vk| vk == VK_LWIN),
        KeyDisposition::Candidate
    );
}

#[test]
fn shortcut_state_update_target_switches_chord_and_clears_target_flags() {
    let plain = KBDLLHOOKSTRUCT_FLAGS(0);
    let lwin = key(VK_LWIN, 0, plain);
    let lshift = key(VK_LSHIFT, 0, plain);
    let v = key(VK_V, 0, plain);
    let c = key(VK_C, 0, plain);
    let mut state = ShortcutState::for_chord(RawKeyChord::WIN_V);

    assert_eq!(
        state.event_with(&lwin, true, |vk| vk == VK_LWIN),
        KeyDisposition::Forward
    );
    assert_eq!(
        state.event_with(&v, true, |vk| vk == VK_LWIN),
        KeyDisposition::Candidate
    );
    state.target_consumed = true;

    let win_shift_c = RawKeyChord {
        win: true,
        ctrl: false,
        alt: false,
        shift: true,
        vk: u32::from(VK_C.0),
    };
    state.update_target(win_shift_c);
    assert!(!state.target_consumed);

    // Old target key is now forwarded even while LWin is held.
    assert_eq!(
        state.event_with(&v, true, |vk| vk == VK_LWIN),
        KeyDisposition::Forward
    );
    // New target chord matches using preserved LWin + new LShift.
    assert_eq!(
        state.event_with(&lshift, true, |vk| vk == VK_LWIN || vk == VK_LSHIFT),
        KeyDisposition::Forward
    );
    assert_eq!(
        state.event_with(&c, true, |vk| vk == VK_LWIN || vk == VK_LSHIFT),
        KeyDisposition::Candidate
    );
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
    // Same-chord rebind is a clean no-op that preserves the active binding.
    let noop_backend = manager.rebind(&initial).expect("same-chord rebind no-op");
    assert_eq!(noop_backend, HotkeyBackendKind::RegisterHotKey);
    let new_backend = manager.rebind(&rebound).expect("rebind hotkey");
    assert_eq!(new_backend, HotkeyBackendKind::RegisterHotKey);
    assert_eq!(manager.active_backend(), HotkeyBackendKind::RegisterHotKey);
    assert!(manager.events().try_recv().is_err());
    drop(manager);
}

#[test]
fn test_hotkey_manager_atomic_rebind_preserves_previous_hotkey_on_conflict() {
    let chord_a = HotkeyChord::new(
        vec![
            HotkeyModifier::Ctrl,
            HotkeyModifier::Alt,
            HotkeyModifier::Shift,
        ],
        HotkeyKey::parse("F22").expect("F22"),
    )
    .expect("valid chord A");
    let chord_blocked = HotkeyChord::new(
        vec![
            HotkeyModifier::Ctrl,
            HotkeyModifier::Alt,
            HotkeyModifier::Shift,
        ],
        HotkeyKey::parse("F21").expect("F21"),
    )
    .expect("valid blocked chord");
    let chord_b = HotkeyChord::new(
        vec![
            HotkeyModifier::Ctrl,
            HotkeyModifier::Alt,
            HotkeyModifier::Shift,
        ],
        HotkeyKey::parse("F20").expect("F20"),
    )
    .expect("valid chord B");

    let blocker = WinHotkeyManager::start(&chord_blocked).expect("start blocker hotkey");
    let manager = WinHotkeyManager::start(&chord_a).expect("start primary hotkey");

    // Attempting to rebind onto an already-registered chord must fail without dropping chord_a.
    let err = manager
        .rebind(&chord_blocked)
        .expect_err("rebind onto conflicting chord must fail");
    assert!(matches!(err, PlatformError::HotkeyAlreadyRegistered));
    assert_eq!(manager.active_backend(), HotkeyBackendKind::RegisterHotKey);

    // Confirm chord_a is STILL actively held by `manager`.
    let still_held = WinHotkeyManager::start(&chord_a);
    assert!(matches!(
        still_held,
        Err(PlatformError::HotkeyAlreadyRegistered)
    ));

    // Rebinding to an available chord succeeds and releases chord_a cleanly afterwards.
    let backend = manager.rebind(&chord_b).expect("rebind to chord B");
    assert_eq!(backend, HotkeyBackendKind::RegisterHotKey);
    let reclaimed_a =
        WinHotkeyManager::start(&chord_a).expect("chord A is free after atomic rebind to chord B");
    drop(reclaimed_a);
    drop(manager);
    drop(blocker);
}

#[test]
fn test_hotkey_manager_low_level_hook_in_place_and_cross_backend_rebinds() {
    let win_f24 = HotkeyChord::new(
        vec![
            HotkeyModifier::Win,
            HotkeyModifier::Ctrl,
            HotkeyModifier::Alt,
            HotkeyModifier::Shift,
        ],
        HotkeyKey::parse("F24").expect("F24"),
    )
    .expect("valid Win chord");
    let win_f23 = HotkeyChord::new(
        vec![
            HotkeyModifier::Win,
            HotkeyModifier::Ctrl,
            HotkeyModifier::Alt,
            HotkeyModifier::Shift,
        ],
        HotkeyKey::parse("F23").expect("F23"),
    )
    .expect("valid Win chord 2");
    let rhk_f19 = HotkeyChord::new(
        vec![
            HotkeyModifier::Ctrl,
            HotkeyModifier::Alt,
            HotkeyModifier::Shift,
        ],
        HotkeyKey::parse("F19").expect("F19"),
    )
    .expect("valid RHK chord");

    let manager = WinHotkeyManager::start(&win_f24).expect("start LL hook manager");
    assert_eq!(manager.active_backend(), HotkeyBackendKind::LowLevelHook);

    // LowLevelHook -> LowLevelHook updates target chord in place without unhooking.
    assert_eq!(
        manager.rebind(&win_f23).expect("LL -> LL rebind"),
        HotkeyBackendKind::LowLevelHook
    );
    assert_eq!(manager.active_backend(), HotkeyBackendKind::LowLevelHook);
    assert_eq!(
        manager.rebind(&win_f23).expect("LL same-chord no-op"),
        HotkeyBackendKind::LowLevelHook
    );

    // LowLevelHook -> RegisterHotKey -> LowLevelHook cross-backend transitions.
    assert_eq!(
        manager.rebind(&rhk_f19).expect("LL -> RHK rebind"),
        HotkeyBackendKind::RegisterHotKey
    );
    assert_eq!(manager.active_backend(), HotkeyBackendKind::RegisterHotKey);
    assert_eq!(
        manager.rebind(&win_f24).expect("RHK -> LL rebind"),
        HotkeyBackendKind::LowLevelHook
    );
    assert_eq!(manager.active_backend(), HotkeyBackendKind::LowLevelHook);
    drop(manager);
}
