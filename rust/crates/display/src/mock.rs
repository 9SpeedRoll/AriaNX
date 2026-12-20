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
    closes: u32,
    font_users: usize,
    fonts_unavailable: bool,
    font_queries: usize,
    first_font: u32,
    touch_unavailable: bool,
    touch: Option<(u32, u32, u32)>,
    cancel: bool,
    #[cfg(feature = "borealis")]
    brls: Borealis,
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
#[cfg(not(feature = "borealis"))]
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
#[cfg(not(feature = "borealis"))]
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
#[cfg(not(feature = "borealis"))]
#[no_mangle]
extern "C" fn ad_present(_: *const u8, _: u32, _: u32) {}
#[no_mangle]
unsafe extern "C" fn ad_touch(x: *mut u32, y: *mut u32, finger: *mut u32) -> i32 {
    #[cfg(feature = "borealis")]
    if !NX.get().brls.touch_enabled {
        return -1;
    }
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
    #[cfg(feature = "borealis")]
    const OPEN_ERROR: Error = Error::Borealis;
    #[cfg(not(feature = "borealis"))]
    const OPEN_ERROR: Error = Error::Libnx(5);
    assert_eq!(Display::new().err(), Some(OPEN_ERROR));
    change(|s| s.fail = false);
    let mut ui = Display::new().unwrap();
    assert_eq!(Display::new().err(), Some(Error::InUse));
    assert_eq!(ui.mode(), Mode::Handheld);
    let mut page = Page::text("Artemis", "One\nTwo");
    let mut drew = false;
    ui.present_with(&page, 320, |frame| {
        assert_eq!(frame.mode(), Mode::Handheld);
        assert_eq!(&frame.rgba()[..4], &[255, 209, 226, 255]);
        frame.fill_rect([942, 8, 320, 74], [0; 4]);
        drew = true;
    })
    .unwrap();
    assert!(drew);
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
    assert_eq!(NX.get().closes, 1);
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
    assert_eq!(NX.get().closes, 3);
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
    drop(Display::new().unwrap());
    assert_eq!(NX.get().closes, 4);

    // Display is a process singleton. Keep all ownership and shutdown
    // checks on one test thread to avoid competing for the default window.
    #[cfg(feature = "borealis")]
    exercise_borealis();
    #[cfg(not(feature = "borealis"))]
    {
        let mut ui = Display::new().unwrap();
        assert_eq!(ui.tick(), Ok(()));
        drop(ui);
        assert_eq!(Display::shutdown(), Ok(()));
    }
}

#[cfg(feature = "borealis")]
#[derive(Clone, Copy, Default)]
struct Borealis {
    touch_enabled: bool,
    presented: usize,
    modal: bool,
    modal_set: bool,
    ticks: usize,
    shutdowns: usize,
    fail_modal: bool,
    fail_present: bool,
    fail_tick: bool,
}

#[cfg(feature = "borealis")]
mod native {
    use super::*;

    #[no_mangle]
    extern "C" fn ad_enable_touch() {
        change(|s| s.brls.touch_enabled = true);
    }

    #[no_mangle]
    extern "C" fn aria_brls_open() -> bool {
        if NX.get().fail || NX.get().open || NX.get().brls.shutdowns != 0 {
            return false;
        }
        change(|s| s.open = true);
        true
    }

    #[no_mangle]
    extern "C" fn aria_brls_close() {
        change(|s| {
            s.open = false;
            s.closes += 1;
            s.brls.modal = false;
            s.brls.modal_set = false;
            s.brls.touch_enabled = false;
        })
    }

    #[no_mangle]
    extern "C" fn aria_brls_shutdown() {
        change(|s| s.brls.shutdowns += 1)
    }

    #[no_mangle]
    unsafe extern "C" fn aria_brls_modal(message: *const c_char, cancel: *const c_char) -> bool {
        if !NX.get().open || NX.get().brls.fail_modal || message.is_null() != cancel.is_null() {
            return false;
        }
        if !message.is_null() {
            let message = CStr::from_ptr(message).to_bytes();
            let cancel = CStr::from_ptr(cancel).to_bytes();
            if !((message == b"pc.local\n\nEnter code\n\n0483"
                && cancel == "\u{e0e1}  Cancel".as_bytes())
                || (message == "pc.local\n\n確認中".as_bytes()
                    && cancel == "\u{e0e0}  キャンセル".as_bytes()))
            {
                return false;
            }
        }
        change(|s| {
            s.brls.modal_set = true;
            s.brls.modal = !message.is_null();
        });
        true
    }

    #[no_mangle]
    extern "C" fn aria_brls_present(rgba: *const u8, bytes: usize, w: u32, h: u32) -> bool {
        let state = NX.get();
        let (width, height) = if state.docked {
            (1920, 1080)
        } else {
            (1280, 720)
        };
        if !state.open
            || state.brls.fail_present
            || rgba.is_null()
            || !state.brls.modal_set
            || (w, h) != (width, height)
            || bytes != (width * height * 4) as usize
        {
            return false;
        }
        change(|s| {
            s.brls.presented += 1;
            s.brls.modal_set = false;
        });
        true
    }

    #[no_mangle]
    extern "C" fn aria_brls_tick() -> bool {
        if !NX.get().open || NX.get().brls.fail_tick {
            return false;
        }
        change(|s| s.brls.ticks += 1);
        true
    }

    #[no_mangle]
    extern "C" fn aria_brls_cancel_hit(x: u32, y: u32) -> bool {
        NX.get().brls.modal && (500..700).contains(&x) && (400..480).contains(&y)
    }
}

#[cfg(feature = "borealis")]
fn exercise_borealis() {
    let mut ui = Display::new().unwrap();
    assert_eq!(Display::shutdown(), Err(Error::InUse));
    let mut page = Page::text("Hosts", "pc.local");
    ui.present(&page).unwrap();
    let background = {
        let mut frame = crate::Frame::new(Mode::Handheld);
        crate::Renderer::default().draw(&mut frame, &page);
        frame
    };
    assert_eq!(ui.poll_touch(&mut page), None);
    change(|s| s.touch = Some((550, 431, 1)));
    assert_eq!(ui.poll_touch(&mut page), None);
    page.pairing = Some(crate::Pairing {
        host: "pc.local".into(),
        instruction: "Enter code".into(),
        pin: "0483".into(),
        cancel: "Cancel".into(),
        back: 'B',
    });
    ui.present_with(&page, 0, |frame| {
        assert!(
            frame.rgba() == background.rgba(),
            "PIN must remain native only"
        );
    })
    .unwrap();
    assert!(NX.get().brls.modal);
    assert_eq!(ui.poll_touch(&mut page), None);
    change(|s| s.touch = None);
    assert_eq!(ui.poll_touch(&mut page), None);
    let uploads = NX.get().brls.presented;
    ui.tick().unwrap();
    ui.tick().unwrap();
    assert_eq!(NX.get().brls.ticks, 2);
    assert_eq!(NX.get().brls.presented, uploads);

    for (start, end, expected) in [
        ((550, 430, 1), (552, 431, 1), Some(Action::Back)),
        ((510, 430, 1), (600, 430, 1), None),
        ((550, 430, 1), (550, 430, 2), None),
        ((100, 190, 1), (100, 190, 1), None),
        ((499, 430, 1), (501, 430, 1), None),
        ((501, 430, 1), (499, 430, 1), None),
    ] {
        change(|s| s.touch = Some(start));
        assert_eq!(ui.poll_touch(&mut page), None);
        change(|s| s.touch = Some(end));
        assert_eq!(ui.poll_touch(&mut page), None);
        change(|s| s.touch = None);
        assert_eq!(ui.poll_touch(&mut page), expected);
    }
    assert_eq!(ui.poll(&mut page, 1), None);
    assert_eq!(ui.poll(&mut page, 2), Some(Action::Back));
    let p = page.pairing.as_mut().unwrap();
    p.pin.clear();
    p.instruction = "確認中".into();
    p.cancel = "キャンセル".into();
    p.back = 'A';
    change(|s| s.docked = true);
    ui.present(&page).unwrap();
    assert!(NX.get().brls.modal);
    assert!(ui.present_frame(&crate::Frame::new(Mode::Docked)).unwrap());
    assert!(!NX.get().brls.modal);

    change(|s| s.brls.fail_modal = true);
    assert_eq!(ui.present(&page), Err(Error::Borealis));
    assert!(!NX.get().open);
    assert!(ui.needs_resize());
    change(|s| s.brls.fail_modal = false);
    ui.present(&page).unwrap();
    change(|s| s.brls.fail_present = true);
    assert_eq!(ui.present(&page), Err(Error::Borealis));
    assert!(!NX.get().open);
    change(|s| s.brls.fail_present = false);
    ui.present(&page).unwrap();
    change(|s| s.brls.fail_tick = true);
    assert_eq!(ui.tick(), Err(Error::Borealis));
    assert!(!NX.get().open);
    change(|s| s.brls.fail_tick = false);
    ui.present(&page).unwrap();
    page.pairing.as_mut().unwrap().cancel = "a\0b".into();
    assert_eq!(ui.present(&page), Err(Error::InvalidText));
    assert!(!NX.get().open);
    page.pairing.as_mut().unwrap().cancel = "é".repeat(64);
    assert_eq!(ui.present(&page), Err(Error::InvalidText));
    page.pairing.as_mut().unwrap().cancel = "Cancel".into();
    page.pairing.as_mut().unwrap().host = "a".repeat(1024);
    assert_eq!(ui.present(&page), Err(Error::InvalidText));
    page.pairing = None;
    ui.present(&page).unwrap();
    assert!(!NX.get().brls.modal);
    drop(ui);
    change(|s| s.wrong_thread = true);
    assert_eq!(Display::shutdown(), Err(Error::WrongThread));
    change(|s| s.wrong_thread = false);
    Display::shutdown().unwrap();
    Display::shutdown().unwrap();
    assert_eq!(NX.get().brls.shutdowns, 1);
    assert_eq!(Display::new().err(), Some(Error::Borealis));
}
