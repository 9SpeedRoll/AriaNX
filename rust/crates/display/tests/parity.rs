use artemis_display::{
    Action, Art, Confirmation, Frame, Layout, Mode, Page, Pairing, Renderer, Row, Theme, Touch,
};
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
fn grid_focus_frames_the_cover_without_resizing_it() {
    let mut renderer = Renderer::default();
    let mut page = Page::rows("Applications", ["Desktop", "Steam"]);
    page.layout = Layout::Grid;
    let stripes = (0..256 * 256)
        .flat_map(|x| [x as u8, 50, 80, 255])
        .collect();
    page.rows[0].art = Art::rgba(256, 256, stripes);
    for mode in [Mode::Handheld, Mode::Docked] {
        let mut frame = Frame::new(mode);
        let scale = |v: usize| v * mode.dimensions().0 / 1280;
        let y = scale(200);
        page.selected = 1;
        renderer.draw(&mut frame, &page);
        let edge = pixel(&frame, scale(46), y).to_vec();
        let scanline = |f: &Frame| {
            (scale(48)..scale(332))
                .map(|x| pixel(f, x, y)[0])
                .collect::<Vec<_>>()
        };
        let before = scanline(&frame);
        page.selected = 0;
        renderer.draw(&mut frame, &page);
        assert_eq!(scanline(&frame), before);
        assert_ne!(pixel(&frame, scale(46), y), edge);
    }
}

#[test]
fn grid_navigation_favorites_and_tabs_use_real_indices() {
    let mut p = Page::rows("Host", (0..11).map(|i| i.to_string()));
    p.layout = Layout::Grid;
    p.tabs = vec!["Applications".into(), "Host settings".into()];
    assert_eq!(p.hit_test(369, 191), Some(Action::Tab(0)));
    assert_eq!(p.hit_test(370, 191), None);
    assert_eq!(p.hit_test(80, 192), Some(Action::Tab(1)));
    assert_eq!(p.hit_test(433, 192), None);
    assert_eq!(p.hit_test(434, 192), Some(Action::Activate(0)));
    assert_eq!(p.buttons(1 << 7), Some(Action::Tab(1)));
    assert_eq!(p.buttons(1 << 6), Some(Action::Tab(1)));
    assert_eq!(p.buttons(1 << 14), Some(Action::Focus(1)));
    assert_eq!(p.buttons(1 << 15), Some(Action::Focus(5)));
    assert_eq!(p.buttons(1 << 15), Some(Action::Focus(9)));
    assert_eq!(p.buttons(4), Some(Action::Favorite(9)));
    assert_eq!(p.buttons(8), Some(Action::Buttons(8)));
    assert_eq!(p.hit_test(730, 440), Some(Action::Activate(9)));
    assert_eq!(p.hit_test(794, 404), Some(Action::Favorite(9)));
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
    assert_eq!(p.hit_test(507, 115), None);
    assert_eq!(p.hit_test(507, 185), Some(Action::Activate(5)));
    assert_eq!(p.hit_test(910, 185), None);
    assert_eq!(p.hit_test(712, 436), Some(Action::Favorite(8)));
    let mut touch = Touch::default();
    touch.sample(&mut p, Some((507, 472)));
    touch.sample(&mut p, Some((507, 318)));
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

fn pairing(pin: &str) -> Pairing {
    Pairing {
        host: "Studio".into(),
        instruction: if pin.is_empty() {
            "Verifying host certificate..."
        } else {
            "Enter this PIN on the host."
        }
        .into(),
        pin: pin.into(),
        cancel: "Cancel".into(),
        back: 'B',
    }
}

#[test]
fn pairing_only_accepts_back_or_a_cancel_tap() {
    let mut page = Page::rows("Hosts", (0..20).map(|n| n.to_string()));
    page.tabs = vec!["Saved".into(), "Settings".into()];
    let mut touch = Touch::default();
    for (pin, y) in [("0472", 506), ("", 438)] {
        page.pairing = Some(pairing(pin));
        for keys in [1, 4, 8, 0x80, 1 << 15, 1 << 16, 1 << 10] {
            assert_eq!(page.buttons(keys), None);
        }
        assert_eq!(page.buttons(3), Some(Action::Back));
        for (x, y) in [(80, 125), (80, 680), (507, 120), (640, 360)] {
            assert_eq!(page.hit_test(x, y), None);
        }
        assert_eq!(touch.sample(&mut page, Some((640, y))), None);
        assert_eq!(touch.sample(&mut page, None), Some(Action::Back));
        touch.sample(&mut page, Some((640, y)));
        touch.sample(&mut page, Some((640, 120)));
        assert_eq!(touch.sample(&mut page, None), None);
        assert_eq!(page.selected, 0);
    }
}

#[test]
fn gestures_stay_cancelled_across_modal_transitions() {
    let mut page = Page::rows("Hosts", ["Studio"]);
    let mut t = Touch::default();
    t.sample(&mut page, Some((400, 130)));
    page.pairing = Some(pairing("0472"));
    t.sample(&mut page, Some((400, 130)));
    page.pairing = None;
    assert_eq!(t.sample(&mut page, None), None);

    // The two cancel bars overlap here. A release must belong to its original mode.
    page.pairing = Some(pairing("0472"));
    t.sample(&mut page, Some((400, 472)));
    page.pairing = Some(pairing(""));
    assert_eq!(t.sample(&mut page, None), None);
    t.sample(&mut page, Some((400, 440)));
    page.confirmation = Some(Confirmation {
        message: "Delete?".into(),
        cancel: "Back".into(),
        accept: "Delete".into(),
    });
    assert_eq!(page.buttons(1), None);
    page.pairing = None;
    assert_eq!(t.sample(&mut page, None), None);
    assert_eq!(page.buttons(1), Some(Action::Confirm));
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
    assert_eq!(p.hit_test(833, 169), Some(Action::Slide(0, 500)));
    p.rows[0].disabled = true;
    assert_eq!(p.hit_test(833, 169), None);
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
fn pairing_draws_four_digits_then_clears_them_and_uses_the_mapped_glyph() {
    let mut page = Page::rows("Hosts", ["Studio"]);
    page.theme = Theme::Pink;
    let mut renderer = Renderer::default();
    let mut labels = artemis_display::Labels::default();
    for mode in [Mode::Handheld, Mode::Docked] {
        let mut f = Frame::new(mode);
        let scale = |n: usize| n * mode.dimensions().0 / 1280;
        page.pairing = Some(pairing("0472"));
        renderer.draw(&mut f, &page);
        assert_eq!(pixel(&f, 0, 0), [95, 77, 84, 255]);
        for x in [430, 538, 646, 754] {
            assert!((scale(x)..scale(x + 96)).any(|i| pixel(&f, i, scale(377)) == [0, 0, 0, 255]));
        }
        for (back, glyph) in [('A', '\u{e0e0}'), ('B', '\u{e0e1}')] {
            page.pairing = Some(Pairing {
                back,
                ..pairing("")
            });
            renderer.draw(&mut f, &page);
            assert!(!f.rgba().as_chunks::<4>().0.contains(&[255; 4]));
            let mut expected = Frame::new(mode);
            expected.fill_rect([308, 412, 664, 52], [244, 152, 188, 255]);
            labels.centered(
                &mut expected,
                [308, 412, 664, 52],
                &format!("{glyph}  Cancel"),
                22,
                [0, 0, 0, 255],
            );
            for y in scale(412)..scale(464) {
                let row = y * mode.dimensions().0;
                let span = 4 * (row + scale(308))..4 * (row + scale(972));
                assert!(f.rgba()[span.clone()] == expected.rgba()[span]);
            }
        }
    }
}

#[test]
fn aria_pairing_digits_stay_visible_on_their_own_background() {
    let mut renderer = Renderer::default();
    let mut page = Page::rows("Hosts", ["Desktop"]);
    page.pairing = Some(pairing("0472"));
    for mode in [Mode::Handheld, Mode::Docked] {
        let mut frame = Frame::new(mode);
        let scale = |n: usize| n * mode.dimensions().0 / 1280;
        for (theme, ink, background) in [
            (Theme::AriaDark, [243, 242, 247, 255], [33, 34, 41, 255]),
            (Theme::AriaLight, [34, 31, 45, 255], [255; 4]),
        ] {
            page.theme = theme;
            renderer.draw(&mut frame, &page);
            for x in [430, 538, 646, 754] {
                let line = scale(377);
                assert_eq!(pixel(&frame, scale(x), line), background);
                assert!((scale(x)..scale(x + 96)).any(|i| pixel(&frame, i, line) == ink));
            }
        }
    }
}

#[test]
fn sidebar_focus_preserves_the_active_marker_and_suppresses_row_focus() {
    let mut page = Page::rows("Hosts", ["Studio"]);
    page.theme = Theme::Pink;
    page.tabs = vec!["Saved".into(), "Settings".into()];
    let mut renderer = Renderer::default();
    let mut f = Frame::new(Mode::Handheld);
    let black = [0, 0, 0, 255];
    for focus in [None, Some(0), Some(1), Some(99)] {
        page.tab_focus = focus;
        renderer.draw(&mut f, &page);
        assert_eq!(pixel(&f, 90, 157), black);
        assert_eq!(pixel(&f, 81, 157) == black, focus == Some(0));
        assert_eq!(pixel(&f, 81, 227) == black, focus == Some(1));
        assert_eq!(pixel(&f, 435, 144) == black, focus.is_none_or(|i| i >= 2));
    }
}

#[test]
fn rounded_focus_has_soft_edges_without_changing_touch_corners() {
    let mut renderer = Renderer::default();
    let mut page = Page::rows("Apps", ["Desktop"]);
    page.theme = Theme::Pink;
    for mode in [Mode::Handheld, Mode::Docked] {
        let mut f = Frame::new(mode);
        let scale = |n: usize| n * mode.dimensions().0 / 1280;
        for (layout, sidebar) in [
            (Layout::List, false),
            (Layout::Grid, false),
            (Layout::Grid, true),
        ] {
            page.layout = layout;
            page.tabs = if sidebar { vec!["Apps".into()] } else { vec![] };
            page.tab_focus = sidebar.then_some(0);
            renderer.draw(&mut f, &page);
            let (left, top, action) = if sidebar {
                (80, 122, Action::Tab(0))
            } else {
                (48, 110, Action::Activate(0))
            };
            assert_eq!(page.hit_test(left, top), Some(action));
            let x = scale(left);
            let y = scale(top);
            assert_eq!(pixel(&f, x, y), pixel(&f, x - 1, y));
            assert!((x..x + scale(16)).any(|i| (1..240).contains(&pixel(&f, i, y)[0])));
            assert_eq!(pixel(&f, x + scale(20), y), [0, 0, 0, 255]);
            assert_eq!(pixel(&f, x + scale(20), y + scale(6)), [255, 228, 238, 255]);
        }
    }
}

#[test]
fn swapped_browser_and_physical_settings_render_identical_dialog_actions() {
    let mut renderer = Renderer::default();
    for mode in [Mode::Handheld, Mode::Docked] {
        let mut page = Page::rows("Hosts", ["Studio"]);
        let mut browser = Frame::new(mode);
        page.footer_swaps = [true, false];
        page.confirmation = Some(Confirmation {
            message: "Supprimer ?".into(),
            cancel: "B  Annuler".into(),
            accept: "A  Supprimer".into(),
        });
        renderer.draw(&mut browser, &page);
        page.footer_swaps = [false; 2];
        page.footer = "A Annuler    B Supprimer".into();
        page.confirmation = Some(Confirmation {
            message: "Supprimer ?".into(),
            cancel: "Annuler".into(),
            accept: "Supprimer".into(),
        });
        let mut settings = Frame::new(mode);
        renderer.draw(&mut settings, &page);
        let (w, h) = mode.dimensions();
        let buttons = (409 * h / 720 * w * 4)..(477 * h / 720 * w * 4);
        assert!(browser.rgba()[buttons.clone()] == settings.rgba()[buttons]);
        assert_eq!(page.hit_test(330, 409), Some(Action::Back));
        assert_eq!(page.hit_test(652, 409), Some(Action::Confirm));
        page.pairing = Some(pairing("0472"));
        renderer.draw(&mut browser, &page);
        page.confirmation = None;
        renderer.draw(&mut settings, &page);
        assert!(browser.rgba() == settings.rgba());
    }
}

#[test]
fn only_editable_tracks_draw_a_thumb_at_the_touch_position() {
    let mut page = Page::rows("Editor", ["Bitrate"]);
    page.theme = Theme::Pink;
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
        assert_eq!(pixel(&f, 0, 0), [33, 34, 41, 255]);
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
    p.theme = Theme::Pink;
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
    assert_eq!(pixel(&f, 54, 116), [255, 209, 226, 255]);
    assert_eq!(pixel(&f, 70, 116), [0, 0, 0, 255]);
    assert_eq!(p.hit_test(54, 116), Some(Action::Activate(0)));
    assert_eq!(p.hit_test(70, 120), Some(Action::Activate(0)));
    assert_eq!(p.hit_test(1100, 300), None);
}

#[test]
fn header_icon_preserves_transparency_and_filters_edges_at_both_resolutions() {
    let mut renderer = Renderer::default();
    let mut page = Page::rows("Hosts", ["Desktop"]);
    // These offsets sit on partly covered edges of the mark.
    for (mode, x, y, side, edge_at, pink_edge, grey_edge) in [
        (
            Mode::Handheld,
            44,
            16,
            60,
            19,
            [184, 171, 241, 255],
            [184, 171, 241, 255],
        ),
        (
            Mode::Docked,
            66,
            24,
            90,
            40,
            [22, 23, 29, 255],
            [22, 23, 29, 255],
        ),
    ] {
        let mut f = Frame::new(mode);
        for (grey, background, edge) in [
            (false, [255, 209, 226, 255], pink_edge),
            (true, [235, 235, 235, 255], grey_edge),
        ] {
            page.theme = if grey {
                Theme::BorealisGrey
            } else {
                Theme::Pink
            };
            renderer.draw(&mut f, &page);
            assert_eq!(pixel(&f, x, y), background);
            assert_eq!(pixel(&f, x + side - 1, y + side - 1), background);
            assert_eq!(pixel(&f, x + edge_at, y + side / 2), edge);
        }
    }
}

#[test]
fn switching_themes_repaints_the_same_frame_without_moving_targets() {
    let mut renderer = Renderer::default();
    let mut f = Frame::new(Mode::Handheld);
    let mut page = Page::rows("Video", ["Resolution"]);
    let hit = page.hit_test(600, 150);
    assert!(hit.is_some());
    assert_eq!(page.theme, Theme::AriaDark);
    for (theme, color) in [
        (Theme::AriaDark, [33, 34, 41, 255]),
        (Theme::AriaLight, [248, 247, 252, 255]),
        (Theme::Pink, [255, 209, 226, 255]),
        (Theme::BorealisGrey, [235, 235, 235, 255]),
        (Theme::SwitchDark, [45, 45, 45, 255]),
        (Theme::AriaDark, [33, 34, 41, 255]),
    ] {
        page.theme = theme;
        renderer.draw(&mut f, &page);
        assert_eq!(pixel(&f, 900, 500), color);
        assert_eq!(page.hit_test(600, 150), hit);
    }
}

#[test]
fn buttons_sharing_a_row_have_their_own_targets_and_focus() {
    let mut p = Page::rows("Pan", ["Slider", "", "Reset"]);
    p.layout = Layout::Overlay;
    p.selected = 1;
    p.rows[1].buttons = ["-", "+", "x", "y"].map(Into::into).into();
    p.rows[1].button = 2;
    for (x, target) in [
        (54, Some(Action::RowButton(1, 0))),
        (165, Some(Action::RowButton(1, 0))),
        (170, None),
        (174, Some(Action::RowButton(1, 1))),
        (300, Some(Action::RowButton(1, 2))),
        (525, Some(Action::RowButton(1, 3))),
        (540, None),
    ] {
        assert_eq!(p.hit_test(x, 220), target, "{x}");
    }
    // Sliding off a button cancels it.
    let mut t = Touch::default();
    t.sample(&mut p, Some((168 - 4, 220)));
    t.sample(&mut p, Some((175, 220)));
    assert_eq!(t.sample(&mut p, None), None);
    t.sample(&mut p, Some((300, 220)));
    assert_eq!(t.sample(&mut p, None), Some(Action::RowButton(1, 2)));
    let mut draw = |button| {
        p.rows[1].button = button;
        let mut f = Frame::new(Mode::Handheld);
        Renderer::default().draw(&mut f, &p);
        [110, 230, 350, 470].map(|x| pixel(&f, x, 192).to_vec())
    };
    let (a, b) = (draw(2), draw(0));
    assert!(a[2] != a[0] && a[0] == a[1] && a[1] == a[3]);
    assert!(b[0] == a[2] && b[2] == a[0]);
    p.rows[1].disabled = true;
    assert_eq!(p.hit_test(300, 220), None);
}
