//! Main-thread settings presentation. Keep raw pad input separate from touch:
//! translating A/B or Plus before capture would change the saved binding.
use super::*;
use crate::logging::Logging;
use artemis_ui::Field;
#[path = "maintenance.rs"]
mod maintenance;
#[cfg(feature = "switch-tailscale")]
#[path = "tailscale.rs"]
mod tailscale;
use std::time::Duration;

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;

#[cfg(target_os = "horizon")]
use crate::{
    console::Console,
    switch::{artemis_console_ready, Window},
};

#[cfg(target_os = "horizon")]
pub(crate) fn run(
    ui: &mut Console,
    host: Option<usize>,
    mut handle: impl FnMut(Effect, &mut Library) -> Result<bool>,
    logging: Option<&mut Logging>,
) -> Result<bool> {
    let action = ui.take_profile_action().unwrap_or(ProfileAction::Pick);
    let settings_tab = ui.take_settings_tab();
    let key = host
        .map(|index| ui.profile_key(index).map(str::to_owned))
        .transpose()?;
    let library = ui.library_mut();
    let mut preferences = match host.zip(key) {
        Some((index, key)) => Preferences::profiles_for_key(
            library,
            index,
            &key,
            action,
            Preferences::capabilities(library),
            &locale(),
        )?,
        None => {
            let mut settings = Preferences::settings(library)?;
            if let Some(index) = settings_tab {
                settings.menu_mut().select_tab(index);
            }
            settings
        }
    };
    drive(
        &mut preferences,
        library,
        &mut Window::open(),
        logging,
        &mut handle,
    )
}

trait Surface: Applets {
    fn show_page(&mut self, page: &Page) -> bool;
    fn redraw_slider(&mut self, page: &Page) -> bool {
        self.show_page(page)
    }
    fn print_console(&self, text: &str) -> bool;
    fn needs_resize(&self) -> bool;
    fn next(&mut self, page: &mut Page) -> Option<Action>;
    fn restore_console(&mut self) -> bool;
    fn reopen(&mut self);
}

#[cfg(target_os = "horizon")]
impl Surface for Window {
    fn show_page(&mut self, page: &Page) -> bool {
        self.show(page)
    }
    fn redraw_slider(&mut self, page: &Page) -> bool {
        // Window::show cancels outstanding touches on a page replacement.
        // This is the same form, so keep the finger captured through redraw.
        self.0
            .as_mut()
            .is_some_and(|display| display.present(page).is_ok())
    }
    fn print_console(&self, text: &str) -> bool {
        use std::io::Write as _;
        // SAFETY: queried on the main thread after show has failed or
        // switched to the console fallback. Never write to a detached console.
        if self.0.is_some() || !unsafe { artemis_console_ready() } {
            return false;
        }
        let mut out = std::io::stdout().lock();
        out.write_all(text.as_bytes())
            .and_then(|_| out.flush())
            .is_ok()
    }
    fn needs_resize(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(artemis_display::Display::needs_resize)
    }
    fn next(&mut self, page: &mut Page) -> Option<Action> {
        match self.poll() {
            0 => self.0.as_mut()?.poll_touch(page),
            keys => Some(Action::Buttons(keys)),
        }
    }
    fn restore_console(&mut self) -> bool {
        self.close();
        // SAFETY: close dropped Display, restoring libnx's default window.
        unsafe { artemis_console_ready() }
    }
    fn reopen(&mut self) {
        *self = Self::open()
    }
}

#[cfg(target_os = "horizon")]
impl Applets for Window {
    fn keyboard(&mut self, request: &KeyboardRequest) -> Result<Reply<String>> {
        Native.keyboard(request)
    }
    fn capture(&mut self) -> Result<Reply<u64>> {
        Native.capture()
    }
    fn capture_prompt(&mut self, request: &ButtonRequest) -> Result<Reply<u64>> {
        let start = std::time::Instant::now();
        Ok(countdown(
            self,
            request,
            || start.elapsed(),
            native::capture,
        ))
    }
}

// Use one four-second deadline so drawing each tick doesn't extend capture.
// A/B and Plus are valid bindings here. Exit always interrupts the capture.
fn countdown(
    screen: &mut impl Surface,
    request: &ButtonRequest,
    mut elapsed: impl FnMut() -> Duration,
    mut read: impl FnMut(u32) -> u64,
) -> Reply<u64> {
    let mut mask = 0;
    for second in 0..4 {
        let deadline = Duration::from_secs(second + 1);
        if elapsed() >= deadline {
            continue;
        }
        let mut page = Page::rows(&request.title, [Row::new(clean(&request.prompt))]);
        page.rows[0].detail = format!("{} s", 4 - second);
        page.footer = if mask == 0 {
            String::new()
        } else {
            names(&captured(mask))
        };
        if !screen.show_page(&page)
            && !screen.print_console(&format!("\x1b[2J\x1b[H{}\n", console_page(&page)))
        {
            return Reply::Exit;
        }
        let millis = deadline.saturating_sub(elapsed()).as_millis() as u32;
        if millis != 0 {
            let keys = read(millis);
            if keys == u64::MAX {
                return Reply::Exit;
            }
            mask |= keys & 0xffff;
        }
    }
    Reply::Submitted(mask)
}

fn drive(
    menu: &mut Preferences,
    library: &mut Library,
    screen: &mut impl Surface,
    mut logging: Option<&mut Logging>,
    handle: &mut impl FnMut(Effect, &mut Library) -> Result<bool>,
) -> Result<bool> {
    let home = library.home().to_owned();
    // Keep cleanup outside the fallible loop: failed keyboards, file I/O or
    // effect handlers must release the default window just like Back or Exit.
    let result = (|| {
        let mut page = menu.display();
        loop {
            if !screen.show_page(&page) && !screen.print_console(&menu.render()) {
                return Ok(false);
            }
            let outcome = loop {
                if library.poll_mesh()? {
                    menu.menu_mut().set_mesh_status(library.mesh.status());
                    break Outcome::Stay;
                }
                if screen.needs_resize() {
                    break Outcome::Stay;
                }
                if let Some(action) = screen.next(&mut page) {
                    #[cfg(feature = "switch-tls")]
                    if let (Some(Dialog::Reader(reader)), Some(logs)) =
                        (&mut menu.dialog, logging.as_deref())
                    {
                        if let Some(review) = reader.prepare(action, &menu.menu) {
                            if !maintenance::publish(menu, screen, review, |review| {
                                logs.publish_confirmed_job(review)
                            }) {
                                return Ok(false);
                            }
                            break Outcome::Stay;
                        }
                    }
                    let outcome = menu.touch_with(action, library, &home, screen)?;
                    if matches!(action, Action::Slide(..)) && matches!(outcome, Outcome::Stay) {
                        page = menu.display();
                        if screen.redraw_slider(&page) {
                            continue;
                        }
                    }
                    break outcome;
                }
            };
            match outcome {
                Outcome::Stay => (),
                Outcome::Exit => return Ok(false),
                Outcome::Close => return Ok(true),
                Outcome::Effect(Effect::Action(field @ (Field::ClearLogs | Field::UploadLogs))) => {
                    if !maintenance::open(menu, screen, field, logging.as_deref()) {
                        return Ok(false);
                    }
                }
                Outcome::Effect(effect) => {
                    if !screen.restore_console() {
                        return Ok(false);
                    }
                    if !handle(effect, library)? {
                        return Ok(false);
                    }
                    screen.reopen();
                }
                Outcome::Saved(effects) => {
                    if let Some(logs) = logging.as_deref_mut() {
                        logs.sync(library);
                    }
                    if !screen.restore_console() {
                        return Ok(false);
                    }
                    // Settings were committed before Saved. A restart notice must
                    // not suppress a later VPN selection in the same transaction.
                    let mut failure = None;
                    for action in effects {
                        let result = match action {
                            #[cfg(feature = "switch-tailscale")]
                            Effect::Connect(4) if library.mesh.capabilities().tailscale => {
                                screen.reopen();
                                let result = tailscale::run(library, screen);
                                if !screen.restore_console() {
                                    return Ok(false);
                                }
                                result
                            }
                            Effect::Connect(_) | Effect::Disconnect | Effect::ReconnectNetBird => {
                                library.mesh_effect(&action).map(|_| true)
                            }
                            _ => handle(action, library),
                        };
                        match result {
                            Ok(true) => (),
                            Ok(false) => return Ok(false),
                            Err(error) => {
                                failure.get_or_insert(error);
                            }
                        }
                    }
                    // Refresh the live WireGuard flag and preferred route even
                    // when edits did not require a new tunnel.
                    library.poll_mesh()?;
                    if let Some(error) = failure {
                        return Err(error);
                    }
                    return Ok(true);
                }
            }
            page = menu.display();
        }
    })();
    if screen.restore_console() {
        result
    } else {
        Ok(false)
    }
}
