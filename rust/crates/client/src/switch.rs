//! Only the application thread drives libnx applets and owns the display.
use crate::{
    console::{Action, Console, B, PLUS},
    control::Result,
    hosts::Library,
    preferences::{Outcome, Preferences},
};
use artemis_display::{Display, Page};
use artemis_ui::Effect;
use std::ffi::{c_char, CStr, CString};
use std::path::Path;

const HOME: &str = "sdmc:/switch/Artemis-Switch";

extern "C" {
    fn artemis_suspend_console() -> bool;
    fn artemis_resume_console() -> bool;
    fn artemis_console_ready() -> bool;
    fn artemis_poll_input() -> u64;
    fn artemis_network(ip: *mut u8, mask: *mut u8) -> bool;
    fn artemis_open_web(url: *const c_char) -> bool;
    fn artemis_host_keyboard(
        title: *const c_char,
        initial: *const c_char,
        out: *mut c_char,
        capacity: usize,
    ) -> bool;
}

/// Exclusive use of the default window. Release before entering playback.
/// If graphics initialization fails the text browser remains usable.
struct Window(Option<Display>);

impl Window {
    fn open() -> Self {
        // SAFETY: only called on libnx's main thread with the console active.
        if unsafe { artemis_suspend_console() } {
            if let Ok(display) = Display::new() {
                return Self(Some(display));
            }
            unsafe { artemis_resume_console() };
        }
        Self(None)
    }

    fn close(&mut self) {
        if let Some(display) = self.0.take() {
            drop(display);
            // SAFETY: framebufferClose has released the default window.
            unsafe { artemis_resume_console() };
        }
    }

    fn show(&mut self, page: &Page) -> bool {
        if let Some(display) = &mut self.0 {
            display.cancel_touch();
            if display.present(page).is_ok() {
                return true;
            }
            self.close();
        }
        false
    }

    fn poll(&mut self) -> u64 {
        if self.0.is_some() {
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        poll()
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.close();
    }
}

fn poll() -> u64 {
    // SAFETY: libnx initialized the console and pad on this thread.
    unsafe { artemis_poll_input() }
}

fn keyboard(title: &str, initial: &str) -> Option<String> {
    let title = CString::new(title).ok()?;
    let initial = CString::new(initial).ok()?;
    let mut buf = [0u8; 1024];
    // SAFETY: native code borrows both strings and the output only during swkbdShow.
    if !unsafe {
        artemis_host_keyboard(
            title.as_ptr(),
            initial.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    } {
        return None;
    }
    CStr::from_bytes_until_nul(&buf)
        .ok()?
        .to_str()
        .ok()
        .map(String::from)
}

fn update_network(ui: &mut Console) {
    let mut ip = [0; 4];
    let mut mask = [0; 4];
    // SAFETY: nifm writes exactly two IPv4 addresses on success.
    if unsafe { artemis_network(ip.as_mut_ptr(), mask.as_mut_ptr()) } {
        ui.network(ip, mask);
    }
}

fn effect(effect: Effect) -> Result<()> {
    match effect {
        Effect::None | Effect::SwapAb(_) | Effect::SwapXy(_) | Effect::DebugView(_) => Ok(()),
        Effect::Restart => Err("Restart Artemis to apply the change".into()),
        Effect::Connect(_) | Effect::Disconnect | Effect::ReconnectNetBird => {
            Err("VPN provider unavailable in this build".into())
        }
        _ => Err("This action needs a platform adapter".into()),
    }
}

fn preferences(ui: &mut Console, host: Option<usize>) -> Result<bool> {
    let _shortcut = ui.take_profile_action();
    let mut menu = match host {
        Some(index) => Preferences::profiles(ui.library_mut(), index)?,
        None => Preferences::settings(ui.library_mut())?,
    };
    let mut redraw = true;
    loop {
        if redraw {
            print!("{}", menu.render());
            redraw = false;
        }
        let keys = poll();
        if keys == u64::MAX {
            return Ok(false);
        }
        if keys == 0 {
            continue;
        }
        let outcome = menu.input(keys, ui.library_mut(), Path::new(HOME))?;
        match outcome {
            Outcome::Stay => (),
            Outcome::Exit => return Ok(false),
            Outcome::Close => return Ok(true),
            Outcome::Effect(action) => effect(action)?,
            Outcome::Saved(effects) => {
                for action in effects {
                    effect(action)?;
                }
                return Ok(true);
            }
        }
        redraw = true;
    }
}

fn perform(ui: &mut Console, action: Action) -> Result<bool> {
    match action {
        Action::Keyboard { title, initial } => ui.text(keyboard(&title, &initial).as_deref())?,
        Action::Preferences { host } => return preferences(ui, host),
        Action::Web(url) => {
            let url = CString::new(url)?;
            // SAFETY: the URL is built from the authenticated host address.
            if !unsafe { artemis_open_web(url.as_ptr()) } {
                ui.error("Browser unavailable. Scan the QR code on another device.");
            }
        }
        #[cfg(feature = "switch-media")]
        Action::Launch {
            host,
            app,
            profile,
            encrypted,
            input_only,
        } => {
            use crate::media::End;
            let id = app.id;
            let uuid = if host.info().current_game == id {
                host.info().current_game_uuid.clone()
            } else {
                app.uuid.clone()
            };
            match crate::media::play(host, app, profile, encrypted, input_only) {
                Ok(End::Exit) => return Ok(false),
                Ok(End::Quit) => ui.quit_after_stream(id, uuid)?,
                Ok(End::Refresh) => ui.refresh()?,
                Err(e) => {
                    ui.refresh()?;
                    return Err(e);
                }
            }
        }
        #[cfg(not(feature = "switch-media"))]
        Action::Launch { .. } => return Err("This diagnostic build omits streaming".into()),
    }
    Ok(true)
}

#[no_mangle]
pub extern "C" fn artemis_main(_argc: i32, _argv: *const *const c_char) -> i32 {
    let status = run();
    // Late OS lookups must release their sockets before libnx socketExit.
    artemis_transport::shutdown_switch_transport();
    status
}

fn run() -> i32 {
    if artemis_migration::migrate("sdmc:/switch").is_err() {
        println!("Could not migrate old settings safely.\nB / +  Exit");
        while poll() & (PLUS | B) == 0 {}
        return 1;
    }
    let Ok(library) = Library::open(HOME) else {
        println!("Could not load Artemis settings or profiles.\nB / +  Exit");
        while poll() & (PLUS | B) == 0 {}
        return 1;
    };
    let mut ui = Console::new(library);
    update_network(&mut ui);
    let mut window = Window::open();
    let mut page = ui.page();
    let mut redraw = true;
    loop {
        if ui.poll() || redraw || window.0.as_ref().is_some_and(Display::needs_resize) {
            page = ui.page();
            if !window.show(&page) {
                // SAFETY: a failed framebuffer restore forbids all console I/O.
                if !unsafe { artemis_console_ready() } {
                    return 1;
                }
                print!("{}", ui.render());
            }
            redraw = false;
        }
        let keys = window.poll();
        if keys == u64::MAX {
            break;
        }
        let keys = ui.buttons(keys);
        let input = if keys == 0 {
            let Some(action) = window.0.as_mut().and_then(|d| d.poll_touch(&mut page)) else {
                continue;
            };
            update_network(&mut ui);
            ui.touch(action)
        } else if keys & 0xfff000 != 0
            && window.0.is_some()
            && page.layout == artemis_display::Layout::Grid
        {
            match page.buttons(keys) {
                Some(action) => ui.touch(action),
                None => Ok(true),
            }
        } else {
            if keys & (artemis_host_ui::keys::Y | artemis_host_ui::keys::L) != 0 {
                update_network(&mut ui);
            }
            ui.input(keys | ((keys >> 4 | keys >> 8) & 0xf000))
        };
        let result = input.and_then(|active| {
            if !active {
                return Ok(false);
            }
            match ui.take_action() {
                Some(action) => {
                    let transfer =
                        matches!(action, Action::Launch { .. } | Action::Preferences { .. });
                    if transfer {
                        window.close();
                        if !unsafe { artemis_console_ready() } {
                            return Ok(false);
                        }
                    }
                    let result = perform(&mut ui, action);
                    if transfer && !matches!(result, Ok(false)) {
                        window = Window::open();
                    }
                    result
                }
                None => Ok(true),
            }
        });
        match result {
            Ok(false) => break,
            Ok(true) => (),
            Err(err) => ui.error(&err.to_string()),
        }
        redraw = true;
    }
    0
}
