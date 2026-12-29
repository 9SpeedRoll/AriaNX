//! Only the application thread drives libnx applets and owns the display.
use crate::{
    console::{Action, Console, B, PLUS},
    control::Result,
    debug_view::{DebugView, Event},
    hosts::Library,
    logging::Logging,
    nav_repeat::{Repeat, Room},
};
use artemis_display::{Display, Page};
use artemis_ui::Effect;
use std::ffi::{c_char, CStr, CString};

const HOME: &str = "sdmc:/switch/AriaNX";

extern "C" {
    fn artemis_user_exit();
    fn artemis_suspend_console() -> bool;
    fn artemis_window_available() -> bool;
    #[cfg(feature = "switch-media")]
    fn artemis_begin_handoff();
    #[cfg(feature = "switch-media")]
    fn artemis_end_handoff();
    fn artemis_resume_console() -> bool;
    pub(crate) fn artemis_console_ready() -> bool;
    fn artemis_poll_input() -> u64;
    fn artemis_poll_browser(cancel_touch: *mut bool) -> u64;
    fn artemis_settings_held() -> u64;
    fn artemis_browser_network(ip: *mut u8, mask: *mut u8, gateway: *mut u8, uuid: *mut u8)
        -> bool;
    fn artemis_open_web(url: *const c_char) -> bool;
    fn artemis_host_keyboard(
        title: *const c_char,
        initial: *const c_char,
        out: *mut c_char,
        capacity: usize,
    ) -> bool;
    fn ar_video_set_trace(enabled: bool);
}

/// Exclusive use of the default window. Release before opening the video renderer.
/// If graphics initialization fails the text browser remains usable.
#[derive(Default)]
pub(crate) struct Window(pub(crate) Option<Display>, Hold);

/// Held directions, limited by the page last shown.
struct Hold {
    repeat: Repeat,
    room: Room,
    clock: std::time::Instant,
}

impl Default for Hold {
    fn default() -> Self {
        Self {
            repeat: Repeat::default(),
            room: Room::default(),
            clock: std::time::Instant::now(),
        }
    }
}

impl Window {
    pub(crate) fn open() -> Self {
        // SAFETY: only called on libnx's main thread with the console active.
        if unsafe { artemis_suspend_console() } {
            if let Ok(display) = Display::new() {
                return Self(Some(display), Hold::default());
            }
            unsafe { artemis_resume_console() };
        }
        Self(None, Hold::default())
    }

    pub(crate) fn close(&mut self) {
        if let Some(display) = self.0.take() {
            drop(display);
            // SAFETY: framebufferClose has released the default window.
            unsafe { artemis_resume_console() };
        }
    }

    pub(crate) fn show(&mut self, page: &Page) -> bool {
        self.present(page, true, None)
    }

    pub(crate) fn present(
        &mut self,
        page: &Page,
        cancel_touch: bool,
        debug: Option<&mut DebugView>,
    ) -> bool {
        self.1.room = Room::new(page);
        if let Some(display) = &mut self.0 {
            if cancel_touch {
                display.cancel_touch();
            }
            let result = match debug {
                Some(view)
                    if view.enabled() && page.confirmation.is_none() && page.pairing.is_none() =>
                {
                    display.present_with(page, 320, |f| view.draw(f, 1))
                }
                _ => display.present(page),
            };
            if result.is_ok() {
                return true;
            }
            self.close();
        }
        false
    }

    pub(crate) fn touch(
        &mut self,
        page: &mut Page,
        debug: Option<&mut DebugView>,
    ) -> Option<artemis_display::Action> {
        let before = page.scroll_position();
        let action = self.0.as_mut()?.poll_touch(page);
        if action.is_none() && before != page.scroll_position() {
            // Only pixels moved. Keep the live gesture and avoid rebuilding
            // the browser, checking the network or dispatching an action.
            if !self.present(page, false, debug) {
                // Let the enclosing loop redraw through the console fallback.
                return Some(artemis_display::Action::Buttons(0));
            }
        }
        action
    }

    pub(crate) fn poll(&mut self) -> u64 {
        if self.0.is_some() {
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        let mut interrupted = false;
        // SAFETY: the applet thread borrows this flag for one poll only.
        let down = unsafe { artemis_poll_browser(&mut interrupted) };
        // SAFETY: same thread, reading the snapshot taken by the poll above.
        let held = unsafe { artemis_settings_held() };
        let now = self.1.clock.elapsed().as_millis() as u64;
        let keys = self.1.repeat.poll(down, held, self.1.room, now);
        if interrupted || keys != 0 {
            if let Some(display) = &mut self.0 {
                display.cancel_touch();
            }
        }
        keys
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

pub(crate) struct Network {
    ip: [u8; 4],
    mask: [u8; 4],
    gateway: [u8; 4],
    uuid: [u8; 16],
}

// Only the UI thread accesses this slot. The worker owns just its channels
// and the native read, never a reference to a stream, window or console.
#[cfg(feature = "switch-media")]
pub(crate) static STREAM_NETWORK: crate::lifecycle::network::Reader<(
    Option<Network>,
    crate::stream_probe::Peers,
)> = crate::lifecycle::network::Reader::new();

pub(crate) fn read_network() -> Option<Network> {
    let mut ip = [0; 4];
    let mut mask = [0; 4];
    let mut gateway = [0; 4];
    let mut uuid = [0; 16];
    // SAFETY: the native helper writes three IPv4 addresses and a 16-byte UUID.
    if unsafe {
        artemis_browser_network(
            ip.as_mut_ptr(),
            mask.as_mut_ptr(),
            gateway.as_mut_ptr(),
            uuid.as_mut_ptr(),
        )
    } {
        Some(Network {
            ip,
            mask,
            gateway,
            uuid,
        })
    } else {
        None
    }
}

pub(crate) fn update_network(ui: &mut Console) -> bool {
    #[cfg(feature = "switch-media")]
    if !STREAM_NETWORK.browser_ready() {
        return apply_network(ui, None);
    }
    apply_network(ui, read_network())
}

// Called once by the client shim after normal UI and service cleanup.
#[no_mangle]
pub extern "C" fn artemis_finish_network() -> bool {
    #[cfg(feature = "switch-media")]
    {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        crate::connection::DEVICES
            .try_lock()
            .is_ok_and(|mut slot| slot.as_mut().is_none_or(|worker| worker.finish(deadline)))
            && STREAM_NETWORK.finish(deadline)
    }
    #[cfg(not(feature = "switch-media"))]
    true
}

pub(crate) fn apply_network(ui: &mut Console, snapshot: Option<Network>) -> bool {
    if let Some(net) = snapshot {
        ui.network_on(net.ip, net.mask, net.gateway, net.uuid);
        true
    } else {
        ui.network([0; 4], [0; 4]);
        false
    }
}

fn version() -> &'static str {
    option_env!("ARTEMIS_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

fn effect(
    effect: Effect,
    library: &mut Library,
    executable: &std::path::Path,
    debug: &mut DebugView,
    window: &mut Window,
) -> Result<bool> {
    match effect {
        Effect::None | Effect::SwapAb(_) | Effect::SwapXy(_) => Ok(true),
        Effect::DebugView(enabled) => {
            debug.set_enabled(enabled);
            Ok(true)
        }
        Effect::Restart => Err("Restart AriaNX to apply the change".into()),
        Effect::Connect(_) | Effect::Disconnect | Effect::ReconnectNetBird => {
            library.mesh_effect(&effect)?;
            Ok(true)
        }
        _ => Err("This action needs a platform adapter".into()),
    }
}

pub(crate) fn about(ui: &mut Console, window: &mut Window) -> Result<bool> {
    use crate::about::{About, Effect};
    let catalog = artemis_locale::Catalog::new(
        &ui.library_mut().settings.global.app_locale,
        &crate::preferences::locale(),
    )?;
    let mut menu = About::new(&catalog, version());
    let mut page = menu.display();
    let mut redraw = true;
    let mut message = "";
    loop {
        if redraw || window.0.as_ref().is_some_and(Display::needs_resize) {
            page = menu.display();
            page.theme = ui.library_mut().settings.global.theme;
            let profile = &ui.library_mut().settings.stream;
            page.footer_swaps = [profile.swap_ui_ab, profile.swap_ui_xy];
            page.footer_status = true;
            if !message.is_empty() {
                page.footer = message.to_owned();
            }
            if !window.show(&page) {
                if !unsafe { artemis_console_ready() } {
                    return Ok(false);
                }
                println!("\x1b[2J\x1b[H{}\n{}\n", page.title, page.tabs[page.tab]);
                for (index, row) in page.rows.iter().enumerate() {
                    println!(
                        "{} {}  {}",
                        if index == page.selected { ">" } else { " " },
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
            return Ok(false);
        }
        let action = if keys == 0 {
            let Some(action) = window.touch(&mut page, None) else {
                continue;
            };
            action
        } else {
            let keys = ui.buttons(keys);
            use artemis_host_ui::keys::{L, R};
            if matches!(keys, L | R) {
                if let Some((_, range)) = ui.settings_sidebar() {
                    return ui.touch(artemis_display::Action::Tab(if keys == L {
                        range.end - 1
                    } else {
                        0
                    }));
                }
            }
            if keys & (B | PLUS) != 0 {
                return Ok(true);
            }
            page.stop_scroll()
                .unwrap_or(artemis_display::Action::Buttons(keys))
        };
        message = "";
        match menu.input(action) {
            Some(Effect::Back) => return Ok(true),
            Some(Effect::Web(url)) => {
                let url = CString::new(url)?;
                // SAFETY: About supplies a fixed project URL. The applet borrows it synchronously.
                if !unsafe { artemis_open_web(url.as_ptr()) } {
                    message = "Browser unavailable. Scan the QR code on another device.";
                }
            }
            None => (),
        }
        redraw = true;
    }
}

#[cfg(feature = "switch-media")]
use crate::controls::sweep::Launch;

// Called only after media::play has returned and dropped the previous
// session. Keep polling the applet and allow B to cancel the second launch.
#[cfg(feature = "switch-media")]
fn resume_wait(ui: &mut Console) -> std::result::Result<(), bool> {
    use std::time::Instant;
    if !unsafe { artemis_window_available() } {
        return Err(false);
    }
    // Test 7 aborted in libnx's console drawChar on the first countdown
    // write. Use the same exclusive window as the browser between streams.
    let mut window = Window::open();
    if window.0.is_none() {
        return Err(false);
    }
    let theme = ui.library_mut().settings.global.theme;
    let start = Instant::now();
    let mut previous = None;
    loop {
        let elapsed = start.elapsed();
        if previous != Some(elapsed.as_secs())
            || window.0.as_ref().is_some_and(Display::needs_resize)
        {
            let Some(mut page) = Launch::countdown(elapsed) else {
                window.close();
                return if unsafe { artemis_window_available() } {
                    Ok(())
                } else {
                    Err(false)
                };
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
        if ui.buttons(keys) & B != 0 {
            return Err(true);
        }
    }
}

#[cfg(feature = "switch-media")]
fn display_choice(ui: &mut Console, window: &mut Window) -> std::result::Result<Launch, bool> {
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
                if !unsafe { artemis_console_ready() } {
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

fn perform(
    ui: &mut Console,
    action: Action,
    window: &mut Window,
    logging: Option<&mut Logging>,
    debug: &mut DebugView,
    #[cfg(feature = "switch-media")] choice: Launch,
) -> Result<bool> {
    match action {
        Action::Keyboard { title, initial } => {
            let text = keyboard(&title, &initial);
            update_network(ui);
            ui.text(text.as_deref())?;
        }
        #[cfg(feature = "switch-usb-probe")]
        Action::AriaLink => return crate::preferences::aria_link(ui, window),
        Action::Preferences { host } => {
            let source = ui
                .executable()
                .unwrap_or_else(|| std::path::Path::new(""))
                .to_owned();
            return crate::preferences::run(
                ui,
                host,
                window,
                |action, library, window| effect(action, library, &source, debug, window),
                logging,
            );
        }
        Action::About => return about(ui, window),
        #[cfg(feature = "switch-media")]
        Action::CombinationTest(index) => {
            return crate::combinations::live::run(ui, index, window, logging.as_deref())
        }
        #[cfg(not(feature = "switch-media"))]
        Action::CombinationTest(_) => return Err("This build omits streaming".into()),
        Action::Web(url) => {
            if let Err(message) = artemis_host_ui::WebConfig::open(&url, |address| {
                // SAFETY: the applet borrows this C string synchronously.
                unsafe { artemis_open_web(address.as_ptr()) }
            }) {
                ui.error(message);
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
            #[cfg(feature = "switch-stream-startup")]
            let startup = (!input_only && window.0.is_some()).then(|| std::mem::take(window));
            let result = crate::media::play(
                ui,
                logging.as_deref(),
                &host,
                &app,
                artemis_overlay::StreamPreferences::new(profile.clone()),
                encrypted,
                input_only.then_some(&mut *window),
                #[cfg(feature = "switch-stream-startup")]
                startup,
                None,
                choice,
            );
            // Never quit or relaunch the host application. Revalidate the pinned
            // host and running app on /resume, including its original identity.
            let result = if let Ok(End::NextBank(next)) = result {
                match resume_wait(ui) {
                    Ok(()) => host.after_stream_started(&app).and_then(|running| {
                        crate::media::play(
                            ui,
                            logging.as_deref(),
                            &running,
                            &app,
                            artemis_overlay::StreamPreferences::new(profile),
                            encrypted,
                            None,
                            #[cfg(feature = "switch-stream-startup")]
                            None,
                            None,
                            next,
                        )
                    }),
                    Err(true) => Ok(End::Refresh),
                    Err(false) => Ok(End::Exit),
                }
            } else {
                result
            };
            let result = match result {
                Ok(End::NextBank(_)) => Err("Unexpected extra test bank".into()),
                Ok(End::Exit) => Ok(false),
                Ok(End::Quit) => ui.quit_after_stream(id, uuid).map(|_| true),
                Ok(End::Refresh | End::Measured) => ui.refresh().map(|_| true),
                Err(error) => {
                    debug.push(Event::ActionFailed);
                    ui.stream_failed(&error.to_string());
                    Ok(true)
                }
            };
            if let Some(log) = logging {
                log.sync(ui.library_mut());
            }
            return result;
        }
        #[cfg(not(feature = "switch-media"))]
        Action::Launch { .. } => return Err("This diagnostic build omits streaming".into()),
    }
    Ok(true)
}

fn dispatch(
    window: &mut Window,
    ui: &mut Console,
    logging: Option<&mut Logging>,
    debug: &mut DebugView,
) -> Result<bool> {
    let Some(action) = ui.take_action() else {
        return Ok(true);
    };
    // Input-only sessions use the same framebuffer as the browser.
    let transfer = action.needs_video_window(cfg!(feature = "switch-media"));
    #[cfg(feature = "switch-media")]
    let choice = if transfer && option_env!("ARTEMIS_DISPLAY_SWEEP") == Some("1") {
        match display_choice(ui, window) {
            Ok(choice) => choice,
            Err(keep_running) => return Ok(keep_running),
        }
    } else {
        Launch::Normal
    };
    // Keep the console detached across both plays, including all reset
    // boundaries and the intervening countdown. Drop only after the browser
    // has reclaimed the window. Never reopen a quarantined display on exit.
    #[cfg(feature = "switch-media")]
    struct Handoff;
    #[cfg(feature = "switch-media")]
    impl Drop for Handoff {
        fn drop(&mut self) {
            unsafe { artemis_end_handoff() }
        }
    }
    #[cfg(feature = "switch-media")]
    let _handoff = choice.repeat().then(|| {
        unsafe { artemis_begin_handoff() };
        Handoff
    });
    if transfer && (!cfg!(feature = "switch-stream-startup") || window.0.is_none()) {
        window.close();
        if !unsafe { artemis_window_available() } {
            return Ok(false);
        }
    }
    // Classify platform transitions without copying any user-provided field.
    let event = match &action {
        Action::Preferences { host: None } => Some(Event::SettingsClosed),
        Action::Preferences { host: Some(_) } => Some(Event::ProfilesClosed),
        Action::Launch { .. } => Some(Event::StreamClosed),
        _ => None,
    };
    let result = perform(
        ui,
        action,
        window,
        logging,
        debug,
        #[cfg(feature = "switch-media")]
        choice,
    );
    // Playback may have committed a live Show logs edit before returning.
    debug.set_enabled(ui.library_mut().settings.global.write_log);
    if let Some(event) = event {
        debug.push(event);
    }
    if transfer && !matches!(result, Ok(false)) {
        if !unsafe { artemis_window_available() } {
            return Ok(false);
        }
        *window = Window::open();
        #[cfg(feature = "switch-media")]
        if choice.repeat() && window.0.is_none() {
            return Ok(false);
        }
    }
    result
}

/// # Safety
/// libnx supplies argc pointers to valid, NUL-terminated C strings.
#[no_mangle]
pub unsafe extern "C" fn artemis_main(argc: i32, argv: *const *const c_char) -> i32 {
    let mut packed = Vec::new();
    if !argv.is_null() && (1..=8).contains(&argc) {
        for &ptr in unsafe { std::slice::from_raw_parts(argv, argc as usize) } {
            if ptr.is_null() {
                packed.clear();
                break;
            }
            let arg = unsafe { CStr::from_ptr(ptr) }.to_bytes_with_nul();
            if arg.len() > crate::launch_links::MAX_ARGV - packed.len() {
                packed.clear();
                break;
            }
            packed.extend_from_slice(arg);
        }
    }
    let status = run(&packed);
    // Late OS lookups must release their sockets before libnx socketExit.
    artemis_transport::shutdown_switch_transport();
    status
}

fn record_pairing(ui: &mut Console, logging: Option<&Logging>) {
    for event in ui.pairing_events() {
        if let Some(log) = logging {
            log.stream(crate::logging::Severity::Info, &event);
        }
    }
}

fn run(args: &[u8]) -> i32 {
    #[cfg(feature = "switch-usb-probe")]
    let home = match crate::usb::test_profile(args) {
        Some(profile) => profile,
        None if args.split(|&b| b == 0).next().is_some_and(|path| {
            path.windows(b"AriaNX-USB-Test".len())
                .any(|w| w.eq_ignore_ascii_case(b"AriaNX-USB-Test"))
        }) =>
        {
            // Never launch the paired profile from a malformed test shortcut.
            return 1;
        }
        None => HOME,
    };
    #[cfg(not(feature = "switch-usb-probe"))]
    let home = HOME;
    // First boot is independent of any other client. Migration is opt-in.
    let Ok(library) = Library::open(home) else {
        println!("Could not load AriaNX settings or profiles.\nB / +  Exit");
        while poll() & (PLUS | B) == 0 {}
        return 1;
    };
    let mut logging = Logging::open(&library).ok();
    let mut debug = DebugView::default();
    debug.set_enabled(library.settings.global.write_log);
    // Does nothing unless the build sets ARTEMIS_RENDER_TRACE=1.
    // SAFETY: the native renderer exports this setter in every build.
    unsafe { ar_video_set_trace(true) };
    let mut ui = Console::new(library);
    debug.network(update_network(&mut ui));
    if home != HOME {
        ui.error("Aria Link test profile. Normal hosts and pairings are separate.");
    } else if let Err(e) = ui.launch_args(args) {
        debug.push(Event::ActionFailed);
        ui.error(&e.to_string());
    }
    let mut window = Window::open();
    let mut network_tick = std::time::Instant::now();
    let mut page = ui.page();
    let mut redraw = true;
    loop {
        if network_tick.elapsed() >= std::time::Duration::from_secs(2) {
            if logging.as_ref().is_some_and(Logging::take_write_error) {
                debug.push(Event::LogWriteFailed);
                ui.error("Cannot write diagnostic logs. Check SD card space.");
                redraw = true;
            }
            network_tick = std::time::Instant::now();
            redraw |= debug.network(update_network(&mut ui));
            #[cfg(feature = "switch-remote")]
            if let Some(log) = &logging {
                log.netbird_pump(ui.library_mut());
                #[cfg(feature = "switch-tailscale")]
                for event in artemis_tsnx::take_tcp_trace() {
                    log.stream(crate::logging::Severity::Info, &event);
                }
            }
            match ui.library_mut().poll_mesh() {
                Ok(true) => {
                    debug.push(Event::MeshChanged);
                    redraw = true;
                }
                Ok(false) => (),
                Err(e) => {
                    debug.push(Event::ActionFailed);
                    ui.error(&e.to_string());
                    redraw = true;
                }
            }
        }
        if ui.poll() {
            debug.push(Event::HostJobFinished);
            // A pinned shortcut can complete asynchronously without a button press.
            match dispatch(&mut window, &mut ui, logging.as_mut(), &mut debug) {
                Ok(false) => break,
                Ok(true) => (),
                Err(e) => {
                    debug.push(Event::ActionFailed);
                    ui.error(&e.to_string());
                }
            }
            redraw = true;
        }
        record_pairing(&mut ui, logging.as_ref());
        let covers = ui.poll_art();
        let resize = window.0.as_ref().is_some_and(Display::needs_resize);
        if redraw || resize || covers {
            page = if window.0.is_some() {
                ui.graphical_page()
            } else {
                ui.page()
            };
            if !redraw && !resize {
                if let Some(display) = &window.0 {
                    display.restore_scroll(&mut page);
                }
            }
            if !window.present(&page, redraw || resize, Some(&mut debug)) {
                // SAFETY: a failed framebuffer restore forbids all console I/O.
                if !unsafe { artemis_console_ready() } {
                    return 1;
                }
                print!("{}{}", ui.render(), debug.console());
            }
            redraw = false;
        }
        let keys = window.poll();
        if keys == u64::MAX {
            break;
        }
        let keys = ui.buttons(keys);
        use artemis_host_ui::keys::{A, L, R, X, Y, ZL};
        // Let Back signal the PIN worker before another synchronous network query.
        // The periodic network check still invalidates obsolete routes.
        let cancel_pin = keys & B != 0 && ui.pairing().is_some();
        if !cancel_pin && keys & (A | B | L | R | X | Y | ZL | PLUS) != 0 {
            update_network(&mut ui);
        }
        let input = if keys == 0 {
            let Some(action) = window.touch(&mut page, Some(&mut debug)) else {
                continue;
            };
            if !matches!(
                action,
                artemis_display::Action::Focus(_) | artemis_display::Action::ScrollTabs(_)
            ) {
                update_network(&mut ui);
            }
            ui.touch(action)
        } else if keys & (B | PLUS) != 0 {
            ui.input(keys)
        } else if let Some(focus) = page.stop_scroll() {
            ui.touch(focus)
        } else if window.0.is_some() {
            ui.graphical_input(keys, &mut page)
        } else {
            ui.input(keys | ((keys >> 4 | keys >> 8) & 0xf000))
        };
        let result = input.and_then(|active| {
            if !active {
                // SAFETY: explicit browser exit on the applet thread. The
                // updater and OS shutdown take separate paths.
                unsafe { artemis_user_exit() };
                return Ok(false);
            }
            dispatch(&mut window, &mut ui, logging.as_mut(), &mut debug)
        });
        match result {
            Ok(false) => break,
            Ok(true) => (),
            Err(err) => {
                debug.push(Event::ActionFailed);
                ui.error(&err.to_string());
            }
        }
        redraw = true;
    }
    ui.stop_worker();
    record_pairing(&mut ui, logging.as_ref());
    0
}
