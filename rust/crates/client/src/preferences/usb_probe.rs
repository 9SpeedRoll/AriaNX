//! Back requests cancellation. A slow worker retains its buffers until it exits.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Next {
    Exit,
    Stop,
    Connect,
}

#[cfg(target_os = "horizon")]
pub(super) fn run(
    lib: &Library,
    screen: &mut impl Surface,
    theme: artemis_settings::Theme,
) -> Next {
    unsafe extern "C" {
        fn artemis_usb_start();
        fn artemis_usb_status(values: *mut u32);
        fn artemis_usb_stop();
    }
    struct Worker(bool);
    impl Drop for Worker {
        fn drop(&mut self) {
            // SAFETY: the main thread owns stop and reaps the worker before reuse or NRO exit.
            if self.0 {
                unsafe { artemis_usb_stop() };
            }
        }
    }
    // SAFETY: only the main thread starts or resumes the single USB worker.
    unsafe { artemis_usb_start() };
    let mut worker = Worker(true);
    let generation = std::cell::Cell::new(crate::app_lifecycle::generation());
    let next = drive(lib, screen, theme, || {
        let mut values = [0; 16];
        // SAFETY: both native probes write sixteen u32 values synchronously.
        unsafe { artemis_usb_status(values.as_mut_ptr()) };
        let current = crate::app_lifecycle::generation();
        if current != generation.get() && values[14] != 2 {
            generation.set(current);
            if crate::usb::restartable(&values) {
                crate::usb::restart_after_wake();
                // SAFETY: refresh the same fixed-size snapshot after restart.
                unsafe { artemis_usb_status(values.as_mut_ptr()) };
            }
        }
        if values[15] == 1 && values[14] == 0 {
            let (port, errno) = crate::usb::status();
            values[5] = port;
            values[1] = errno;
        }
        values
    });
    // The final exit hook owns the worker once we leave to pair or stream.
    worker.0 = next != Next::Connect;
    next
}

fn ncm_status(state: u32, stage: u32, missed_acks: u32) -> &'static str {
    if missed_acks != 0 {
        "USB interface setup failed. Unplug the cable and stop the test."
    } else if state != 5 {
        "Connect the Switch directly to the PC with a USB data cable."
    } else if stage == 0 {
        "USB configured. Waiting for NCM negotiation."
    } else {
        "NCM negotiation started. No DHCP lease yet."
    }
}

#[test]
fn ncm_status_distinguishes_interface_failure_from_dhcp() {
    // Test 11 capture: state 5, request 010B, interface 1, alternate 0.
    assert!(ncm_status(5, 0, 1).contains("setup failed"));
    assert!(ncm_status(5, 0, 0).contains("Waiting for NCM"));
    assert!(ncm_status(5, 3, 0).contains("No DHCP lease"));
}

fn bulk_page(lib: &Library, values: [u32; 16], elapsed: u64, details: bool) -> Page {
    use artemis_display::{LinkPhase::*, LinkView};
    let [state, errno, rx, tx, invalid, port, error, line, _, _, _, _, _, _, stopped, _] = values;
    let (phase, instruction) = if error != 0 {
        (
            Failed,
            format!(
                "USB error {error:08X} at line {line}.\nUnplug the cable, then stop USB and retry."
            ),
        )
    } else if stopped == 2 {
        (
            Stopped,
            "The last USB session is still closing.\nUnplug the cable and wait a moment.".into(),
        )
    } else if stopped != 0 {
        (
            Stopped,
            "Check the cable and stop USB.\nReopen Aria Link on the Switch to try again.".into(),
        )
    } else if port != 0 {
        (
            Ready,
            "Keep Aria Link open while you stream.\nPair only if your PC asks for a PIN.".into(),
        )
    } else if errno != 0 {
        (
            Failed,
            format!("Local socket error {errno}.\nStop other USB relays and retry."),
        )
    } else if invalid != 0 {
        (
            Failed,
            "Check that both apps are the same version.\nClose other USB tools and try again."
                .into(),
        )
    } else if state == 5 || tx != 0 {
        (
            Waiting,
            "Open Aria Link on Windows and check that\nyour streaming host is running.".into(),
        )
    } else {
        (
            Cable,
            "Connect directly to your PC and open Aria Link.\nWe recommend a USB 3 data cable."
                .into(),
        )
    };
    let stream = &lib.settings.stream;
    LinkView {
        phase,
        instruction,
        port: port as u16,
        details: details.then(|| {
            format!(
                "AriaNX Bulk Probe    1209:0002    WinUSB    State {state}\n\
             Received {rx}    Sent {tx}    Invalid {invalid}\n\
             Host port {port}    Socket error {errno}    Active {elapsed}s"
            )
        }),
        swap_ab: stream.swap_ui_ab,
        swap_xy: stream.swap_ui_xy,
    }
    .page()
}

fn ncm_page(lib: &Library, values: [u32; 16], elapsed: u64) -> Page {
    let [state, request, rx, tx, invalid, port, error, line, leased, stage, index, value, failures, resets, stopped, _] =
        values;
    let message = if error != 0 {
        format!("USB error {error:08X} at line {line}. Unplug the cable and stop the test.")
    } else if failures != 0 {
        ncm_status(state, stage, failures).into()
    } else if stopped == 2 {
        "Previous USB test is still stopping. Unplug the cable.".into()
    } else if stopped != 0 {
        "USB test stopped after reset or disconnect. Go back to retry.".into()
    } else if port != 0 {
        format!("Unpaired host found at 192.168.247.2:{port}")
    } else if leased != 0 {
        "PC connected. Run aria-compare ncm on the PC.".into()
    } else {
        ncm_status(state, stage, failures).into()
    };
    let rows = [
        "Stop test".to_owned(),
        message,
        "This test checks discovery only. It does not pair or stream.".into(),
        format!("USB state {state}    NCM stage {stage}    Request {request:04X}"),
        format!("Interface {index}    Value {value}    Missed SET_INTERFACE ACKs {failures}"),
        format!("Received {rx}    Sent {tx}    Invalid {invalid}    Resets {resets}"),
    ];
    let mut page = Page::rows("USB display link", rows.iter().map(String::as_str));
    let back = if lib.settings.stream.swap_ui_ab {
        "A"
    } else {
        "B"
    };
    page.footer = format!("{back} Stop USB    Page active {elapsed}s");
    page
}

fn fallback(page: &Page) -> String {
    let Some(link) = &page.link else {
        return console_page(page);
    };
    let port = if link.port == 0 {
        String::new()
    } else {
        format!("\nStreaming host port {}", link.port)
    };
    format!(
        "{}\n{}\n{}{}\n\n{}\n\n{}",
        page.title,
        link.heading(),
        link.instruction,
        port,
        link.details.as_deref().unwrap_or_default(),
        page.footer
    )
}

pub(super) fn drive(
    lib: &Library,
    screen: &mut impl Surface,
    theme: artemis_settings::Theme,
    snapshot: impl Fn() -> [u32; 16],
) -> Next {
    let started = std::time::Instant::now();
    let mut previous = None;
    let mut details = false;
    let mut page = Page::rows("USB display link", ["Stop test"]);
    loop {
        let values = snapshot();
        let elapsed = started.elapsed().as_secs();
        let bulk = values[15] == 1;
        // The helper can change counters thousands of times per second.
        // Only refresh visible counters, and at most once a second.
        let stamp = (
            values[0],
            values[1],
            values[3] != 0,
            values[4] != 0,
            values[5],
            values[6],
            values[14],
            bulk,
            details,
            if details || !bulk { elapsed } else { 0 },
        );
        if previous != Some(stamp) || screen.needs_resize() {
            page = if bulk {
                bulk_page(lib, values, elapsed, details)
            } else {
                ncm_page(lib, values, elapsed)
            };
            page.theme = theme;
            if !screen.show_page(&page)
                && !screen.print_console(&format!("\x1b[2J\x1b[H{}\n", fallback(&page)))
            {
                return Next::Exit;
            }
            previous = Some(stamp);
        }
        let ready = page
            .link
            .as_ref()
            .is_some_and(|v| v.phase == artemis_display::LinkPhase::Ready);
        match screen.next_continuing(&mut page) {
            Some(Action::Buttons(u64::MAX)) => return Next::Exit,
            Some(Action::Back) => return Next::Stop,
            Some(Action::Activate(0)) => return if ready { Next::Connect } else { Next::Stop },
            Some(Action::Buttons(keys)) => match physical_command(keys, lib) {
                Command::Accept if ready => return Next::Connect,
                Command::Back | Command::Save | Command::Accept => return Next::Stop,
                // The standard X shortcut maps to Delete on a settings list.
                Command::Delete if bulk => details = !details,
                _ => std::thread::sleep(Duration::from_millis(8)),
            },
            _ => std::thread::sleep(Duration::from_millis(8)),
        }
    }
}
