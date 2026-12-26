//! The USB worker lives only while this settings page is visible.
use super::*;

#[cfg(target_os = "horizon")]
pub(super) fn run(lib: &Library, screen: &mut impl Surface) -> bool {
    unsafe extern "C" {
        fn artemis_usb_start();
        fn artemis_usb_status(values: *mut u32);
        fn artemis_usb_stop();
    }
    struct Worker;
    impl Drop for Worker {
        fn drop(&mut self) {
            // SAFETY: the main thread is the sole owner and joins before leaving settings.
            unsafe { artemis_usb_stop() };
        }
    }
    // SAFETY: no other USB probe can run during this modal call.
    unsafe { artemis_usb_start() };
    let _worker = Worker;
    drive(lib, screen, || {
        let mut values = [0; 10];
        // SAFETY: the native snapshot writes ten u32 values synchronously.
        unsafe { artemis_usb_status(values.as_mut_ptr()) };
        values
    })
}

pub(super) fn drive(
    lib: &Library,
    screen: &mut impl Surface,
    snapshot: impl Fn() -> [u32; 10],
) -> bool {
    let back = if lib.settings.stream.swap_ui_ab {
        "A"
    } else {
        "B"
    };
    let mut previous = None;
    let mut page = Page::rows("USB display link", ["Stop test"]);
    loop {
        let values = snapshot();
        if previous != Some(values) || screen.needs_resize() {
            let [state, request, rx, tx, invalid, port, error, line, leased, stage] = values;
            let message = if error != 0 {
                format!("USB error {error:08X} at line {line}. Close other USB apps and retry.")
            } else if port != 0 {
                format!("Unpaired host found at 192.168.247.2:{port}")
            } else if leased != 0 {
                "PC connected. Start Aria Link on the PC.".into()
            } else if state == 5 {
                "USB configured. Waiting for the PC to request an address.".into()
            } else {
                "Connect the Switch directly to the PC with a USB data cable.".into()
            };
            let rows = [
                "Stop test".to_owned(),
                message,
                "This test checks discovery only. It does not pair or stream.".into(),
                format!("USB state {state}    NCM stage {stage}    Request {request:04X}"),
                format!("Received {rx}    Sent {tx}    Invalid {invalid}"),
            ];
            page = Page::rows("USB display link", rows.iter().map(String::as_str));
            page.borealis_grey = lib.settings.global.theme == artemis_settings::Theme::BorealisGrey;
            page.switch_dark = lib.settings.global.theme == artemis_settings::Theme::SwitchDark;
            page.footer = format!("{back} Stop test");
            if !screen.show_page(&page)
                && !screen.print_console(&format!("\x1b[2J\x1b[H{}\n", console_page(&page)))
            {
                return false;
            }
            previous = Some(values);
        }
        match screen.next(&mut page) {
            Some(Action::Buttons(u64::MAX)) => return false,
            Some(Action::Back | Action::Activate(0)) => return true,
            Some(Action::Buttons(keys))
                if matches!(
                    physical_command(keys, lib),
                    Command::Back | Command::Save | Command::Accept
                ) =>
            {
                return true
            }
            _ => std::thread::sleep(Duration::from_millis(8)),
        }
    }
}
