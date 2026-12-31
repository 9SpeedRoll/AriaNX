//! Explicit local sign-in after the settings transaction commits. Secrets
//! live only in the keyboard reply, launch request and scoped approval view.
use super::*;
use artemis_tsnx::{Launch, LoginHandle, LoginStatus, Protection};
use std::{thread, time::Instant};

const PROGRESS_DELAY: Duration = Duration::from_millis(250);

#[cfg(test)]
#[path = "tailscale_tests.rs"]
mod tests;

#[derive(Debug, PartialEq, Eq)]
enum Stop {
    Back,
    Exit,
    Error(&'static str),
}
type Ui<T> = std::result::Result<T, Stop>;
type Password = Zeroizing<Vec<u8>>;

fn show(screen: &mut impl Surface, page: &Page) -> Ui<()> {
    if screen.show_page(page) {
        return Ok(());
    }
    let mut text = console_page(page);
    if page.title == SCAN {
        text.push_str("\nQR requires graphics. Choose browser or cancel.");
    }
    if screen.print_console(&format!("\x1b[2J\x1b[H{text}\n")) {
        Ok(())
    } else {
        Err(Stop::Exit)
    }
}

fn page(lib: &Library, title: &str, rows: &[&str]) -> Page {
    let mut p = Page::rows(title, rows.iter().copied());
    p.theme = lib.settings.global.theme;
    let (back, select) = if lib.settings.stream.swap_ui_ab {
        ("A", "B")
    } else {
        ("B", "A")
    };
    p.footer = format!("{back} Cancel    {select} Select");
    p
}

// Return only an explicit row activation. Focus, a held direction, Plus
// and ambiguous button chords cannot grant browser or QR consent.
fn input(lib: &Library, screen: &mut impl Surface, p: &mut Page) -> Ui<Option<usize>> {
    let before = p.selected;
    let n = p.rows.len();
    match screen.next_continuing(p) {
        Some(Action::Buttons(u64::MAX)) => return Err(Stop::Exit),
        Some(Action::Back) => return Err(Stop::Back),
        Some(Action::Activate(i)) if i < n => return Ok(Some(i)),
        Some(Action::Focus(i)) if i < n => p.selected = i,
        Some(Action::Buttons(keys)) => match physical_command(keys, lib) {
            Command::Back | Command::Save => return Err(Stop::Back),
            Command::Accept if keys.count_ones() == 1 && p.selected < n => {
                return Ok(Some(p.selected))
            }
            Command::Up if n > 0 => p.selected = (before + n - 1) % n,
            Command::Down if n > 0 => p.selected = (before + 1) % n,
            _ => {}
        },
        _ => {}
    }
    if before != p.selected || screen.needs_resize() {
        show(screen, p)?;
    }
    Ok(None)
}

fn choose(lib: &Library, screen: &mut impl Surface, title: &str, rows: &[&str]) -> Ui<usize> {
    let mut view = page(lib, title, rows);
    show(screen, &view)?;
    loop {
        if let Some(i) = input(lib, screen, &mut view)? {
            return Ok(i);
        }
    }
}

fn secret(screen: &mut impl Surface, title: &str) -> Ui<Zeroizing<String>> {
    let request = KeyboardRequest {
        title: title.into(),
        initial: String::new(),
        hint: String::new(),
        sensitive: true,
        limit: 120,
        numeric: false,
        signed: false,
    };
    match keyboard(screen, &request).map_err(|_| Stop::Error("Tailscale keyboard unavailable"))? {
        Reply::Submitted(value) => Ok(Zeroizing::new(value)),
        Reply::Cancelled => Err(Stop::Back),
        Reply::Exit => Err(Stop::Exit),
    }
}

fn password(screen: &mut impl Surface, title: &str) -> Ui<Password> {
    let mut value = secret(screen, title)?;
    Ok(Zeroizing::new(std::mem::take(&mut *value).into_bytes()))
}

fn new_password(screen: &mut impl Surface) -> Ui<Password> {
    let new = password(screen, "New Tailscale passphrase")?;
    if new != password(screen, "Confirm Tailscale passphrase")? {
        return Err(Stop::Error(
            "Passphrases did not match. Nothing was changed.",
        ));
    }
    Ok(new)
}

// Keep the applet thread pumping while SD I/O and the password KDF run.
// Always join before returning, including on applet exit or display loss.
fn work<T: Send + 'static>(
    lib: &Library,
    screen: &mut impl Surface,
    task: impl FnOnce() -> std::result::Result<T, &'static str> + Send + 'static,
) -> Ui<T> {
    let mut view = page(lib, "Tailscale device", &["Checking saved device…"]);
    view.footer.clear();
    let worker = thread::Builder::new()
        .name("ts-state".into())
        .spawn(task)
        .map_err(|_| Stop::Error("Cannot start Tailscale state worker"))?;
    // A saved login usually needs only a header read. Keep Settings on
    // screen until there's a real wait, without delaying the worker.
    let started = Instant::now();
    let mut visible = false;
    let mut exit = false;
    while !worker.is_finished() {
        if matches!(screen.next(&mut view), Some(Action::Buttons(u64::MAX))) {
            exit = true;
            break;
        }
        if !worker.is_finished()
            && ((!visible && started.elapsed() >= PROGRESS_DELAY)
                || (visible && screen.needs_resize()))
        {
            if show(screen, &view).is_err() {
                exit = true;
                break;
            }
            visible = true;
        }
    }
    let result = worker.join();
    if exit {
        return Err(Stop::Exit);
    }
    result.ok().and_then(|r| r.ok()).ok_or(Stop::Error(
        "Cannot access Tailscale state. Check the passphrase and SD card.",
    ))
}

fn change(lib: &Library, screen: &mut impl Surface, protected: bool, remove: bool) -> Ui<()> {
    if remove
        && choose(
            lib,
            screen,
            "Store the device unencrypted on the SD card?",
            &["Keep protection", "Remove passphrase"],
        )? != 1
    {
        return Ok(());
    }
    let current = if protected {
        password(screen, "Current Tailscale passphrase")?
    } else {
        Zeroizing::new(vec![])
    };
    let new = if remove {
        None
    } else {
        Some(new_password(screen)?)
    };
    let home = lib.home().to_owned();
    work(lib, screen, move || {
        artemis_tsnx::change_protection(&home, current, new)
    })
}

fn options(
    lib: &Library,
    screen: &mut impl Surface,
    qr: bool,
) -> Ui<(Launch, Option<LoginHandle>)> {
    loop {
        let home = lib.home().to_owned();
        let state = work(lib, screen, move || artemis_tsnx::saved_protection(&home))?;
        let mut rows = vec![
            if state.is_some() {
                "Connect with saved login"
            } else {
                "Use auth key file"
            },
            "Enter a one-time key",
            "Sign in with QR code or browser",
        ];
        let title = match state {
            Some(Protection::Passphrase) => {
                rows.extend(["Change passphrase", "Remove passphrase"]);
                "Tailscale / Protected device"
            }
            Some(Protection::Plain) => {
                rows.push("Protect saved device");
                "Tailscale / Unencrypted device"
            }
            None => "Tailscale / New device",
        };
        if state.is_some() {
            rows.push("Sign out of Tailscale");
        }
        let method = if qr {
            if state.is_some() {
                0
            } else {
                2
            }
        } else {
            choose(lib, screen, title, &rows)?
        };
        if state.is_some() && method == rows.len() - 1 {
            if choose(
                lib,
                screen,
                "Remove the saved Tailscale login from this Switch?",
                &["Cancel", "Sign out and forget login"],
            )? == 1
            {
                let home = lib.home().to_owned();
                work(lib, screen, move || artemis_tsnx::forget_login(&home))?;
            }
            return Err(Stop::Back);
        }
        let (mut launch, handle) = match method {
            0 => (Launch::default(), None),
            1 => {
                let key = secret(screen, "One-time Tailscale key")?;
                parse_auth_key(&key).map_err(|_| Stop::Error("Invalid Tailscale key"))?;
                (Launch::one_off(key), None)
            }
            2 => {
                let (launch, handle) = Launch::interactive();
                (launch, Some(handle))
            }
            action => {
                change(
                    lib,
                    screen,
                    state == Some(Protection::Passphrase),
                    action == 4,
                )?;
                continue;
            }
        };
        let passphrase = match state {
            Some(Protection::Passphrase) => Some(password(screen, "Unlock Tailscale device")?),
            Some(Protection::Plain) => None,
            None => match choose(
                lib,
                screen,
                "Save Tailscale device on the SD card",
                &["Protect with a passphrase", "Save unencrypted"],
            )? {
                0 => Some(new_password(screen)?),
                _ => None,
            },
        };
        if let Some(passphrase) = passphrase {
            launch = launch.with_passphrase(passphrase);
        }
        return Ok((launch, handle));
    }
}

#[cfg(target_os = "horizon")]
fn browser(url: &str) -> bool {
    extern "C" {
        fn artemis_open_web(url: *const std::ffi::c_char) -> bool;
    }
    // The provider validates the HTTPS authority. Never truncate a link or
    // put it into a CString error, the console, settings or log messages.
    if url.len() >= 1024 || url.contains('\0') {
        return false;
    }
    let mut bytes = Zeroizing::new(Vec::with_capacity(url.len() + 1));
    bytes.extend_from_slice(url.as_bytes());
    bytes.push(0);
    // SAFETY: synchronous main-thread libnx call borrows the terminated URL.
    unsafe { artemis_open_web(bytes.as_ptr().cast()) }
}
#[cfg(not(target_os = "horizon"))]
fn browser(_: &str) -> bool {
    false
}

trait Challenge {
    fn status(&self) -> LoginStatus;
    fn take_url(&self) -> Option<Zeroizing<String>>;
}
const SCAN: &str = "Scan with your phone to sign in to Tailscale";
impl Challenge for LoginHandle {
    fn status(&self) -> LoginStatus {
        LoginHandle::status(self)
    }
    fn take_url(&self) -> Option<Zeroizing<String>> {
        LoginHandle::take_url(self)
    }
}

fn approve(
    lib: &Library,
    screen: &mut impl Surface,
    handle: &impl Challenge,
    mut show_first_qr: bool,
    mut open: impl FnMut(&str) -> bool,
) -> Ui<()> {
    let mut view = page(lib, "Tailscale / Requesting sign-in", &["Cancel"]);
    show(screen, &view)?;
    let mut url = None;
    let mut selected = None;
    loop {
        match handle.status() {
            LoginStatus::Starting => {}
            LoginStatus::Waiting => {
                if let Some(next) = handle.take_url() {
                    // Never apply input from a previous challenge to a new link.
                    selected = None;
                    url = Some(next);
                    view = page(
                        lib,
                        "Tailscale / Approve this device",
                        &[
                            "Cancel",
                            "Open browser on this Switch",
                            "Show private QR code",
                        ],
                    );
                    // Only the explicit QR shortcut grants permission, once.
                    // A replacement challenge always needs a fresh selection.
                    if std::mem::take(&mut show_first_qr) && handle.status() == LoginStatus::Waiting
                    {
                        view.title = if view.set_qr(url.as_deref().map(String::as_str)) {
                            SCAN
                        } else {
                            "QR unavailable. Choose another option."
                        }
                        .into();
                    }
                    show(screen, &view)?;
                    continue;
                }
            }
            LoginStatus::Authorized => {
                let mut approved = page(lib, "Tailscale", &["Device approved"]);
                approved.footer.clear();
                show(screen, &approved)?;
                return Ok(());
            }
            LoginStatus::Cancelled | LoginStatus::Stopped => return Err(Stop::Back),
            LoginStatus::Expired => {
                return Err(Stop::Error("Tailscale approval expired. Connect again."))
            }
            LoginStatus::Failed => {
                return Err(Stop::Error(
                    "Tailscale sign-in failed. Check the passphrase and connection.",
                ))
            }
        }
        let Some(action) = selected.take() else {
            selected = input(lib, screen, &mut view)?;
            if selected == Some(0) {
                return Err(Stop::Back);
            }
            // Poll again after input before launching a browser or showing a code.
            continue;
        };
        let Some(link) = url.as_ref() else { continue };
        if handle.status() != LoginStatus::Waiting {
            continue;
        }
        view.set_qr(None);
        if action == 1 {
            view.title = if open(link) {
                "Tailscale / Waiting for approval"
            } else {
                "Browser unavailable. Choose another option."
            }
            .into();
        } else if action == 2 {
            view.title = if view.set_qr(Some(link)) {
                SCAN
            } else {
                "QR unavailable. Choose another option."
            }
            .into();
        }
        view.selected = 0;
        show(screen, &view)?;
    }
}

fn connect(lib: &mut Library, screen: &mut impl Surface, qr: bool) -> Ui<()> {
    // A prior selection may still own state.bin. Wait for its worker to join
    // before inspecting or rewriting the identity, even on a fast reconnect.
    if lib.mesh.pending() || lib.mesh.status().active_provider.is_some() {
        lib.mesh_effect(&Effect::Disconnect)
            .map_err(|_| Stop::Error("Cannot stop the previous VPN"))?;
        let mut view = page(lib, "Tailscale / Disconnecting VPN", &["Cancel"]);
        let started = Instant::now();
        let mut visible = false;
        while lib.mesh.pending() {
            if !visible && started.elapsed() < PROGRESS_DELAY {
                match screen.next_continuing(&mut view) {
                    Some(Action::Buttons(u64::MAX)) => return Err(Stop::Exit),
                    Some(Action::Back) => return Err(Stop::Back),
                    Some(Action::Buttons(keys))
                        if matches!(physical_command(keys, lib), Command::Back | Command::Save) =>
                    {
                        return Err(Stop::Back);
                    }
                    _ => continue,
                }
            }
            if !visible {
                show(screen, &view)?;
                visible = true;
            }
            if input(lib, screen, &mut view)?.is_some() {
                return Err(Stop::Back);
            }
        }
    }
    let (launch, handle) = options(lib, screen, qr)?;
    lib.mesh
        .connect_tailscale(&lib.settings.global, launch)
        .map_err(|_| Stop::Error("Cannot start Tailscale"))?;
    if let Some(handle) = handle {
        if let Err(reason) = approve(lib, screen, &handle, qr, browser) {
            handle.cancel();
            let _ = lib.mesh_effect(&Effect::Disconnect);
            return Err(reason);
        }
    }
    Ok(())
}

pub(super) fn run(lib: &mut Library, screen: &mut impl Surface, qr: bool) -> Result<bool> {
    let replacing = lib.mesh.status().active_provider.is_some();
    match connect(lib, screen, qr) {
        Err(Stop::Back) if replacing => {
            Err("VPN change cancelled. Reconnect the previous VPN in Settings if needed.".into())
        }
        Ok(()) | Err(Stop::Back) => Ok(true),
        Err(Stop::Exit) => Ok(false),
        Err(Stop::Error(message)) => Err(message.into()),
    }
}
