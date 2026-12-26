//! Back requests cancellation. A slow worker retains its buffers until it exits.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Next {
    Exit,
    Stop,
    Connect,
}

#[cfg(target_os = "horizon")]
pub(super) fn run(lib: &Library, screen: &mut impl Surface) -> Next {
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
    let next = drive(lib, screen, || {
        let mut values = [0; 16];
        // SAFETY: both native probes write sixteen u32 values synchronously.
        unsafe { artemis_usb_status(values.as_mut_ptr()) };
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

pub(super) fn drive(
    lib: &Library,
    screen: &mut impl Surface,
    snapshot: impl Fn() -> [u32; 16],
) -> Next {
    let back = if lib.settings.stream.swap_ui_ab {
        "A"
    } else {
        "B"
    };
    let started = std::time::Instant::now();
    let mut previous = None;
    let mut page = Page::rows("USB display link", ["Stop test"]);
    loop {
        let values = snapshot();
        let elapsed = started.elapsed().as_secs();
        let ready = values[15] == 1 && values[5] != 0 && values[14] == 0 && values[6] == 0;
        // A busy relay can change counters thousands of times per second.
        let stamp = (ready, values[0], values[6], values[14], elapsed);
        if previous != Some(stamp) || screen.needs_resize() {
            let [state, request, rx, tx, invalid, port, error, line, leased, stage, index, value, failures, resets, stopped, bulk] =
                values;
            let message = if error != 0 {
                format!("USB error {error:08X} at line {line}. Unplug the cable and stop the test.")
            } else if bulk == 0 && failures != 0 {
                ncm_status(state, stage, failures).into()
            } else if stopped == 2 {
                "Previous USB test is still stopping. Unplug the cable.".into()
            } else if stopped != 0 {
                "USB test stopped after reset or disconnect. Go back to retry.".into()
            } else if ready {
                "Aria Link is ready. Verify the PC and pair with your usual PIN.".into()
            } else if bulk != 0 && request != 0 {
                format!("USB relay socket error {request}. Stop other relays and retry.")
            } else if bulk != 0 && invalid != 0 {
                "Link failed. Check the app versions and close other port relays.".into()
            } else if bulk != 0 {
                match (state, tx) {
                    (_, 1..) => {
                        "Waiting for Aria Link. Close the test tool and open the portable app."
                    }
                    (5, _) => "USB connected. Open Aria Link on the PC.",
                    _ => "Connect the Switch directly to the host with a USB data cable.",
                }
                .to_owned()
            } else if port != 0 {
                format!("Unpaired host found at 192.168.247.2:{port}")
            } else if leased != 0 {
                "PC connected. Run aria-compare ncm on the PC.".into()
            } else {
                ncm_status(state, stage, failures).into()
            };
            let rows = if bulk != 0 {
                [
                    if ready {
                        "Connect to PC".to_owned()
                    } else {
                        "Stop USB".to_owned()
                    },
                    message,
                    "Keep Aria Link running while you stream. Back stops USB.".into(),
                    format!("USB state {state}    AriaNX Bulk Probe    1209:0002"),
                    if ready {
                        format!("Streaming host HTTP port {port}")
                    } else {
                        "Windows uses WinUSB. Linux uses usbfs.".into()
                    },
                    format!("Received {rx}    Sent {tx}    Invalid {invalid}"),
                ]
            } else {
                [
                    "Stop test".to_owned(),
                    message,
                    "This test checks discovery only. It does not pair or stream.".into(),
                    format!("USB state {state}    NCM stage {stage}    Request {request:04X}"),
                    format!(
                        "Interface {index}    Value {value}    Missed SET_INTERFACE ACKs {failures}"
                    ),
                    format!("Received {rx}    Sent {tx}    Invalid {invalid}    Resets {resets}"),
                ]
            };
            let title = if ready {
                "USB display link"
            } else if bulk != 0 {
                "USB bulk probe"
            } else {
                "USB display link"
            };
            page = Page::rows(title, rows.iter().map(String::as_str));
            page.borealis_grey = lib.settings.global.theme == artemis_settings::Theme::BorealisGrey;
            page.switch_dark = lib.settings.global.theme == artemis_settings::Theme::SwitchDark;
            page.footer = format!("{back} Stop USB    Page active {elapsed}s");
            if !screen.show_page(&page)
                && !screen.print_console(&format!("\x1b[2J\x1b[H{}\n", console_page(&page)))
            {
                return Next::Exit;
            }
            previous = Some(stamp);
        }
        match screen.next(&mut page) {
            Some(Action::Buttons(u64::MAX)) => return Next::Exit,
            Some(Action::Back) => return Next::Stop,
            Some(Action::Activate(0)) => return if ready { Next::Connect } else { Next::Stop },
            Some(Action::Buttons(keys)) => match physical_command(keys, lib) {
                Command::Accept if ready => return Next::Connect,
                Command::Back | Command::Save | Command::Accept => return Next::Stop,
                _ => std::thread::sleep(Duration::from_millis(8)),
            },
            _ => std::thread::sleep(Duration::from_millis(8)),
        }
    }
}
