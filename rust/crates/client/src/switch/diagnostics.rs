//! Temporary display sweep UI. Owns only the picker and the second launch.
//! Default window ownership is independent of the selected test.
use super::{Console, Display, Logging, Result, Window, B};
use crate::{control::Connected, controls::sweep::Launch, desktop::Desktop, media::End};
use artemis_host::App;
use artemis_settings::Profile;

// Called only after media::play has returned and dropped the previous
// session. Keep polling the applet and allow B to cancel the second launch.
fn resume_wait(ui: &mut Console, next: Launch) -> std::result::Result<Window, bool> {
    use std::time::Instant;
    let mut window = Window::after_video().ok_or(false)?;
    let theme = ui.library_mut().settings.global.theme;
    let start = Instant::now();
    let mut previous = None;
    loop {
        let elapsed = start.elapsed();
        if previous != Some(elapsed.as_secs())
            || window.0.as_ref().is_some_and(Display::needs_resize)
        {
            let Some(mut page) = next.countdown(elapsed) else {
                return window.begin_video().then_some(window).ok_or(false);
            };
            page.theme = theme;
            if !window.show(&page) {
                return Err(false);
            }
            previous = Some(elapsed.as_secs());
        }
        let keys = window.poll();
        if keys == u64::MAX {
            return Err(false);
        }
        if window.resumed() || ui.buttons(keys) & B != 0 {
            return Err(true);
        }
    }
}

pub(super) fn choose(ui: &mut Console, window: &mut Window) -> std::result::Result<Launch, bool> {
    use artemis_display::Action as Input;
    let mut page = Launch::page();
    let settings = &ui.library_mut().settings;
    page.theme = settings.global.theme;
    page.footer_swaps = [settings.stream.swap_ui_ab, settings.stream.swap_ui_xy];
    let mut redraw = true;
    loop {
        if redraw || window.0.as_ref().is_some_and(Display::needs_resize) {
            if !window.show(&page) {
                // SAFETY: the window released the console on this thread.
                if !unsafe { super::artemis_console_ready() } {
                    return Err(false);
                }
                println!("\x1b[2J\x1b[H{}\n", page.title);
                for (i, row) in page.rows.iter().enumerate() {
                    println!(
                        "{} {}   {}",
                        if i == page.selected { ">" } else { " " },
                        row.label,
                        row.detail
                    );
                }
                println!("\n{}", page.footer);
            }
            redraw = false;
        }
        let keys = window.poll();
        if keys == u64::MAX {
            return Err(false);
        }
        if window.resumed() {
            return Err(true);
        }
        let action = if keys == 0 {
            window.touch(&mut page, None)
        } else {
            page.buttons(ui.buttons(keys))
        };
        match action {
            Some(Input::Back) => return Err(true),
            Some(Input::Activate(i)) if i < Launch::ITEMS.len() => return Ok(Launch::ITEMS[i]),
            Some(Input::Focus(i)) => {
                page.selected = i;
                redraw = true;
            }
            _ => (),
        }
    }
}

// Never quit or relaunch the host application. Revalidate the pinned
// host and running app on /resume, including its original identity.
pub(super) fn resume(
    ui: &mut Console,
    logging: Option<&Logging>,
    host: &Connected<Desktop>,
    app: &App,
    profile: Profile,
    encrypted: bool,
    next: Launch,
) -> Result<End> {
    let window = match resume_wait(ui, next) {
        Ok(window) => window,
        Err(true) => return Ok(End::Refresh),
        Err(false) => return Ok(End::Exit),
    };
    let running = host.after_stream_started(app)?;
    crate::media::play(
        ui,
        logging,
        &running,
        app,
        artemis_overlay::StreamPreferences::new(profile),
        encrypted,
        None,
        Some(window),
        #[cfg(feature = "switch-private-tests")]
        None,
        next,
    )
}
