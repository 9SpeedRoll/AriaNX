mod fixture;
mod media;
mod sdl;
mod ui;

use artemis_client::{
    console::{Action, Console},
    control::Result,
    hosts::Library,
    preferences::{Applets, Outcome, Preferences, Reply},
};
use artemis_display::{Action as Gesture, Layout, Page};
use artemis_host_ui::{keys::*, ProfileAction};
use artemis_ui::{presentation::KeyboardRequest, Capabilities, Effect};
use sdl::{Event, Window};
use std::{env, fs, net::Ipv4Addr, path::PathBuf, thread::sleep, time::Duration};
use ui::{menu_key, Ui};

const HELP:&str="artemis-desktop [--home DIRECTORY] [--interface LOCAL_IPV4 NETMASK]\nartemis-desktop --self-test";

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1).peekable();
    let mut home = None;
    let mut interface = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--self-test")
                if home.is_none() && interface.is_none() && args.peek().is_none() =>
            {
                return fixture::run()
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
    let window = Window::open(false)?;
    let home = match home {
        Some(dir) => dir,
        None => window.home()?,
    };
    fs::create_dir_all(&home)?;
    let mut ui = Ui::new(window);
    let mut console = Console::new(Library::open(&home)?);
    if let Some((address, mask)) = interface {
        console.network(address.octets(), mask.octets());
    }
    run(&mut ui, &mut console)
}

fn run(ui: &mut Ui, console: &mut Console) -> Result<()> {
    let mut page = console.page();
    let mut dirty = true;
    loop {
        if console.poll() || dirty {
            page = console.page();
            ui.draw(&page)?;
            dirty = false;
        }
        let Some(event) = ui.window.poll() else {
            sleep(Duration::from_millis(8));
            continue;
        };
        let result = match event {
            Event::Quit => return Ok(()),
            Event::Redraw => {
                dirty = true;
                continue;
            }
            Event::Click(x, y) => {
                let Some(action) = click(&page, x, y) else {
                    continue;
                };
                console.touch(action)
            }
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

fn click(page: &Page, x: f32, y: f32) -> Option<Gesture> {
    if !(0.0..1280.0).contains(&x) || !(0.0..720.0).contains(&y) {
        return None;
    }
    page.hit_test(x as usize, y as usize)
}

fn action(ui: &mut Ui, console: &mut Console) -> Result<bool> {
    match console.take_action() {
        Some(Action::Keyboard { title, initial }) => {
            let request = KeyboardRequest {
                title,
                initial,
                limit: 255,
                hint: String::new(),
                numeric: false,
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
        Some(Action::Preferences { host }) => {
            let shortcut = console.take_profile_action();
            return preferences(ui, console.library_mut(), host, shortcut);
        }
        Some(Action::Web(url)) => {
            if !ui.window.web(&url) {
                console.error("Browser unavailable. Scan the QR code to open host settings.");
            }
        }
        Some(Action::Launch {
            host,
            app,
            profile,
            encrypted,
            input_only,
        }) => {
            let id = app.id;
            let uuid = if host.info().current_game == id {
                host.info().current_game_uuid.clone()
            } else {
                app.uuid.clone()
            };
            match media::play(ui, host, app, profile, encrypted, input_only) {
                Ok(media::End::Exit) => return Ok(false),
                Ok(media::End::Quit) => console.quit_after_stream(id, uuid)?,
                Ok(media::End::Refresh) => console.refresh()?,
                Err(e) => {
                    console.refresh()?;
                    return Err(e);
                }
            }
        }
        None => {}
    }
    Ok(true)
}

fn settings(library: &Library) -> Result<Preferences> {
    Preferences::settings_with(
        library,
        Capabilities {
            console_motion: false,
            upscaling: false,
            ..Default::default()
        },
        "en-US",
    )
}

fn preferences(
    ui: &mut Ui,
    library: &mut Library,
    host: Option<usize>,
    shortcut: Option<ProfileAction>,
) -> Result<bool> {
    let home = library.home().to_owned();
    let mut menu = match host {
        None => settings(library)?,
        Some(index) => {
            Preferences::profiles_at(library, index, shortcut.unwrap_or(ProfileAction::Pick))?
        }
    };
    let mut notice = None;
    loop {
        let mut p = menu.display();
        if let Some(text) = notice.take() {
            p.footer = text;
        }
        ui.draw(&p)?;
        let result = loop {
            let Some(event) = ui.window.poll() else {
                sleep(Duration::from_millis(8));
                continue;
            };
            match event {
                Event::Quit => return Ok(false),
                Event::Redraw => break Ok(Outcome::Stay),
                Event::Click(x, y) => {
                    let Some(action) = click(&p, x, y) else {
                        continue;
                    };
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
    fn clicks_use_shared_hitboxes_and_ignore_bars_and_disabled_rows() {
        let mut page = Page::rows("Settings", ["Select"]);
        assert_eq!(click(&page, 150.0, 138.0), Some(Gesture::Activate(0)));
        assert_eq!(click(&page, -10.0, 138.0), None);
        page.rows[0].disabled = true;
        assert_eq!(click(&page, 150.0, 138.0), None);
    }
}
