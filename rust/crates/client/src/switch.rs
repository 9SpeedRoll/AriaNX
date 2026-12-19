//! libnx owns the console, pad and socket services for the duration of this call.
use artemis_settings::{ProfileStore, Settings};
use std::ffi::c_char;

extern "C" {
    fn artemis_poll_input() -> u64;
}

const HOME: &str = "sdmc:/switch/Artemis-Switch";
const UP: u64 = 1 << 13;
const DOWN: u64 = 1 << 15;
const PLUS: u64 = 1 << 10;
const BACK: u64 = 1 << 1;

#[no_mangle]
pub extern "C" fn artemis_main(_argc: i32, _argv: *const *const c_char) -> i32 {
    let settings = Settings::load(HOME);
    let store = ProfileStore::load(HOME);
    let profiles = store.as_ref().map(|s| s.list()).unwrap_or_default();
    let mut selected = store
        .as_ref()
        .ok()
        .and_then(ProfileStore::active)
        .and_then(|active| profiles.iter().position(|p| p.id == active.id))
        .unwrap_or(0);
    let mut redraw = true;
    loop {
        if redraw {
            print!("\x1b[2J\x1b[H");
            println!("Artemis Switch  |  Rust preview\n");
            match &settings {
                Ok(settings) => println!("Saved hosts  {}", settings.hosts.len()),
                Err(_) => println!("Could not read settings.json"),
            }
            println!("Stream profiles  {}\n", profiles.len());
            if store.is_err() {
                println!("Could not read the stream profile library.");
            }
            let first = selected.saturating_sub(12);
            for (i, p) in profiles.iter().enumerate().skip(first).take(13) {
                let marker = if i == selected { ">" } else { " " };
                let name: String = p
                    .name
                    .chars()
                    .filter(|c| !c.is_control())
                    .map(|c| if c.is_ascii() { c } else { '?' })
                    .take(36)
                    .collect();
                println!("{marker} {name}");
            }
            if let Some(profile) = profiles.get(selected) {
                let (w, h) = profile.dimensions(1280, 720);
                println!(
                    "\nHandheld  {w}x{h}    {} fps    {} kbps    {:?}",
                    profile.fps, profile.bitrate_kbps, profile.video_codec
                );
                if h >= 1440 {
                    println!("High resolutions may cause lag.");
                }
            }
            println!("\nD-pad  Browse profiles       B / +  Exit");
            redraw = false;
        }
        // SAFETY: the platform initializes pad and console before artemis_main,
        // and destroys them only after this function returns on the same thread.
        let keys = unsafe { artemis_poll_input() };
        if keys == u64::MAX || keys & (PLUS | BACK) != 0 {
            break;
        }
        if !profiles.is_empty() && keys & (UP | DOWN) != 0 {
            selected = if keys & UP != 0 {
                (selected + profiles.len() - 1) % profiles.len()
            } else {
                (selected + 1) % profiles.len()
            };
            redraw = true;
        }
    }
    0
}
