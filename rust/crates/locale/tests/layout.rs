use artemis_locale::*;
use Key::*;

#[test]
fn compact_and_number_pages_preserve_shared_sticky_state() {
    let mut kb = Keyboard::new(0, 5);
    let compact = kb.rows();
    assert_eq!(
        compact.iter().map(Vec::len).collect::<Vec<_>>(),
        [10, 9, 9, 6]
    );
    assert_eq!(compact[0][0].label(&kb), "q");
    assert_eq!(compact[3][0].label(&kb), "123");
    assert!(compact[2][0].toggle);
    kb.toggle(RightShift);
    assert!(kb.switch_page());
    let numbers = kb.rows();
    assert_eq!(
        numbers.iter().map(Vec::len).collect::<Vec<_>>(),
        [17, 12, 11, 6]
    );
    assert_eq!(numbers[3][0].label(&kb), "ABC");
    assert_eq!(numbers[1][1].label(&kb), "!");
    assert_eq!(numbers[3][5].action, Action::Key(AltGr));
    kb.toggle(AltGr);
    kb.switch_page();
    assert!(!kb.is_down(AltGr));
    assert_eq!(kb.label(Q), "Q");
}

#[test]
fn full_and_extended_have_distinct_iso_and_ansi_geometry() {
    let kb = Keyboard::new(1, 0);
    let full = kb.rows();
    assert_eq!(
        full.iter().map(Vec::len).collect::<Vec<_>>(),
        [18, 14, 14, 13, 13, 11]
    );
    assert_eq!(full[4][1].action, Action::Key(Iso));
    assert_eq!(full[0][0].height, 56.);
    assert_eq!(full[5][4].label(&kb), "Alt");
    let mut kb = Keyboard::new(3, 0);
    assert!(!kb.switch_page());
    let plus = kb.rows();
    assert_eq!(plus[4][1].action, Action::Key(Z));
    assert_eq!(plus[4][0].width, 220.);
    assert_eq!(plus[0][0].height, 48.);
    assert_eq!(plus[5][4].label(&kb), "AltGr");
    kb.set_locale(3);
    assert_eq!(kb.rows()[4][1].action, Action::Key(Iso));
    assert_eq!(vertical_focus(5, 11, 8), Some(4));
    assert_eq!(vertical_focus(15, 11, 8), Some(7));
    assert_eq!(vertical_focus(1, 1, 5), None);
}

#[test]
fn navigation_keys_send_matching_down_and_up_on_every_function_row() {
    for layout in [1, 2, 3] {
        let mut keyboard = Keyboard::new(layout, 0);
        let rows = keyboard.rows();
        for (key, code, label) in [
            (Home, 0x24, "Home"),
            (End, 0x23, "End"),
            (PageUp, 0x21, "PgUp"),
            (PageDown, 0x22, "PgDn"),
        ] {
            assert!(rows[0]
                .iter()
                .any(|b| b.action == Action::Key(key) && b.label(&keyboard) == label));
            let mut events = Vec::new();
            keyboard.press(key);
            keyboard.send_changes(|e| {
                events.push((e.code, e.down));
                true
            });
            keyboard.release(key);
            keyboard.send_changes(|e| {
                events.push((e.code, e.down));
                true
            });
            assert_eq!(events, [(code, true), (code, false)]);
        }
    }
}
