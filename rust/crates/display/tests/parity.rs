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
fn separate_host_grids_clamp_columns_without_adding_clickable_padding() {
    let mut p = Page::rows("Favorites", (0..16).map(|i| i.to_string()));
    p.tabs.push("Favorites".into());
    for row in &mut p.rows {
        row.detail = "Same name".into();
    }
    p.favorites([0, 7, 0, 3, 6]);
    assert_eq!(p.visible_rows(), 0..7);
    p.selected = 4;
    assert_eq!(p.buttons(1 << 15), Some(Action::Focus(6)));
    assert_eq!(p.buttons(1 << 14), Some(Action::Focus(6)));
    assert_eq!(p.buttons(1 << 15), Some(Action::Focus(8)));
    assert_eq!(p.visible_rows(), 5..10);
    assert_eq!(p.hit_test(400, 115), None);
    assert_eq!(p.hit_test(400, 185), Some(Action::Activate(5)));
    assert_eq!(p.hit_test(910, 185), None);
    assert_eq!(p.hit_test(660, 435), Some(Action::Favorite(8)));
    let mut touch = Touch::default();
    touch.sample(&mut p, Some((400, 472)));
    touch.sample(&mut p, Some((400, 318)));
    assert_eq!(touch.sample(&mut p, None), Some(Action::Focus(11)));
    assert_eq!(p.visible_rows(), 7..15);
    assert_eq!(p.buttons(1 << 15), Some(Action::Focus(15)));
    assert_eq!(p.buttons(1 << 13), Some(Action::Focus(10)));
    assert_eq!(p.buttons(1 << 13), Some(Action::Focus(7)));
}

#[test]
fn profile_and_paging_bars_leave_five_full_columns_for_apps() {
    let mut p = Page::rows("Applications", (0..27).map(|i| i.to_string()));
    p.applications(true);
    assert_eq!(p.buttons(4), None);
    assert_eq!(p.buttons(1 << 15), Some(Action::Focus(1)));
    p.selected = 5;
    assert_eq!(p.buttons(1 << 13), Some(Action::Focus(0)));
    p.selected = 5;
    for i in [10, 15, 20, 25, 26] {
        assert_eq!(p.buttons(1 << 15), Some(Action::Focus(i)));
        assert!(p.visible_rows().contains(&i));
    }
    assert_eq!(p.visible_rows(), 21..27);
    assert_eq!(p.buttons(4), None);
    assert_eq!(p.hit_test(1200, 364), Some(Action::Activate(26)));
    assert_eq!(p.buttons(1 << 13), Some(Action::Focus(21)));
}

#[test]
fn swiping_past_the_visible_library_keeps_the_next_activation_target() {
    let mut p = Page::rows("Applications", (0..17).map(|i| i.to_string()));
    p.applications(true);
    let mut touch = Touch::default();
    let mut swipe = |p: &mut Page, from, to| {
        assert_eq!(touch.sample(p, Some((400, from))), None);
        assert_eq!(touch.sample(p, Some((400, to))), None);
        touch.sample(p, None)
    };
    assert_eq!(swipe(&mut p, 200, 300), None);
    assert_eq!(p.buttons(1), Some(Action::Activate(0)));
    assert_eq!(swipe(&mut p, 300, 200), Some(Action::Focus(11)));
    assert_eq!(swipe(&mut p, 200, 300), Some(Action::Focus(6)));

    // A short list can show every app and the pagination action at once.
    p.rows.truncate(5);
    p.selected = 2;
    p.applications(true);
    assert_eq!(swipe(&mut p, 300, 200), None);
    assert_eq!(p.buttons(1), Some(Action::Activate(2)));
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

#[test]
fn tracks_opt_in_without_changing_labels_progress_bars_or_disabled_rows() {
    let mut p = Page::rows("Editor", ["Bitrate", "Save"]);
    p.rows[0].percent = Some(75);
    assert_eq!(p.hit_test(640, 169), Some(Action::Activate(0)));
    p.slider_touch = true;
    assert_eq!(p.hit_test(640, 145), Some(Action::Activate(0)));
    assert_eq!(p.hit_test(640, 244), Some(Action::Activate(1)));
    assert_eq!(p.hit_test(66, 169), Some(Action::Slide(0, 0)));
    assert_eq!(p.hit_test(1214, 169), Some(Action::Slide(0, 1000)));
    let mut touch = Touch::default();
    assert_eq!(touch.sample(&mut p, Some((638, 168))), None);
    assert_eq!(touch.sample(&mut p, Some((640, 169))), None);
    assert_eq!(touch.sample(&mut p, None), Some(Action::Slide(0, 500)));
    p.tabs = vec!["Settings".into()];
    assert_eq!(p.hit_test(786, 169), Some(Action::Slide(0, 500)));
    p.rows[0].disabled = true;
    assert_eq!(p.hit_test(786, 169), None);
    p.rows[0].disabled = false;
    p.layout = Layout::Overlay;
    p.slider_touch = false;
    assert_eq!(p.hit_test(300, 169), Some(Action::Activate(0)));
}

#[test]
fn overlay_tracks_use_the_narrow_panel_and_keep_labels_separate() {
    let mut page = Page::rows("Quick Actions", ["Volume", "Touch screen"]);
    page.layout = Layout::Overlay;
    page.rows[0].percent = Some(50);
    page.slider_touch = true;
    assert_eq!(page.hit_test(291, 132), Some(Action::Activate(0)));
    assert_eq!(page.hit_test(72, 172), Some(Action::Slide(0, 0)));
    assert_eq!(page.hit_test(291, 172), Some(Action::Slide(0, 500)));
    assert_eq!(page.hit_test(510, 172), Some(Action::Slide(0, 1000)));
    assert_eq!(page.hit_test(291, 243), Some(Action::Activate(1)));
    assert_eq!(page.hit_test(640, 172), None);
    page.rows[0].disabled = true;
    assert_eq!(page.hit_test(291, 172), None);
}

#[test]
fn horizontal_drag_owns_one_slider_until_release_even_offscreen() {
    let mut p = Page::rows("Editor", ["Slider", "Slider 2", "Submit"]);
    p.slider_touch = true;
    p.rows[0].percent = Some(50);
    p.rows[1].percent = Some(50);
    let mut t = Touch::default();
    assert_eq!(t.sample(&mut p, Some((640, 169))), None);
    assert_eq!(
        t.sample(&mut p, Some((927, 168))),
        Some(Action::Slide(0, 750))
    );
    assert_eq!(t.sample(&mut p, Some((927, 244))), None);
    assert_eq!(
        t.sample(&mut p, Some((usize::MAX, usize::MAX))),
        Some(Action::Slide(0, 1000))
    );
    assert_eq!(t.sample(&mut p, Some((0, 244))), Some(Action::Slide(0, 0)));
    assert_eq!(
        t.sample(&mut p, Some((640, 322))),
        Some(Action::Slide(0, 500))
    );
    assert_eq!(t.sample(&mut p, None), None);
    assert_eq!(t.sample(&mut p, Some((640, 320))), None);
    assert_eq!(t.sample(&mut p, None), Some(Action::Activate(2)));
}

#[test]
fn vertical_swipe_and_cancelled_drag_never_change_a_track() {
    let mut p = Page::rows("Editor", (0..30).map(|n| n.to_string()));
    p.slider_touch = true;
    p.rows[4].percent = Some(10);
    let mut t = Touch::default();
    assert_eq!(t.sample(&mut p, Some((640, 469))), None);
    assert_eq!(t.sample(&mut p, Some((643, 428))), None);
    assert_eq!(t.sample(&mut p, Some((535, 419))), None);
    assert_eq!(t.sample(&mut p, Some((640, 169))), None);
    assert_eq!(t.sample(&mut p, None), Some(Action::Focus(10)));
    assert_eq!(t.sample(&mut p, Some((640, 169))), None);
    p.rows[4].disabled = true;
    assert_eq!(t.sample(&mut p, Some((786, 169))), None);
    p.rows[4].disabled = false;
    assert_eq!(t.sample(&mut p, Some((960, 169))), None);
    assert_eq!(t.sample(&mut p, None), None);
    assert_eq!(p.selected, 10);
}

fn pixel(f: &Frame, x: usize, y: usize) -> &[u8] {
    let offset = (y * f.mode().dimensions().0 + x) * 4;
    &f.rgba()[offset..offset + 4]
}

#[test]
fn only_editable_tracks_draw_a_thumb_at_the_touch_position() {
    let mut page = Page::rows("Editor", ["Bitrate"]);
    page.rows[0].percent = Some(50);
    let mut renderer = Renderer::default();
    for (mode, x, y) in [(Mode::Handheld, 640, 166), (Mode::Docked, 960, 249)] {
        let mut frame = Frame::new(mode);
        for (enabled, disabled, thumb) in [
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            page.slider_touch = enabled;
            page.rows[0].disabled = disabled;
            renderer.draw(&mut frame, &page);
            assert_eq!(pixel(&frame, x, y) == [0, 0, 0, 255], thumb);
        }
    }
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
