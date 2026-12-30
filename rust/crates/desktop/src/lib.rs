//! The SDL host browser and stream runner. All UI callbacks run on the SDL
//! main thread. Implementations must never wait for a network operation here.
#![cfg(feature = "native")]

/// Mobile launchers can supply platform services without constructing command
/// line arguments or changing the caller's working directory/environment.
pub trait Platform {
    fn frontend(&self) -> Option<&dyn StreamFrontend> {
        None
    }
    fn home(&self) -> Option<PathBuf> {
        None
    }
    fn locale(&self) -> String {
        locale()
    }
    /// Install native discovery and configure the current network, if known.
    fn configure(&self, _console: &mut Console) {}
    /// Return one pending URL. Delivery is subject to the usual host pin checks.
    fn take_url(&self) -> Option<String> {
        None
    }
    /// Some(fps) begins a stream (zero for input only). None restores UI state.
    fn stream(&self, _fps: Option<i32>) {}
    /// Signal background interruption even if SDL resumed before the next frame.
    fn interrupted(&self) -> bool {
        false
    }
}

struct Desktop;
impl Platform for Desktop {}

/// Enter from a native SDL main callback after the platform has initialized.
/// Unlike the CLI this path never interprets process arguments from the OS.
pub fn run_embedded(platform: &dyn Platform) -> Result<()> {
    start(platform, platform.home(), None, None)
}

mod devices;
mod fixture;
use artemis_client::hud;
#[cfg(feature = "interactive")]
pub use fixture::replay;
mod dashboard;
mod media;
mod sdl;
mod ui;

use artemis_client::{
    about::About,
    console::{Action, Console},
    control::Result,
    hosts::Library,
    preferences::{Applets, Outcome, Preferences, Reply},
};
use artemis_display::{Action as Gesture, Layout, Page};
use artemis_host_ui::{keys::*, ProfileAction};
use artemis_ui::{presentation::KeyboardRequest, Effect};
use sdl::{Event, Window};
use std::{env, fs, net::Ipv4Addr, path::PathBuf, thread::sleep, time::Duration};
use ui::{menu_key, Ui};

const HELP:&str="artemis-desktop [--home DIRECTORY] [--interface LOCAL_IPV4 NETMASK]\nartemis-desktop --self-test\nartemis-desktop --url moonlightswitch://launch?ip=HOST&appid=ID";

pub fn main() -> Result<()> {
    artemis_settings::use_desktop_limits();
    let mut args = env::args_os().skip(1).peekable();
    let mut launch = None;
    let mut home = None;
    let mut interface = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--self-test")
                if home.is_none() && interface.is_none() && args.peek().is_none() =>
            {
                return fixture::run()
            }
            Some("--url") if launch.is_none() && args.len() == 1 => {
                let url = args.next().ok_or(HELP)?.into_string().map_err(|_| HELP)?;
                launch = Some(launch_url(&url).ok_or(HELP)?);
            }
            Some("--help" | "-h") => {
                println!("{HELP}");
                return Ok(());
            }
            Some("--home") => home = Some(PathBuf::from(args.next().ok_or(HELP)?)),
            Some("--interface") => {
                let mut address = || -> Result<Ipv4Addr> {
                    Ok(args.next().ok_or(HELP)?.to_str().ok_or(HELP)?.parse()?)
                };
                interface = Some((address()?, address()?));
            }
            _ => return Err(HELP.into()),
        }
    }
    start(&Desktop, home, interface, launch)
}

fn start(
    platform: &dyn Platform,
    home: Option<PathBuf>,
    interface: Option<(Ipv4Addr, Ipv4Addr)>,
    launch: Option<Vec<u8>>,
) -> Result<()> {
    let window = Window::open(false)?;
    let home = match home {
        Some(dir) => dir,
        None => window.home()?,
    };
    fs::create_dir_all(&home)?;
    let mut ui = Ui::new(window, platform);
    let mut console = Console::with_locale(Library::open(&home)?, platform.locale());
    platform.configure(&mut console);
    if let Some((address, mask)) = interface {
        console.network(address.octets(), mask.octets());
    }
    if let Some(args) = launch {
        console.launch_args(&args)?;
    }
    run(&mut ui, &mut console)
}

// Treat handler input as one opaque argument. Only the shared launcher
// may resolve the host and it requires an existing certificate pin.
fn launch_url(url: &str) -> Option<Vec<u8>> {
    if !url
        .split_once(':')?
        .0
        .eq_ignore_ascii_case("moonlightswitch")
        || url.chars().any(|c| c.is_control() || c == '"')
        || url.len() + 17 > artemis_client::launch_links::MAX_ARGV
    {
        return None;
    }
    Some(format!("artemis-desktop\0{url}\0").into_bytes())
}

fn run(ui: &mut Ui, console: &mut Console) -> Result<()> {
    let mut page = console.page();
    let mut dirty = true;
    loop {
        if let Some(url) = ui.platform.take_url() {
            if let Some(args) = launch_url(&url) {
                if let Err(e) = console.launch_args(&args) {
                    console.error(&e.to_string());
                }
                dirty = true;
            }
        }
        if console.poll() {
            match action(ui, console) {
                Ok(false) => return Ok(()),
                Err(e) => console.error(&e.to_string()),
                _ => {}
            }
            dirty = true;
        }
        if console.poll_art() || dirty {
            page = console.graphical_page();
            if dirty {
                ui.reset_touch();
            } else {
                ui.restore_scroll(&mut page);
            }
            ui.draw(&page)?;
            dirty = false;
        }
        let Some(event) = ui.menu_event(&mut page, console.buttons(B) == A)? else {
            sleep(Duration::from_millis(8));
            continue;
        };
        let result = match event {
            Event::Quit => return Ok(()),
            Event::Redraw => {
                dirty = true;
                continue;
            }
            Event::Menu(action) => console.touch(action),
            _ => {
                let mut key = menu_key(&event);
                if key == 0 {
                    continue;
                }
                if matches!(event, Event::Gamepad(_)) {
                    key = console.buttons(key);
                }
                if page.layout == Layout::Grid && key & (LEFT | RIGHT | UP | DOWN) != 0 {
                    let Some(action) = page.buttons(key) else {
                        continue;
                    };
                    console.touch(action)
                } else {
                    console.input(key)
                }
            }
        };
        match result.and_then(|stay| if stay { action(ui, console) } else { Ok(false) }) {
            Ok(false) => return Ok(()),
            Ok(true) => {}
            Err(e) => console.error(&e.to_string()),
        }
        dirty = true;
    }
}

fn player(
    window: &Window,
    receiver: artemis_playback::Receiver,
    options: artemis_playback::Options,
) -> Result<artemis_playback::Player> {
    #[cfg(feature = "interactive")]
    let mut player = artemis_playback::Player::interactive(receiver, options)?;
    #[cfg(feature = "interactive")]
    // Set ARIA_ADAPTIVE_RESERVE=0 to compare with a fixed Smooth reserve.
    player.set_adaptive_reserve(
        std::env::var_os("ARIA_ADAPTIVE_RESERVE").as_deref() != Some(std::ffi::OsStr::new("0")),
    );
    #[cfg(not(feature = "interactive"))]
    let mut player = artemis_playback::Player::new(receiver, options);
    window.wake_on_video(&mut player);
    Ok(player)
}

fn action(ui: &mut Ui, console: &mut Console) -> Result<bool> {
    let Some(request) = console.take_action() else {
        return Ok(true);
    };
    dispatch(ui, console, request)
}

/// Distinct from raw controller inputs and from a closed control channel.
pub const DISCONNECT: u64 = u64::MAX - 1;

/// A launcher that mirrors the session and can request the menu or a
/// disconnect. The video window draws the menu itself. A full channel must
/// return false, so a slow UI never delays input sampling or presentation.
pub trait StreamFrontend {
    fn publish(&self, page: Page) -> bool;
    fn command(&self) -> Option<Gesture>;
}

/// The only Aria request allowed to create a native video surface.
#[cfg(feature = "interactive")]
pub fn run_stream(console: &mut Console, request: Action, platform: &dyn Platform) -> Result<bool> {
    if !matches!(request, Action::Launch { .. }) || platform.frontend().is_none() {
        return Err("Expected an Aria video session".into());
    }
    let window = Window::open_titled(false, c"Aria | Video", true)?;
    let mut ui = Ui::new(window, platform);
    dispatch(&mut ui, console, request)
}
fn dispatch(ui: &mut Ui, console: &mut Console, request: Action) -> Result<bool> {
    match request {
        Action::Keyboard { title, initial } => {
            let request = KeyboardRequest {
                title,
                initial,
                limit: 255,
                hint: String::new(),
                numeric: false,
                signed: false,
                sensitive: false,
            };
            match ui.keyboard(&request) {
                Ok(Reply::Submitted(text)) => console.text(Some(&text))?,
                Ok(Reply::Cancelled) => console.text(None)?,
                Ok(Reply::Exit) => return Ok(false),
                Err(e) => {
                    console.text(None)?;
                    return Err(e);
                }
            }
        }
        Action::About => return about(ui, console),
        Action::Preferences { host } => {
            let shortcut = console.take_profile_action();
            let tab = console.take_settings_tab();
            return preferences(ui, console.library_mut(), host, shortcut, tab);
        }
        Action::Web(url) => {
            if !ui.window.web(&url) {
                console.error("Browser unavailable. Scan the QR code to open host settings.");
            }
        }
        Action::Launch {
            host,
            app,
            profile,
            encrypted,
            input_only,
        } => {
            let id = app.id;
            let uuid = if host.info().current_game == id {
                host.info().current_game_uuid.clone()
            } else {
                app.uuid.clone()
            };
            ui.platform
                .stream(Some(if input_only { 0 } else { profile.fps }));
            let result = media::play(ui, console, host, app, profile, encrypted, input_only);
            ui.platform.stream(None);
            match result {
                Ok(media::End::Exit) => return Ok(false),
                Ok(media::End::Quit) => console.quit_after_stream(id, uuid)?,
                Ok(media::End::Refresh) => console.refresh()?,
                Err(e) => {
                    console.refresh()?;
                    return Err(e);
                }
            }
        }
    }
    Ok(true)
}

fn locale() -> String {
    artemis_client::preferences::locale()
}

fn about(ui: &mut Ui, console: &mut Console) -> Result<bool> {
    use artemis_client::about::Effect;
    let catalog = artemis_locale::Catalog::new(
        &console.library_mut().settings.global.app_locale,
        &ui.platform.locale(),
    )?;
    let mut about = About::new(
        &catalog,
        option_env!("ARTEMIS_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
    );
    let mut notice = None;
    loop {
        let mut page = about.display();
        if let Some(text) = notice.take() {
            page.footer = text;
        }
        ui.draw(&page)?;
        let event = loop {
            let Some(event) = ui.menu_event(&mut page, console.buttons(B) == A)? else {
                sleep(Duration::from_millis(8));
                continue;
            };
            match event {
                Event::Quit => return Ok(false),
                Event::Redraw => break None,
                Event::Menu(action) => break Some(action),
                _ => {
                    let mut key = menu_key(&event);
                    if key == 0 {
                        continue;
                    }
                    if matches!(event, Event::Gamepad(_)) {
                        key = console.buttons(key)
                    }
                    break Some(Gesture::Buttons(key));
                }
            }
        };
        match event.and_then(|e| about.input(e)) {
            Some(Effect::Back) => return Ok(true),
            Some(Effect::Web(url)) if !ui.window.web(url) => {
                notice = Some("Browser unavailable. Scan the QR code instead.".into())
            }
            _ => {}
        }
    }
}

fn settings(library: &Library, locale: &str) -> Result<Preferences> {
    Preferences::settings_with(library, Preferences::capabilities(library), locale)
}

fn preferences(
    ui: &mut Ui,
    library: &mut Library,
    host: Option<usize>,
    shortcut: Option<ProfileAction>,
    tab: Option<usize>,
) -> Result<bool> {
    let home = library.home().to_owned();
    let mut menu = match host {
        None => settings(library, &ui.platform.locale())?,
        Some(index) => Preferences::profiles_at_with(
            library,
            index,
            shortcut.unwrap_or(ProfileAction::Pick),
            Preferences::capabilities(library),
            &ui.platform.locale(),
        )?,
    };
    if let (None, Some(index)) = (host, tab) {
        menu.menu_mut().select_tab(index);
    }
    let mut notice = None;
    loop {
        if library.mesh.poll() {
            menu.menu_mut().set_mesh_status(library.mesh.status());
        }
        let mut p = menu.display();
        if let Some(text) = notice.take() {
            p.footer = text;
        }
        ui.draw(&p)?;
        let result = loop {
            let Some(event) = ui.menu_event(&mut p, library.settings.stream.swap_ui_ab)? else {
                if library.mesh.poll() {
                    ui.reset_touch();
                    menu.menu_mut().set_mesh_status(library.mesh.status());
                    break Ok(Outcome::Stay);
                }
                sleep(Duration::from_millis(8));
                continue;
            };
            match event {
                Event::Quit => return Ok(false),
                Event::Redraw => break Ok(Outcome::Stay),
                Event::Menu(action) => {
                    // A keyboard or button-picking action must use our SDL applets.
                    if let Gesture::Activate(i) = action {
                        if let Err(e) = menu.touch(Gesture::Focus(i), library, &home) {
                            break Err(e);
                        }
                        if p.rows[i].percent.is_some() && menu.menu_mut().open_slider() {
                            break Ok(Outcome::Stay);
                        }
                        let select = if library.settings.stream.swap_ui_ab {
                            B
                        } else {
                            A
                        };
                        break menu.input_with(select, library, &home, ui);
                    }
                    break menu.touch(action, library, &home);
                }
                _ => {
                    let mut key = menu_key(&event);
                    if key == 0 {
                        continue;
                    }
                    if !matches!(event, Event::Gamepad(_)) {
                        let settings = &library.settings.stream;
                        // Preferences applies face swaps to physical inputs only.
                        if settings.swap_ui_ab && (key == A || key == B) {
                            key ^= A | B;
                        }
                        if settings.swap_ui_xy && (key == X || key == Y) {
                            key ^= X | Y;
                        }
                    }
                    break menu.input_with(key, library, &home, ui);
                }
            }
        };
        match result {
            Ok(Outcome::Close | Outcome::Saved(_)) => return Ok(true),
            Ok(Outcome::Exit) => return Ok(false),
            Ok(Outcome::Stay | Outcome::Effect(Effect::None)) => {}
            Ok(Outcome::Effect(_)) => {
                notice = Some("This action is unavailable on desktop.".into())
            }
            Err(e) => notice = Some(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_is_one_argument_and_rejects_option_injection() {
        let url = "moonlightswitch://launch?ip=desktop&appid=7";
        assert_eq!(
            launch_url(url).unwrap(),
            format!("artemis-desktop\0{url}\0").into_bytes()
        );
        for bad in [
            "--home",
            "https://example.invalid",
            "moonlightswitch:a\0--home",
            "moonlightswitch:a\" --self-test",
        ] {
            assert!(launch_url(bad).is_none());
        }
    }

    #[test]
    fn clicks_use_shared_hitboxes_and_ignore_bars_and_disabled_rows() {
        let click = |page: &mut Page, x: f32, y: f32| {
            let size = artemis_video::presentation::Size {
                width: 1280,
                height: 720,
            };
            let [x, y] = devices::menu_position(size, x / 1280., y / 720.)?;
            let mut touch = artemis_display::Touch::default();
            touch.sample_at(page, Some((x as usize, y as usize)), 0);
            touch.sample_at(page, None, 16)
        };
        let mut page = Page::rows("Settings", ["Select"]);
        assert_eq!(click(&mut page, 150.0, 138.0), Some(Gesture::Activate(0)));
        assert_eq!(click(&mut page, -10.0, 138.0), None);
        page.rows[0].disabled = true;
        assert_eq!(click(&mut page, 150.0, 138.0), None);
    }
}
