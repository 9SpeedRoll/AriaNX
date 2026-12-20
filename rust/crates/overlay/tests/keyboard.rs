use artemis_locale::{Action, Key, KEYBOARD_LOCALES};
use artemis_overlay::keyboard::Grid;

#[test]
fn every_layout_has_unique_touch_targets_for_each_visible_key() {
    for layout in 0..=3 {
        for locale in 0..KEYBOARD_LOCALES.len() {
            let grid = Grid::new(layout, locale as i32);
            for (row, caps) in grid.rows.iter().enumerate() {
                for (column, cap) in caps.iter().enumerate() {
                    let [x, y, w, h] = cap.rect;
                    assert!(x + w <= 1280 && y + h <= 720);
                    assert_eq!(grid.hit(x + w / 2, y + h / 2), Some((row, column)));
                    assert!(!grid.label(cap.button).is_empty());
                }
            }
            if layout == 1 {
                for key in Key::ALL {
                    assert!(
                        grid.rows
                            .iter()
                            .flatten()
                            .any(|cap| cap.button.action == Action::Key(key)),
                        "{key:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn locale_labels_preserve_host_codes_page_switch_and_iso_visibility() {
    let mut grid = Grid::new(3, 3);
    grid.keyboard.press(Key::Y);
    assert_eq!(grid.keyboard.label(Key::Y), "z");
    assert_eq!(grid.held().collect::<Vec<_>>(), [b'Y' as u16]);
    grid.keyboard.press(Key::Iso);
    grid.set_locale(0);
    assert!(!grid.keyboard.is_down(Key::Iso));
    assert!(grid
        .rows
        .iter()
        .flatten()
        .all(|cap| cap.button.action != Action::Key(Key::Iso)));
    let mut grid = Grid::new(2, 3);
    grid.keyboard.press(Key::AltGr);
    grid.keyboard.press(Key::RightCtrl);
    grid.switch_page();
    assert_eq!(grid.held().collect::<Vec<_>>(), [0xa3]);
    grid.move_focus(9, 0);
    grid.move_focus(0, 1);
    assert_eq!(grid.focus, (1, 8));
}

#[test]
fn changing_language_preserves_the_focused_physical_key_when_iso_moves() {
    let mut grid = Grid::new(3, 0);
    let row = 4;
    grid.focus = (row, 1);
    let key = Action::Key(Key::Z);
    assert_eq!(grid.button(grid.focus).action, key);
    grid.set_locale(3);
    assert_eq!(grid.focus, (row, 2));
    assert_eq!(grid.button(grid.focus).action, key);
    assert_eq!(grid.label(grid.button(grid.focus)), "y");
    grid.set_locale(0);
    assert_eq!(grid.focus, (row, 1));
    assert_eq!(grid.button(grid.focus).action, key);
    grid.set_locale(2);
    grid.focus = (row, 1);
    assert_eq!(grid.button(grid.focus).action, Action::Key(Key::Iso));
    grid.set_locale(0);
    assert_eq!(grid.button(grid.focus).action, key);
}

#[test]
fn renders_transparent_game_area_and_live_key_highlights_at_both_sizes() {
    for width in [1280, 1920] {
        let mut grid = Grid::new(1, 2);
        let mut rgba = vec![0; width * width * 9 / 16 * 4];
        assert!(grid.draw(&mut rgba, width, "A Key    B Back"));
        assert_eq!(rgba[3], 0);
        let [x, y, _, _] = grid.rows[0][1].rect;
        let index = ((x + 9) * width / 1280 + (y + 9) * width / 1280 * width) * 4;
        assert_eq!(&rgba[index..index + 4], &[255, 218, 233, 255]);
        grid.keyboard.press(Key::F1);
        assert!(grid.draw(&mut rgba, width, "A Key    B Back"));
        assert_eq!(&rgba[index..index + 4], &[241, 127, 173, 255]);
    }
}
