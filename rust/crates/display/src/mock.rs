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
extern "C" fn ad_font(_: u32, _: *mut u32) -> *const u8 {
    std::ptr::null()
}
#[no_mangle]
extern "C" fn ad_present(_: *const u8, _: u32, _: u32) {}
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
fn window_lifecycle_keyboard_and_touch() {
    change(|s| s.wrong_thread = true);
    assert_eq!(Display::new().err(), Some(Error::WrongThread));
    change(|s| {
        s.wrong_thread = false;
        s.fail = true
    });
    assert_eq!(Display::new().err(), Some(Error::Libnx(5)));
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
    assert_eq!(ui.present(&page), Err(Error::Libnx(5)));
    assert!(ui.needs_resize());
    assert!(!NX.get().open);
    change(|s| s.fail = false);
    ui.present(&page).unwrap();
    drop(ui);
    assert!(!NX.get().open);
    assert_eq!(NX.get().closes, 3);
    drop(Display::new().unwrap());
    assert_eq!(NX.get().closes, 4);
}
