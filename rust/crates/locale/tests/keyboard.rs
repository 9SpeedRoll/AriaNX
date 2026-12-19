use artemis_locale::{Key, Keyboard, KEYBOARD_LOCALES};
use Key::*;

#[test]
fn korean_dubeolsik_uses_all_twenty_six_physical_keys() {
    let mut kb = Keyboard::new(1, 5);
    let order = [
        Q, W, E, R, T, Y, U, I, O, P, A, S, D, F, G, H, J, K, L, Z, X, C, V, B, N, M,
    ];
    assert_eq!(
        order.map(|key| kb.label(key)).concat(),
        "ㅂㅈㄷㄱㅅㅛㅕㅑㅐㅔㅁㄴㅇㄹㅎㅗㅓㅏㅣㅋㅌㅊㅍㅠㅜㅡ"
    );
    kb.press(RightShift);
    assert_eq!(
        order.map(|key| kb.label(key)).concat(),
        "ㅃㅉㄸㄲㅆㅛㅕㅑㅒㅖㅁㄴㅇㄹㅎㅗㅓㅏㅣㅋㅌㅊㅍㅠㅜㅡ"
    );
    assert_eq!(Q.code(), b'Q');
}

#[test]
fn locale_changes_labels_only_and_altgr_wins_over_shift() {
    let mut kb = Keyboard::new(3, 3);
    assert_eq!(kb.label(Y), "z");
    kb.press(LeftShift);
    kb.press(AltGr);
    assert_eq!(kb.label(Y), "Z");
    assert_eq!(kb.label(Q), "@");
    assert_eq!(kb.label(Iso), "|");
    assert_eq!(kb.label(AltGr), "AltGr");
    assert_eq!(kb.label(Minus), "\\");
    kb.set_locale(2);
    assert_eq!(kb.label(Q), "A");
    assert_eq!(kb.label(Digit0), "@");
    assert_eq!(Q.code(), 0x51);
    assert_eq!(Iso.code(), 0xe2);
    kb.set_locale(999);
    assert_eq!(kb.locale(), 0);
    assert_eq!(kb.label(Q), "Q");
    for index in 0..KEYBOARD_LOCALES.len() {
        kb.set_locale(index as i32);
        assert!(Key::ALL.iter().all(|k| !kb.label(*k).is_empty()));
    }
}

#[test]
fn release_order_and_retry() {
    let mut kb = Keyboard::new(1, 3);
    kb.press(Y);
    kb.press(LeftCtrl);
    let mut events = Vec::new();
    assert!(kb.send_changes(|e| {
        events.push((e.code, e.down));
        true
    }));
    assert_eq!(events, [(0xa2, true), (b'Y', true)]);
    kb.send_changes(|_| panic!("duplicate"));
    kb.release_all();
    assert!(!kb.send_changes(|e| {
        events.push((e.code, e.down));
        e.code != 0xa2
    }));
    assert_eq!(events[2..], [(b'Y', false), (0xa2, false)]);
    assert!(kb.send_changes(|e| {
        assert_eq!((e.code, e.down), (0xa2, false));
        true
    }));
    kb.send_changes(|_| panic!("duplicate"));
}

#[test]
fn failed_modifier_defers_new_chords_but_not_releases() {
    let mut kb = Keyboard::new(1, 0);
    kb.press(Z);
    assert!(kb.send_changes(|_| true));
    kb.release(Z);
    kb.press(LeftCtrl);
    kb.press(X);
    let mut events = Vec::new();
    assert!(!kb.send_changes(|e| {
        events.push((e.code, e.down));
        e.code != LeftCtrl.code()
    }));
    assert_eq!(events, [(LeftCtrl.code(), true), (b'Z', false)]);
    events.clear();
    assert!(kb.send_changes(|e| {
        events.push((e.code, e.down));
        true
    }));
    assert_eq!(events, [(LeftCtrl.code(), true), (b'X', true)]);

    kb.release_all();
    kb.press(A);
    events.clear();
    assert!(!kb.send_changes(|e| {
        events.push((e.code, e.down));
        e.code != LeftCtrl.code()
    }));
    assert_eq!(events, [(b'X', false), (LeftCtrl.code(), false)]);
    events.clear();
    assert!(kb.send_changes(|e| {
        events.push((e.code, e.down));
        true
    }));
    assert_eq!(events, [(LeftCtrl.code(), false), (b'A', true)]);
}

#[test]
fn switching_to_ansi_releases_only_the_hidden_iso_key() {
    let mut kb = Keyboard::new(3, 3);
    kb.press(Iso);
    kb.press(LeftShift);
    assert!(kb.send_changes(|_| true));
    kb.set_locale(2);
    kb.send_changes(|_| panic!("ISO key still visible"));
    kb.set_locale(0);
    assert!(!kb.is_down(Iso));
    assert!(kb.is_down(LeftShift));
    let mut events = Vec::new();
    assert!(kb.send_changes(|e| {
        events.push((e.code, e.down));
        true
    }));
    assert_eq!(events, [(Iso.code(), false)]);
    kb.send_changes(|_| panic!("duplicate key up"));
}
