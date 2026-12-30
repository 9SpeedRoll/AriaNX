//! Link the Switch wrapper to a simulated libnx ABI on desktop tests.
use crate::{
    switch::{Display, Error},
    Action, Mode, Page,
};
use std::{
    cell::Cell,
    ffi::{c_char, CStr},
};

#[derive(Default, Clone, Copy)]
struct State {
    docked: bool,
    open: bool,
    wrong_thread: bool,
    fail: bool,
    dequeue_error: u32,
    closes: u32,
    presents: u32,
    font_users: usize,
    fonts_unavailable: bool,
    font_queries: usize,
    first_font: u32,
    touch_unavailable: bool,
    touch: Option<(u32, u32, u32)>,
    cancel: bool,
}
thread_local! {static NX:Cell<State>=Cell::default();}
fn change(f: impl FnOnce(&mut State)) {
    let mut state = NX.get();
    f(&mut state);
    NX.set(state);
}
#[no_mangle]
extern "C" fn ad_main_thread() -> bool {
    !NX.get().wrong_thread
}
#[no_mangle]
extern "C" fn ad_docked() -> bool {
    NX.get().docked
}
#[no_mangle]
extern "C" fn ad_open(w: u32, h: u32) -> u32 {
    if NX.get().fail {
        return 5;
    }
    if NX.get().open
        || (w, h)
            != if ad_docked() {
                (1920, 1080)
            } else {
                (1280, 720)
            }
    {
        return 6;
    }
    change(|s| s.open = true);
    0
}
#[no_mangle]
extern "C" fn ad_close() {
    change(|s| {
        s.closes += 1;
        s.open = false
    })
}
#[no_mangle]
extern "C" fn ad_fonts_open() -> bool {
    if NX.get().fonts_unavailable || !ad_main_thread() {
        return false;
    }
    change(|s| s.font_users += 1);
    true
}
#[no_mangle]
extern "C" fn ad_fonts_close() {
    change(|s| s.font_users -= 1);
}
#[no_mangle]
unsafe extern "C" fn ad_font(kind: u32, size: *mut u32) -> *const u8 {
    change(|s| {
        if s.font_queries == 0 {
            s.first_font = kind;
        }
        s.font_queries += 1;
    });
    if kind != 0 || NX.get().font_users == 0 {
        return std::ptr::null();
    }
    let font = include_bytes!("../../../../resources/font/switch_font.ttf");
    *size = font.len() as u32;
    font.as_ptr()
}
#[no_mangle]
extern "C" fn ad_present(_: *const u8, _: u32, _: u32) -> u32 {
    if NX.get().dequeue_error != 0 {
        return NX.get().dequeue_error;
    }
    change(|s| s.presents += 1);
    0
}
#[no_mangle]
unsafe extern "C" fn ad_touch(x: *mut u32, y: *mut u32, finger: *mut u32) -> i32 {
    if NX.get().touch_unavailable {
        return -1;
    }
    if let Some((a, b, id)) = NX.get().touch {
        *x = a;
        *y = b;
        *finger = id;
        1
    } else {
        0
    }
}
#[no_mangle]
unsafe extern "C" fn ad_keyboard(
    title: *const c_char,
    initial: *const c_char,
    _: u32,
    out: *mut u8,
    size: usize,
    accepted: *mut bool,
) -> u32 {
    if CStr::from_ptr(title).to_bytes() != "名前".as_bytes() {
        return 7;
    }
    let src = CStr::from_ptr(initial).to_bytes_with_nul();
    if size < src.len() {
        return 8;
    }
    out.copy_from_nonoverlapping(src.as_ptr(), src.len());
    *accepted = !NX.get().cancel;
    0
}

#[test]
fn unavailable_fonts_keep_icons_and_do_not_release_unowned_mappings() {
    change(|s| s.fonts_unavailable = true);
    let mut labels = crate::Labels::default();
    assert!(labels.supports(
        "É ñ Щ 猫 \u{e016} \u{e0e0} \u{e0e1} \u{e0e2} \u{e0e3} \u{e0e5} \u{e0e6} \u{e0e7}",
        23
    ));
    assert!(!labels.supports("한국어", 23));
    assert_eq!(NX.get().font_queries, 0);
    drop(labels);
    assert_eq!(NX.get().font_users, 0);
    change(|s| {
        s.fonts_unavailable = false;
        s.wrong_thread = true;
    });
    assert!(crate::switch::Fonts::open().is_none());
}

#[test]
fn missing_glyph_is_cached_even_if_shared_font_does_not_supply_it() {
    let mut labels = crate::Labels::default();
    assert!(!labels.supports("한", 24));
    let queries = NX.get().font_queries;
    assert_eq!(queries, 6);
    assert_eq!(NX.get().first_font, 4);
    assert!(!labels.supports("한", 24));
    assert_eq!(NX.get().font_queries, queries);
    assert!(!NX.get().open);
}

#[test]
fn window_lifecycle_keyboard_and_touch() {
    change(|s| s.wrong_thread = true);
    assert_eq!(Display::new().err(), Some(Error::WrongThread));
    change(|s| {
        s.wrong_thread = false;
        s.fail = true
    });
    const OPEN_ERROR: Error = Error::Libnx(5);
    assert_eq!(Display::new().err(), Some(OPEN_ERROR));
    change(|s| s.fail = false);
    let mut ui = Display::new().unwrap();
    assert_eq!(Display::new().err(), Some(Error::InUse));
    assert_eq!(ui.mode(), Mode::Handheld);
    #[cfg(feature = "stream-startup")]
    {
        let mut start = crate::StreamStart::new(crate::Theme::AriaDark, "Desktop", "Studio", None);
        let before = NX.get().presents;
        for ms in [0, 8, 99, 100, 121, 881] {
            ui.present_startup(&mut start, ms, false).unwrap();
        }
        assert_eq!(NX.get().presents - before, 3);
        ui.present_startup(&mut start, 882, true).unwrap();
        assert_eq!(NX.get().presents - before, 4);
        change(|s| s.docked = true);
        ui.present_startup(&mut start, 883, true).unwrap();
        assert_eq!(ui.mode(), Mode::Docked);
        assert_eq!(NX.get().presents - before, 5);
        change(|s| s.docked = false);
        ui.present_startup(&mut start, 884, true).unwrap();
        assert_eq!(ui.mode(), Mode::Handheld);
        assert_eq!(NX.get().closes, 2);
    }
    let initial_closes = NX.get().closes;
    let mut page = Page::text("Artemis", "One\nTwo");
    page.theme = crate::Theme::Pink;
    let mut drew = false;
    ui.present_with(&page, 320, |frame| {
        assert_eq!(frame.mode(), Mode::Handheld);
        assert_eq!(&frame.rgba()[..4], &[255, 209, 226, 255]);
        frame.fill_rect([942, 8, 320, 74], [0; 4]);
        drew = true;
    })
    .unwrap();
    assert!(drew);
    // The PIN and verification views are part of the submitted framebuffer.
    for pin in ["0472", ""] {
        page.pairing = Some(crate::Pairing {
            host: "Studio".into(),
            instruction: "Pair".into(),
            pin: pin.into(),
            cancel: "Cancel".into(),
            back: 'B',
        });
        ui.present_with(&page, 320, |frame| {
            assert_eq!(&frame.rgba()[..4], &[95, 77, 84, 255]);
        })
        .unwrap();
        assert_eq!(ui.poll(&mut page, 1), None);
        assert_eq!(ui.poll(&mut page, 2), Some(Action::Back));
    }
    page.pairing = None;
    assert_eq!(
        ui.present_with(&page, 320, |frame| {
            *frame = crate::Frame::new(Mode::Docked);
        }),
        Err(Error::FrameSizeChanged)
    );
    assert_eq!(ui.mode(), Mode::Handheld);
    change(|s| s.touch_unavailable = true);
    assert_eq!(ui.poll(&mut page, 0), None);
    assert_eq!(ui.poll(&mut page, 2), Some(Action::Back));
    assert!(NX.get().open);
    change(|s| s.touch_unavailable = false);
    assert_eq!(ui.poll(&mut page, 0), None);
    change(|s| s.touch = Some((100, 200, 8)));
    assert_eq!(ui.poll(&mut page, 0), None);
    change(|s| s.touch = None);
    assert_eq!(ui.poll(&mut page, 0), Some(Action::Activate(1)));
    // An applet interruption can occur between contact and release, even
    // without changing the page. Never confirm on a resumed touch.
    page.confirmation = Some(crate::Confirmation {
        message: "Remove host?".into(),
        cancel: "Cancel".into(),
        accept: "Remove".into(),
    });
    change(|s| s.touch = Some((700, 425, 3)));
    assert_eq!(ui.poll_touch(&mut page), None);
    ui.cancel_touch();
    assert_eq!(ui.poll_touch(&mut page), None);
    change(|s| s.touch = None);
    assert_eq!(ui.poll_touch(&mut page), None);
    change(|s| s.touch = Some((700, 425, 3)));
    assert_eq!(ui.poll_touch(&mut page), None);
    change(|s| s.touch = None);
    assert_eq!(ui.poll_touch(&mut page), Some(Action::Confirm));
    page.confirmation = None;
    change(|s| s.touch = Some((100, 150, 1)));
    ui.poll_touch(&mut page);
    change(|s| s.touch = Some((100, 150, 2)));
    ui.poll_touch(&mut page);
    change(|s| s.touch = None);
    assert_eq!(ui.poll_touch(&mut page), None);
    // A cover refresh replaces the Page while retaining the same drag.
    let rows = || Page::rows("Library", (0..30).map(|n| n.to_string()));
    let mut list = rows();
    change(|s| s.touch = Some((200, 500, 3)));
    assert_eq!(ui.poll_touch(&mut list), None);
    change(|s| s.touch = Some((200, 335, 3)));
    assert_eq!(ui.poll_touch(&mut list), None);
    let mut refreshed = rows();
    ui.restore_scroll(&mut refreshed);
    assert_eq!(refreshed.visible_rows(), 2..10);
    assert_eq!(ui.poll(&mut refreshed, 2), Some(Action::Back));
    assert_eq!(refreshed.visible_rows(), 0..7);
    change(|s| s.touch = None);
    assert_eq!(ui.poll_touch(&mut refreshed), None);
    assert_eq!(ui.keyboard("名前", "猫🐾", 3), Ok(Some("猫🐾".into())));
    assert_eq!(ui.keyboard("名前", "猫🐾", 2), Err(Error::InvalidText));
    assert_eq!(ui.keyboard("名前", "a\0b", 5), Err(Error::InvalidText));
    change(|s| {
        s.docked = true;
        s.cancel = true
    });
    assert_eq!(ui.keyboard("名前", "猫", 2), Ok(None));
    assert!(ui.needs_resize());
    let keyboard = crate::Frame::new(Mode::Handheld);
    assert_eq!(ui.present_frame(&keyboard), Ok(false));
    assert!(!ui.needs_resize());
    assert_eq!(ui.present_frame(&crate::Frame::new(Mode::Docked)), Ok(true));
    ui.present(&page).unwrap();
    assert_eq!(ui.mode(), Mode::Docked);
    assert_eq!(NX.get().closes - initial_closes, 1);
    change(|s| {
        s.docked = false;
        s.fail = true
    });
    assert_eq!(ui.present(&page), Err(OPEN_ERROR));
    assert!(ui.needs_resize());
    assert!(!NX.get().open);
    change(|s| s.fail = false);
    ui.present(&page).unwrap();
    drop(ui);
    assert!(!NX.get().open);
    assert_eq!(NX.get().closes - initial_closes, 3);
    assert_eq!(NX.get().font_users, 0);
    // Stream menu and keyboard must be able to reopen fonts without
    // acquiring a window. Dropping either cannot invalidate the other.
    let menu = crate::Renderer::default();
    let keyboard = crate::switch::Fonts::open().unwrap();
    assert_eq!(NX.get().font_users, 2);
    drop(menu);
    assert_eq!(NX.get().font_users, 1);
    assert!(keyboard.raster('A', 21).is_some());
    assert!(!NX.get().open);
    drop(keyboard);
    assert_eq!(NX.get().font_users, 0);
    // Reopening the browser after video can succeed but its first acquisition
    // can still fail. Propagate the error and let the owner release the window.
    let before = NX.get().presents;
    let mut browser = Display::new().unwrap();
    change(|s| s.dequeue_error = 9);
    assert_eq!(browser.present(&page), Err(Error::Libnx(9)));
    drop(browser);
    assert_eq!(NX.get().closes - initial_closes, 4);
    assert!(!NX.get().open);
    #[cfg(feature = "stream-startup")]
    {
        let mut ui = Display::new().unwrap();
        let mut start = crate::StreamStart::new(crate::Theme::AriaDark, "Desktop", "Studio", None);
        assert_eq!(
            ui.present_startup(&mut start, 0, false),
            Err(Error::Libnx(9))
        );
        drop(ui);
        assert!(!NX.get().open);
    }
    assert_eq!(NX.get().presents, before);
    change(|s| s.dequeue_error = 0);
    Display::new().unwrap().present(&page).unwrap();
    assert_eq!(NX.get().presents, before + 1);
}
