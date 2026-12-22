//! Worker-backed log review, confirmed deletion and optional public issues.
use super::*;
use std::sync::mpsc::{Receiver, TryRecvError};

fn show(screen: &mut impl Surface, page: &Page) -> bool {
    screen.show_page(page)
        || screen.print_console(&format!("\x1b[2J\x1b[H{}\n", console_page(page)))
}

fn confirm_clear(menu: &Preferences, screen: &mut impl Surface) -> Reply<()> {
    confirm(
        menu,
        screen,
        menu.menu.buttons()[2],
        menu.menu.text("common/remove"),
        "Delete local stream and VPN logs\nand both backups?\nRecording will not change.",
    )
}

fn confirm(
    menu: &Preferences,
    screen: &mut impl Surface,
    button: &str,
    accept: &str,
    message: &str,
) -> Reply<()> {
    let mut page = menu.display();
    // The page behind the dialog may offer + Save. There is nothing to save here.
    page.save_touch = false;
    let back = menu.menu.buttons()[1];
    let cancel = menu.menu.text("common/cancel");
    page.confirmation = Some(Confirmation {
        message: message.into(),
        cancel: cancel.into(),
        accept: accept.into(),
    });
    page.footer = format!("{back} {cancel}    {button} {accept}");
    if !show(screen, &page) {
        return Reply::Exit;
    }
    loop {
        if screen.needs_resize() && !show(screen, &page) {
            return Reply::Exit;
        }
        match screen.next(&mut page) {
            Some(Action::Buttons(u64::MAX)) => return Reply::Exit,
            Some(Action::Confirm) => return Reply::Submitted(()),
            Some(Action::Back) => return Reply::Cancelled,
            Some(Action::Buttons(keys)) => {
                // Require a distinct button, never a repeated A or a chord.
                let cancel_bit = if back == "B" { 2 } else { 1 };
                let accept_bit = if button == "X" { 4 } else { 8 };
                if keys & (cancel_bit | (1 << 10)) != 0 {
                    return Reply::Cancelled;
                }
                if keys == accept_bit {
                    return Reply::Submitted(());
                }
            }
            _ => {}
        }
    }
}

#[cfg(feature = "switch-tls")]
pub(super) fn publish(
    menu: &mut Preferences,
    screen: &mut impl Surface,
    review: crate::logging::Review,
    enqueue: impl FnOnce(
        crate::logging::Review,
    ) -> std::io::Result<Receiver<std::io::Result<artemis_diagnostics::Issue>>>,
) -> bool {
    // The first explicit choice was X on the final row of this snapshot.
    // Require a different physical button or the modal's Publish touch target.
    let message = "PUBLIC GitHub issue\n9SpeedRoll/AriaNX\nShare both logs as you?";
    let result = match confirm(menu, screen, menu.menu.buttons()[3], "Publish", message) {
        Reply::Exit => return false,
        Reply::Cancelled => Reader::notice("Diagnostic logs", "Cancelled. Nothing sent."),
        Reply::Submitted(()) => match wait(menu, screen, "Publishing public issue", enqueue(review)) {
            Ok(None) => return false,
            Ok(Some(issue)) => Reader::notice("Public issue created", &issue.url),
            Err(_) => Reader::notice("Publication unconfirmed",
                "Check 9SpeedRoll/AriaNX before retrying.\nThe issue may already exist.\nCheck diagnostics.token and your network."),
        }
    };
    menu.dialog = Some(Dialog::Reader(result));
    true
}

fn wait<T>(
    menu: &Preferences,
    screen: &mut impl Surface,
    title: &str,
    job: std::io::Result<Receiver<std::io::Result<T>>>,
) -> std::io::Result<Option<T>> {
    let rx = job?;
    let mut page = Page::rows(title, ["Working…"]);
    page.borealis_grey = menu.borealis_grey();
    page.switch_dark = menu.switch_dark();
    page.footer.clear();
    if !show(screen, &page) {
        return Ok(None);
    }
    loop {
        match rx.try_recv() {
            Ok(reply) => return reply.map(Some),
            Err(TryRecvError::Disconnected) => return Err(std::io::ErrorKind::BrokenPipe.into()),
            Err(TryRecvError::Empty) => {}
        }
        if screen.needs_resize() && !show(screen, &page) {
            return Ok(None);
        }
        if matches!(screen.next(&mut page), Some(Action::Buttons(u64::MAX))) {
            return Ok(None);
        }
    }
}

fn review(
    menu: &Preferences,
    screen: &mut impl Surface,
    logs: &Logging,
) -> std::io::Result<Option<Reader>> {
    let version = option_env!("ARTEMIS_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    wait(
        menu,
        screen,
        "Preparing log preview",
        logs.review_job(version),
    )?
    .map(Reader::logs)
    .transpose()
}

pub(super) fn open(
    menu: &mut Preferences,
    screen: &mut impl Surface,
    field: Field,
    logging: Option<&Logging>,
) -> bool {
    let reader = match logging {
        None => Reader::notice("Diagnostic logs", "The logging worker is unavailable."),
        Some(logs) if field == Field::ClearLogs => {
            match confirm_clear(menu, screen) {
                Reply::Exit => return false,
                Reply::Cancelled => return true,
                Reply::Submitted(()) => {}
            }
            match wait(
                menu,
                screen,
                "Clearing local logs",
                logs.clear_confirmed_job(),
            ) {
                Ok(None) => return false,
                Ok(Some(())) => Reader::notice("Diagnostic logs", "Local logs cleared."),
                Err(_) => Reader::notice("Diagnostic logs", "Could not clear all local logs."),
            }
        }
        Some(logs) => match review(menu, screen, logs) {
            Ok(None) => return false,
            Ok(Some(reader)) => reader,
            Err(_) => Reader::notice("Diagnostic logs", "Could not read the local logs."),
        },
    };
    menu.dialog = Some(Dialog::Reader(reader));
    true
}
