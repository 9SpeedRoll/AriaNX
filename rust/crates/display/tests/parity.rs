use artemis_display::{Action, Art, Confirmation, Frame, Layout, Mode, Page, Renderer, Row, Touch};
use qrcodegen::{QrCode, QrCodeEcc};

#[test]
fn list_focus_tracks_visible_rows_and_disabled_items() {
    let mut p = Page::text("Settings", "one\n> two\nthree\n4\n5\n6\n7\n8\n9");
    assert_eq!(p.buttons(1), Some(Action::Activate(1)));
    assert_eq!(p.buttons(1 << 17), Some(Action::Focus(0)));
    assert_eq!(p.buttons(1 << 15), Some(Action::Focus(1)));
    assert_eq!(p.buttons(1 << 14), Some(Action::Adjust(1, 1)));
    p.selected = usize::MAX;
    assert_eq!(p.hit_test(50, 110), Some(Action::Activate(2)));
    assert_eq!(p.hit_test(50, 560), Some(Action::Activate(8)));
    p.rows[8].disabled = true;
    assert_eq!(p.hit_test(50, 560), None);
    assert_eq!(p.buttons(1), None);
    assert_eq!(p.buttons(1 << 12), None);
    p.rows.clear();
    assert_eq!(p.selected(), None);
    assert_eq!(p.buttons(2), Some(Action::Back));
}

#[test]
fn grid_navigation_favorites_and_tabs_use_real_indices() {
    let mut p = Page::rows("Host", (0..11).map(|i| i.to_string()));
    p.layout = Layout::Grid;
    p.tabs = vec!["Applications".into(), "Host settings".into()];
    assert_eq!(p.hit_test(60, 180), Some(Action::Tab(1)));
    assert_eq!(p.buttons(1 << 7), Some(Action::Tab(1)));
    assert_eq!(p.buttons(1 << 6), Some(Action::Tab(1)));
    assert_eq!(p.buttons(1 << 14), Some(Action::Focus(1)));
    assert_eq!(p.buttons(1 << 15), Some(Action::Focus(5)));
    assert_eq!(p.buttons(1 << 15), Some(Action::Focus(9)));
    assert_eq!(p.buttons(4), Some(Action::Favorite(9)));
    assert_eq!(p.buttons(8), Some(Action::Buttons(8)));
    assert_eq!(p.hit_test(600, 440), Some(Action::Activate(9)));
    assert_eq!(p.hit_test(748, 404), Some(Action::Favorite(9)));
    assert_eq!(p.hit_test(1200, 440), None);
}

#[test]
fn gestures_cannot_click_through_dialog_or_swipe() {
    let mut p = Page::rows("Host", (0..30).map(|i| i.to_string()));
    let mut touch = Touch::default();
    assert_eq!(touch.sample(&mut p, Some((80, 570))), None);
    touch.sample(&mut p, Some((80, 270)));
    assert_eq!(touch.sample(&mut p, None), Some(Action::Focus(10)));
    touch.sample(&mut p, Some((80, 125)));
    p.confirmation = Some(Confirmation {
        message: "Delete?".into(),
        cancel: "B".into(),
        accept: "A".into(),
    });
    assert_eq!(touch.sample(&mut p, None), None);
    assert_eq!(p.hit_test(80, 125), None);
    assert_eq!(p.hit_test(350, 415), Some(Action::Back));
    assert_eq!(p.hit_test(660, 415), Some(Action::Confirm));
    assert_eq!(p.buttons(4), None);
    assert_eq!(p.buttons(3), Some(Action::Back));
    assert_eq!(p.buttons(1), Some(Action::Confirm));
}

fn pixel(f: &Frame, x: usize, y: usize) -> &[u8] {
    let offset = (y * f.mode().dimensions().0 + x) * 4;
    &f.rgba()[offset..offset + 4]
}

#[test]
fn qr_matches_every_module_and_quiet_zone_at_both_resolutions() {
    let mut p = Page::text("Host", "Web configuration");
    let url = "https://example.invalid:47990/";
    assert!(p.set_qr(Some(url)));
    let code = QrCode::encode_text(url, QrCodeEcc::Medium).unwrap();
    let mut renderer = Renderer::default();
    for (mode, w, h) in [(Mode::Handheld, 1280, 720), (Mode::Docked, 1920, 1080)] {
        let mut f = Frame::new(mode);
        renderer.draw(&mut f, &p);
        assert_eq!(f.rgba().len(), 4 * w * h);
        assert_eq!(pixel(&f, 0, 0), [255, 209, 226, 255]);
        let scale = |n| n * w / 1280;
        let n = code.size() as usize;
        let pitch = scale(368) / (n + 8);
        let margin = (scale(368) - n * pitch) / 2;
        assert!(margin >= pitch * 4);
        for y in 0..n + 8 {
            for x in 0..n + 8 {
                let expected = if code.get_module(x as i32 - 4, y as i32 - 4) {
                    [0, 0, 0, 255]
                } else {
                    [255; 4]
                };
                assert_eq!(
                    pixel(
                        &f,
                        scale(860) + margin + x * pitch - 4 * pitch,
                        scale(184) + margin + y * pitch - 4 * pitch
                    ),
                    expected
                );
            }
        }
    }
    assert!(!p.set_qr(Some(&"a".repeat(1025))));
    assert_eq!(p.hit_test(900, 120), Some(Action::Activate(0)));
}

#[test]
fn glyphs_badges_host_art_and_video_overlay_are_drawn() {
    let mut renderer = Renderer::default();
    let mut f = Frame::new(Mode::Handheld);
    let mut p = Page::text("Host", "猫");
    renderer.draw(&mut f, &p);
    let before = f.rgba().to_vec();
    p.rows[0] = Row::new("?");
    renderer.draw(&mut f, &p);
    assert!(before != f.rgba());
    assert!(Art::png(b"bad").is_none());
    assert!(Art::rgba(usize::MAX, 2, vec![]).is_none());
    p.layout = Layout::Grid;
    p.rows[0].art = Art::rgba(1, 1, vec![5, 7, 9, 255]);
    renderer.draw(&mut f, &p);
    assert_eq!(pixel(&f, 190, 200), [5, 7, 9, 255]);
    let before = f.rgba().to_vec();
    p.rows[0].favorite = true;
    renderer.draw(&mut f, &p);
    assert!(before != f.rgba());
    p.layout = Layout::Overlay;
    f.rgba_mut().fill(255);
    renderer.draw(&mut f, &p);
    assert_eq!(pixel(&f, 1100, 300), [95, 95, 95, 255]);
    assert_eq!(pixel(&f, 54, 116), [0, 0, 0, 255]);
    assert_eq!(p.hit_test(70, 120), Some(Action::Activate(0)));
    assert_eq!(p.hit_test(1100, 300), None);
}
