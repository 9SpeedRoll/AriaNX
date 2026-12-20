//! Windows owns SDL on the process main thread. GPUI has its own event loop.
//! Only browser snapshots and user gestures cross the boundary, never video.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
mod icons;
mod panel;
use panel::Section;
mod session;
mod theme;
mod view;

use artemis_client::{
    console::{Action, Console},
    control::Result,
    hosts::Library,
};
use artemis_display::{Action as Gesture, Page};
use std::{env, fs, net::Ipv4Addr, path::PathBuf, sync::mpsc, thread, time::Duration};

struct Snapshot {
    keys: Vec<Vec<&'static str>>,
    section: Section,
    revision: u64,
    page: Page,
    settings: Option<std::ops::Range<usize>>,
    add_controls: usize,
    favorites: bool,
}

impl Snapshot {
    fn read(console: &mut Console, revision: u64) -> Self {
        let page = console.graphical_page();
        let browser = console.browser();
        let settings = browser.switch_settings_tabs();
        Self {
            section: Section::Browser,
            keys: Vec::new(),
            revision,
            page,
            add_controls: browser.add_controls(),
            favorites: settings.as_ref().is_some_and(|r| r.start > 1) && !browser.host_name_tab(0),
            settings,
        }
    }
}

enum Update {
    Stream(Box<Snapshot>, bool),
    Page(Box<Snapshot>),
    Prompt(view::prompt::Prompt),
    Web(String),
    Address(view::address::Address),
}

struct Input {
    revision: u64,
    gesture: Gesture,
}

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let mut home = None;
    let mut network = None;
    let mut smoke = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--replay") => return artemis_desktop::replay(),
            Some("--self-test") => return artemis_desktop::main(),
            Some("--ui-smoke") => smoke = true,
            Some("--home") => home = Some(PathBuf::from(args.next().ok_or("Missing directory")?)),
            Some("--interface") => {
                let mut address = || -> Result<Ipv4Addr> {
                    Ok(args
                        .next()
                        .ok_or("Missing address")?
                        .to_string_lossy()
                        .parse()?)
                };
                network = Some((address()?, address()?));
            }
            Some("--help" | "-h") => {
                println!(
                    "aria [--home DIRECTORY] [--interface IPV4 NETMASK]\naria --self-test\naria --ui-smoke\naria --replay"
                );
                return Ok(());
            }
            _ => return Err("Unknown argument. Use --help.".into()),
        }
    }
    if smoke {
        let temp = tempfile::tempdir()?;
        return run(Console::new(Library::open(temp.path())?), true);
    }
    let home = match home {
        Some(home) => home,
        #[cfg(target_os = "linux")]
        None => env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
            .ok_or("Set --home DIRECTORY")?
            .join("aria"),
        #[cfg(not(target_os = "linux"))]
        None => PathBuf::from(env::var_os("APPDATA").ok_or("Set --home DIRECTORY")?)
            .join("9SpeedRoll")
            .join("Aria"),
    };
    fs::create_dir_all(&home)?;
    let mut console = Console::new(Library::open(&home)?);
    if let Some((ip, mask)) = network {
        console.network(ip.octets(), mask.octets());
    } else {
        console.set_discovery(|cancel| {
            // Ask Windows which local address routes mDNS, without sending a packet.
            let route = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
            route.connect((Ipv4Addr::new(224, 0, 0, 251), 5353))?;
            let local = route.local_addr()?.ip();
            let adapter = if_addrs::get_if_addrs()?
                .into_iter()
                .find(|iface| iface.ip() == local)
                .ok_or("No IPv4 network for discovery")?;
            let if_addrs::IfAddr::V4(v4) = adapter.addr else {
                return Err("No IPv4 network for discovery".into());
            };
            Ok(artemis_discovery::mdns::discover_cancellable(
                v4.ip,
                v4.netmask,
                Duration::from_secs(2),
                || cancel.cancelled(),
            )?)
        });
    }
    run(console, false)
}

fn run(mut console: Console, smoke: bool) -> Result<()> {
    let (send, input) = mpsc::channel();
    let (updates, receive) = async_channel::bounded(2);
    let initial = Snapshot::read(&mut console, 0);
    let gui = thread::Builder::new()
        .name("Aria GPUI".into())
        .stack_size(8 << 20)
        .spawn(move || view::open(initial, send, receive, smoke))?;
    let mut revision = 0;
    loop {
        let event = if console.needs_poll() {
            match input.recv_timeout(Duration::from_millis(16)) {
                Ok(event) => Some(event),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => break,
            }
        } else {
            let Ok(event) = input.recv() else { break };
            Some(event)
        };
        let changed = console.poll();
        if let Some(event) = event {
            // Never apply a click from the previous list to a replacement host/app.
            if !changed && event.revision == revision {
                let result = match event.gesture {
                    Gesture::Buttons(key) => console.graphical_input(key, &mut console.page()),
                    gesture => console.touch(gesture),
                };
                match result {
                    Ok(false) => break,
                    Err(error) => console.error(&error.to_string()),
                    _ => {}
                }
            }
        } else if !changed && !console.poll_art() {
            continue;
        } else if !changed {
            // Cover images do not change what a row activates.
            if updates
                .send_blocking(Update::Page(Box::new(Snapshot::read(
                    &mut console,
                    revision,
                ))))
                .is_err()
            {
                break;
            }
            continue;
        }
        if let Some(request) = console.take_action() {
            if let Action::Keyboard { ref initial, .. } = request
                && console.browser().add_controls() > 0
            {
                let (reply, answer) = mpsc::sync_channel(1);
                if updates
                    .send_blocking(Update::Address(view::address::Address {
                        text: initial.clone(),
                        reply,
                    }))
                    .is_err()
                {
                    break;
                }
                let Ok(value) = answer.recv() else { break };
                if let Err(error) = console.text(value.as_deref()) {
                    console.error(&error.to_string());
                }
            } else {
                let result = match request {
                    Action::Preferences { host } => panel::Panel::settings(&mut console, host)
                        .map(|p| p.run(&mut console, &mut revision, &input, &updates)),
                    Action::About => panel::Panel::about(&mut console)
                        .map(|p| p.run(&mut console, &mut revision, &input, &updates)),
                    Action::Keyboard { title, initial } => {
                        use artemis_client::preferences::{Applets, Reply};
                        let r = artemis_ui::presentation::KeyboardRequest {
                            title,
                            initial,
                            hint: String::new(),
                            numeric: false,
                            sensitive: false,
                            limit: 255,
                        };
                        let answer = match panel::Dialogs(&updates).keyboard(&r)? {
                            Reply::Submitted(text) => Some(text),
                            Reply::Cancelled => None,
                            Reply::Exit => break,
                        };
                        console.text(answer.as_deref()).map(|_| true)
                    }
                    Action::Web(url) if url.starts_with("https://") => {
                        Ok(updates.send_blocking(Update::Web(url)).is_ok())
                    }
                    Action::Web(_) => Err("Invalid host configuration link".into()),
                    launch @ Action::Launch { .. } => {
                        let session = session::Session {
                            input: &input,
                            updates: &updates,
                            revision: std::cell::Cell::new(revision),
                            last: Default::default(),
                        };
                        let result = artemis_desktop::run_stream(&mut console, launch, &session);
                        revision = session.revision.get();
                        result
                    }
                };
                match result {
                    Ok(false) => break,
                    Err(error) => console.error(&error.to_string()),
                    Ok(true) => {}
                }
            }
        }
        revision += 1;
        if updates
            .send_blocking(Update::Page(Box::new(Snapshot::read(
                &mut console,
                revision,
            ))))
            .is_err()
        {
            break;
        }
    }
    drop(updates);
    gui.join().map_err(|_| "GPUI thread stopped unexpectedly")?
}
