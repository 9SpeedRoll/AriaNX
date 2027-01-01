//! Main-thread settings presentation. Keep raw pad input separate from touch:
//! translating A/B or Plus before capture would change the saved binding.
use super::*;
use crate::logging::Logging;
use crate::nav_repeat::Room;
use artemis_ui::Field;
#[path = "maintenance.rs"]
mod maintenance;
#[path = "sidebar.rs"]
mod sidebar;
#[cfg(feature = "switch-usb-probe")]
#[path = "usb_probe.rs"]
mod usb_probe;
use sidebar::{Destination, Sidebar};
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

#[cfg(all(feature = "switch-usb-probe", target_os = "horizon"))]
pub(crate) fn aria_link(ui: &mut Console, window: &mut Window) -> Result<bool> {
    // The root shortcut has no settings draft. Back returns straight to the browser.
    let library = ui.library_mut();
    match usb_probe::run(library, window, library.settings.global.theme) {
        usb_probe::Next::Stop => Ok(true),
        usb_probe::Next::Exit => Ok(false),
        usb_probe::Next::Connect => {
            ui.prepare_destination();
            ui.add_usb()?;
            Ok(true)
        }
    }
}

#[cfg(target_os = "horizon")]
pub(crate) fn run(
    ui: &mut Console,
    host: Option<usize>,
    window: &mut Window,
    mut handle: impl FnMut(Effect, &mut Library, &mut Window) -> Result<bool>,
    logging: Option<&mut Logging>,
) -> Result<bool> {
    let action = ui.take_profile_action().unwrap_or(ProfileAction::Pick);
    let settings_tab = ui.take_settings_tab();
    let key = host
        .map(|index| ui.profile_key(index).map(str::to_owned))
        .transpose()?;
    let mut sidebar = if host.is_none() && window.0.is_some() {
        Sidebar::new(ui)
    } else {
        Sidebar::default()
    };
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
    if host.is_some() {
        preferences.menu.lock_profiles(&library.profiles);
    }
    if !drive_with_sidebar(
        &mut preferences,
        library,
        window,
        logging,
        &mut handle,
        &mut sidebar,
    )? {
        return Ok(false);
    }
    if sidebar.destination.is_some() {
        ui.prepare_destination();
    }
    match sidebar.destination {
        Some(Destination::Browser(index)) => {
            crate::switch::update_network(ui);
            ui.return_to_browser_tab(index, sidebar.bottom)
        }
        Some(Destination::Benchmarks) => crate::switch::benchmarks(ui, window),
        Some(Destination::About) => crate::switch::about(ui, window),
        #[cfg(feature = "switch-usb-probe")]
        Some(Destination::Usb(link)) => {
            if !crate::usb::current(link, crate::usb::active()) {
                return Err("USB disconnected. Reopen the USB display link.".into());
            }
            ui.add_usb()?;
            Ok(true)
        }
        None => Ok(true),
    }
}

trait Surface: Applets {
    fn show_page(&mut self, page: &Page) -> bool;
    /// Set where a held direction may still move on the page just shown.
    fn limit(&mut self, _: Room) {}
    fn redraw_slider(&mut self, page: &Page) -> bool {
        self.show_page(page)
    }
    fn print_console(&self, text: &str) -> bool;
    fn needs_resize(&self) -> bool;
    fn held(&self) -> u64 {
        0
    }
    fn next(&mut self, page: &mut Page) -> Option<Action>;

    /// Keep long-running USB and sign-in pages open across a wake. A real
    /// Back on a later poll still cancels, and OS exit always wins.
    fn next_continuing(&mut self, page: &mut Page) -> Option<Action> {
        let before = crate::app_lifecycle::generation();
        let event = self.next(page);
        if before != crate::app_lifecycle::generation()
            && !matches!(event, Some(Action::Buttons(u64::MAX)))
        {
            None
        } else {
            event
        }
    }
}

#[cfg(target_os = "horizon")]
impl Surface for Window {
    fn show_page(&mut self, page: &Page) -> bool {
        self.show(page)
    }
    fn limit(&mut self, room: Room) {
        Window::limit(self, room);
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
    fn held(&self) -> u64 {
        unsafe extern "C" {
            fn artemis_settings_held() -> u64;
        }
        // SAFETY: the applet thread owns both the poll and its cached snapshot.
        unsafe { artemis_settings_held() }
    }
    fn next(&mut self, page: &mut Page) -> Option<Action> {
        match self.poll() {
            _ if self.resumed() => Some(Action::Back),
            0 => self.touch(page, None),
            keys => Some(Action::Buttons(keys)),
        }
    }
}

#[cfg(target_os = "horizon")]
impl Applets for Window {
    fn keyboard(&mut self, request: &KeyboardRequest) -> Result<Reply<String>> {
        let before = crate::app_lifecycle::generation();
        let reply = Native.keyboard(request)?;
        Ok(after_applet(before, reply))
    }
    fn capture(&mut self) -> Result<Reply<u64>> {
        let before = crate::app_lifecycle::generation();
        Ok(after_applet(before, Native.capture()?))
    }
    fn capture_prompt_themed(
        &mut self,
        request: &ButtonRequest,
        theme: artemis_settings::Theme,
    ) -> Result<Reply<u64>> {
        let start = std::time::Instant::now();
        Ok(countdown(
            self,
            request,
            theme,
            || start.elapsed(),
            native::capture,
        ))
    }
}

fn after_applet<T>(before: u64, reply: Reply<T>) -> Reply<T> {
    if crate::app_lifecycle::generation() != before && !matches!(reply, Reply::Exit) {
        Reply::Cancelled
    } else {
        reply
    }
}

// Use one four-second deadline so drawing each tick doesn't extend capture.
// A/B and Plus are valid bindings here. Exit always interrupts the capture.
fn countdown(
    screen: &mut impl Surface,
    request: &ButtonRequest,
    theme: artemis_settings::Theme,
    mut elapsed: impl FnMut() -> Duration,
    mut read: impl FnMut(u32) -> u64,
) -> Reply<u64> {
    let before = crate::app_lifecycle::generation();
    let mut mask = 0;
    for second in 0..4 {
        let deadline = Duration::from_secs(second + 1);
        if elapsed() >= deadline {
            continue;
        }
        let mut page = Page::rows(&request.title, [Row::new(clean(&request.prompt))]);
        page.theme = theme;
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
            if crate::app_lifecycle::generation() != before {
                return Reply::Cancelled;
            }
            mask |= keys & 0xffff;
        }
    }
    after_applet(before, Reply::Submitted(mask))
}

#[cfg(test)]
fn drive<S: Surface>(
    menu: &mut Preferences,
    library: &mut Library,
    screen: &mut S,
    logging: Option<&mut Logging>,
    handle: &mut impl FnMut(Effect, &mut Library, &mut S) -> Result<bool>,
) -> Result<bool> {
    drive_with_sidebar(
        menu,
        library,
        screen,
        logging,
        handle,
        &mut Sidebar::default(),
    )
}

#[derive(Default)]
struct SliderHold {
    key: u64,
    start: u64,
    next: u64,
}

impl SliderHold {
    fn poll(&mut self, edge: Option<Action>, held: u64, now: u64) -> Option<Action> {
        if let Some(action) = edge {
            self.key = match action {
                Action::Buttons(key) if key.count_ones() == 1 => key,
                _ => 0,
            };
            self.start = now;
            self.next = now + crate::slider::DELAY_MS;
            return edge;
        }
        if self.key == 0 || held != self.key {
            self.key = 0;
            return None;
        }
        if now < self.next {
            return None;
        }
        self.next = now + crate::slider::interval_ms(now - self.start);
        Some(Action::Buttons(self.key))
    }
}

fn drive_with_sidebar<S: Surface>(
    menu: &mut Preferences,
    library: &mut Library,
    screen: &mut S,
    mut logging: Option<&mut Logging>,
    handle: &mut impl FnMut(Effect, &mut Library, &mut S) -> Result<bool>,
    sidebar: &mut Sidebar,
) -> Result<bool> {
    let home = library.home().to_owned();
    // The browser owns the surface across Back, Save and applet errors.
    let mut page = sidebar.display(menu);
    let clock = std::time::Instant::now();
    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    let nx = crate::nbx::Availability::watch();
    let mut generation = crate::app_lifecycle::generation();
    let mut hold = SliderHold::default();
    loop {
        if !screen.show_page(&page) {
            // Text mode retains its original navigation. Do not leave a
            // hidden sidebar cursor consuming controller actions.
            sidebar.disable();
            if !screen.print_console(&menu.render()) {
                return Ok(false);
            }
        } else if menu.dialog.is_none() {
            screen.limit(Room::enabled(&page));
        }
        let outcome = loop {
            #[cfg(all(target_os = "horizon", feature = "switch-media"))]
            if menu.menu_mut().set_screen(crate::media::output_size()) {
                break Outcome::Stay;
            }
            #[cfg(all(target_os = "horizon", feature = "switch-media"))]
            if menu.menu_mut().set_external_nx(nx.ready()) {
                break Outcome::Stay;
            }
            if library.poll_mesh()? {
                menu.menu_mut().set_mesh_status(library.mesh.status());
                break Outcome::Stay;
            }
            if screen.needs_resize() {
                break Outcome::Stay;
            }
            let edge = screen.next(&mut page);
            if generation != crate::app_lifecycle::generation()
                && !matches!(edge, Some(Action::Buttons(u64::MAX)))
            {
                generation = crate::app_lifecycle::generation();
                hold = SliderHold::default();
                sidebar.destination = None;
                if menu.menu.confirming() {
                    menu.touch_with(Action::Back, library, &home, screen)?;
                }
                // Preserve the editor and its draft. Do not replay the
                // pre-suspend slider, captured button or confirmation.
                break Outcome::Stay;
            }
            let slider = page.tab_focus.is_none()
                && page.confirmation.is_none()
                && page.scroll_position().is_none()
                && menu.dialog.is_none()
                && page
                    .rows
                    .get(page.selected)
                    .is_some_and(|r| !r.disabled && r.percent.is_some());
            let action = if slider
                && match edge {
                    Some(Action::Buttons(keys)) => match physical_command(keys, library) {
                        Command::Left | Command::Right => true,
                        // A press that closed the number pad must not reopen it.
                        Command::Accept => !menu.menu.types_value(),
                        _ => false,
                    },
                    None => true,
                    _ => false,
                } {
                hold.poll(edge, screen.held(), clock.elapsed().as_millis() as u64)
            } else {
                hold = SliderHold::default();
                edge
            };
            if let Some(action) = action {
                let action = match action {
                    Action::Buttons(keys)
                        if keys != u64::MAX
                            && page.scroll_position().is_some()
                            && !matches!(
                                physical_command(keys, library),
                                Command::Back | Command::Save
                            ) =>
                    {
                        page.stop_scroll().unwrap_or(action)
                    }
                    _ => action,
                };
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
                let Some(action) = sidebar.route(action, &page, library) else {
                    #[cfg(feature = "switch-usb-probe")]
                    if std::mem::take(&mut sidebar.open_aria_link) {
                        // Reuse the developer action, including discard confirmation on Connect.
                        break Outcome::Effect(Effect::Action(Field::UsbProbe));
                    }
                    break Outcome::Stay;
                };
                let outcome = menu.touch_with(action, library, &home, screen)?;
                if matches!(outcome, Outcome::Stay) && !menu.menu.confirming() {
                    // A cancelled discard prompt cancels its destination too.
                    sidebar.destination = None;
                }
                if matches!(action, Action::Slide(..)) && matches!(outcome, Outcome::Stay) {
                    page = sidebar.display(menu);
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
            #[cfg(all(feature = "switch-usb-probe", target_os = "horizon"))]
            Outcome::Effect(Effect::Action(Field::UsbProbe)) => {
                match usb_probe::run(library, screen, menu.theme()) {
                    usb_probe::Next::Stop => (),
                    usb_probe::Next::Exit => return Ok(false),
                    usb_probe::Next::Connect => {
                        let link = crate::usb::active().ok_or("USB disconnected")?;
                        sidebar.destination = Some(Destination::Usb(link));
                        // Leave through the usual unsaved-settings confirmation.
                        match menu.touch_with(Action::Back, library, &home, screen)? {
                            Outcome::Exit => return Ok(false),
                            Outcome::Close => return Ok(true),
                            _ => (),
                        }
                    }
                }
            }
            Outcome::Effect(Effect::Action(field @ (Field::ClearLogs | Field::UploadLogs))) => {
                if !maintenance::open(menu, screen, field, logging.as_deref()) {
                    return Ok(false);
                }
            }
            #[cfg(feature = "switch-tailscale")]
            Outcome::Effect(Effect::Action(field @ (Field::TailscaleConnect | Field::Connect)))
                if library.mesh.capabilities().tailscale =>
            {
                if !tailscale::run(library, screen, field == Field::TailscaleConnect)? {
                    return Ok(false);
                }
                library.poll_mesh()?;
                menu.menu_mut().set_mesh_status(library.mesh.status());
            }
            Outcome::Effect(Effect::Disconnect) => {
                library.mesh_effect(&Effect::Disconnect)?;
                library.poll_mesh()?;
                menu.menu_mut().set_mesh_status(library.mesh.status());
            }
            Outcome::Effect(effect) => {
                if !handle(effect, library, screen)? {
                    return Ok(false);
                }
            }
            Outcome::Saved(effects) => {
                if let Some(logs) = logging.as_deref_mut() {
                    logs.sync(library);
                }
                // Settings were committed before Saved. A restart notice must
                // not suppress a later VPN selection in the same transaction.
                let stay_on_mesh = effects.iter().any(|action| {
                    matches!(
                        action,
                        Effect::Connect(4) | Effect::Action(Field::TailscaleConnect)
                    ) || (matches!(action, Effect::Disconnect)
                        && library.mesh.status().active_provider == Some(4))
                });
                let mut failure = None;
                for action in effects {
                    let result = match action {
                        #[cfg(feature = "switch-tailscale")]
                        Effect::Connect(4) if library.mesh.capabilities().tailscale => {
                            tailscale::run(library, screen, false)
                        }
                        #[cfg(feature = "switch-tailscale")]
                        Effect::Action(Field::TailscaleConnect)
                            if library.mesh.capabilities().tailscale =>
                        {
                            tailscale::run(library, screen, true)
                        }
                        Effect::Connect(_) | Effect::Disconnect | Effect::ReconnectNetBird => {
                            library.mesh_effect(&action).map(|_| true)
                        }
                        _ => handle(action, library, screen),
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
                if !stay_on_mesh || !menu.menu_mut().resume_mesh(library.mesh.status()) {
                    return Ok(true);
                }
                menu.saved_theme = library.settings.global.theme;
            }
        }
        page = sidebar.display(menu);
    }
}
