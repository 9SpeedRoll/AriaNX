//! libnx owns console, controller and socket services until artemis_main returns.
use crate::{
    console::{Console, B, PLUS, X},
    hosts::Library,
};
use std::ffi::{c_char, CStr};

extern "C" {
    fn artemis_poll_input() -> u64;
    fn artemis_host_keyboard(out: *mut c_char, capacity: usize) -> bool;
}

fn poll() -> u64 {
    // SAFETY: libnx initialized the console and pad on this thread.
    unsafe { artemis_poll_input() }
}

#[no_mangle]
pub extern "C" fn artemis_main(_argc: i32, _argv: *const *const c_char) -> i32 {
    let status = run();
    // All UI jobs have now been cancelled and joined. Even late OS resolver
    // calls must release their sockets before main.c tears down libnx.
    artemis_transport::shutdown_switch_transport();
    status
}

fn run() -> i32 {
    if artemis_migration::migrate("sdmc:/switch").is_err() {
        println!("Could not migrate old settings safely.\nB / +  Exit");
        while poll() & (PLUS | B) == 0 {}
        return 1;
    }
    let Ok(library) = Library::open("sdmc:/switch/Artemis-Switch") else {
        println!("Could not load Artemis settings or profiles.\nB / +  Exit");
        while poll() & (PLUS | B) == 0 {}
        return 1;
    };
    let mut ui = Console::new(library);
    let mut redraw = true;
    loop {
        if ui.poll() || redraw {
            print!("{}", ui.render());
            redraw = false;
        }
        let keys = poll();
        if keys == 0 {
            continue;
        }
        if keys == u64::MAX || keys & PLUS != 0 {
            break;
        }
        if keys & X != 0 && ui.can_add() {
            let mut buf = [0u8; 1024];
            // SAFETY: the applet writes at most buf.len() bytes synchronously.
            if unsafe { artemis_host_keyboard(buf.as_mut_ptr().cast(), buf.len()) } {
                if let Ok(text) = CStr::from_bytes_until_nul(&buf) {
                    if let Err(e) = ui.add(&text.to_string_lossy()) {
                        ui.error(&e.to_string());
                    }
                }
            }
        } else {
            match ui.input(keys) {
                Ok(false) => break,
                Ok(true) => (),
                Err(err) => ui.error(&err.to_string()),
            }
        }
        redraw = true;
    }
    0
}
