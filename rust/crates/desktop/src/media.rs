use crate::{
    sdl::{Event, Window},
    ui::Ui,
};
use artemis_audio::stream::StreamAudio;
use artemis_client::{
    connection::{Command, Connection, Request},
    control::{Connected, Result},
    desktop::Desktop,
};
use artemis_display::Page;
use artemis_host::App;
use artemis_input::{Button, Input};
use artemis_pad::{stream_input, usb_to_vk, Pads};
use artemis_playback::{Options, Player};
use artemis_settings::Profile;
use artemis_video::presentation::ScaleMode;
use std::thread::sleep;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Pointer([bool; 3]);

impl Pointer {
    fn forward(
        &mut self,
        input: &mut Input,
        event: Event,
        now: u64,
        send: impl FnMut(artemis_input::Event) -> bool,
    ) -> bool {
        match event {
            Event::Key {
                code,
                down,
                mods,
                repeat: false,
            } => {
                if let Some(vk) = u8::try_from(code).ok().and_then(usb_to_vk) {
                    return input.keyboard.physical(vk, down, mods, send);
                }
            }
            Event::Button(code @ 1..=3, down) => {
                self.0[(code - 1) as usize] = down;
                return input.mouse.buttons(self.0, send);
            }
            Event::Motion(x, y) => {
                input.mouse.movement(x, y, send);
            }
            Event::Wheel(x, y) => {
                input.mouse.wheel(x, y, now, send);
            }
            _ => {}
        }
        true
    }
}

fn stream_page(ui: &mut Ui) -> Result<()> {
    let mut page = Page::rows(
        "Starting stream",
        [
            "Ctrl + Alt + Shift + Q    Disconnect",
            "LB + RB + Back + Start    Disconnect",
        ],
    );
    page.footer = "Esc  Cancel".into();
    ui.draw(&page)
}

pub enum End {
    Exit,
    Quit,
    Refresh,
}

pub fn play(
    ui: &mut Ui,
    host: Connected<Desktop>,
    app: App,
    profile: Profile,
    encrypted: bool,
    input_only: bool,
) -> Result<End> {
    stream_page(ui)?;
    let window: &Window = &ui.window;
    let mut pads = Pads::new(window);
    pads.mapping.deadzones = [profile.deadzone_left, profile.deadzone_right];
    let size = window.size()?;
    let request = Request {
        app,
        profile: profile.clone(),
        encrypted,
        screen: (size.width, size.height),
        controllers: pads.sample().len(),
    };
    let (renderer, receiver) =
        artemis_playback::channel(profile.frames_queue_size.clamp(1, 16) as usize)
            .ok_or("Invalid video queue length")?;
    let mut discard = None;
    let mut player = if input_only {
        discard = Some(receiver);
        None
    } else {
        Some(Player::new(
            receiver,
            Options {
                hardware: profile.use_hw_decoding,
                threads: profile.decoder_threads,
                low_delay: true,
                force_full: profile.force_full_range_video,
            },
        ))
    };
    let mode = match profile.scale_mode {
        artemis_settings::ScaleMode::Fit => ScaleMode::Fit,
        artemis_settings::ScaleMode::Fill => ScaleMode::Fill,
        artemis_settings::ScaleMode::Stretch => ScaleMode::Stretch,
    };
    let max_volume = if input_only {
        0
    } else if profile.volume_amplification {
        500
    } else {
        100
    };
    let (audio, control) = StreamAudio::sdl(profile.volume.clamp(0, max_volume) as u16);
    let mut conn = Connection::start(host, request, renderer, audio)?;
    let mut pointer = Pointer::default();
    let epoch = Instant::now();
    let mut last_frame = epoch;
    let mut connected = false;
    let mut focused = window.focused();
    let mut releasing = false;
    let mut retries = 0;
    let mut scratch = Vec::new();
    let send = |packet| conn.send(Command::Input(packet));

    let outcome: Result<bool> = (|| 'stream: loop {
        if let Some(code) = conn.terminated() {
            break Err(format!("Host ended the stream ({code})").into());
        }
        if conn.finished() {
            break Err("Stream stopped".into());
        }
        if control.shutdown_requested() {
            break Err("Audio device failed".into());
        }
        let now = epoch.elapsed().as_millis() as u64;
        for e in conn.events() {
            if focused {
                pads.feedback(e, profile.rumble_force, now);
            }
        }
        while let Some(e) = window.poll() {
            match e {
                Event::Quit => break 'stream Ok(false),
                Event::Key {
                    code: 41,
                    down: true,
                    ..
                }
                | Event::Gamepad(1)
                    if !connected =>
                {
                    break 'stream Ok(true)
                }
                Event::Key {
                    code: 20,
                    down: true,
                    mods,
                    ..
                } if mods & 7 == 7 => break 'stream Ok(true),
                Event::Key {
                    code: code @ (45 | 46),
                    down: true,
                    mods,
                    ..
                } if mods & 7 == 7 => {
                    let next = control.volume() as i32 + if code == 45 { -5 } else { 5 };
                    control.set_volume(next.clamp(0, max_volume) as u16);
                }
                Event::Focus(focus) => {
                    focused = focus;
                    if connected {
                        window.mouse(focus)?;
                        if !focus {
                            releasing = true;
                            pointer = Pointer::default();
                        }
                    }
                }
                _ if connected && focused && !releasing => {
                    releasing = !pointer.forward(&mut pads.input, e, now, |ev| {
                        stream_input(ev).is_some_and(send)
                    });
                    if releasing {
                        // A dropped down/up event must not leave held input on the host.
                        pointer = Pointer::default();
                    }
                }
                _ => {}
            }
        }
        if !connected {
            if conn.features().is_none() {
                sleep(Duration::from_millis(5));
                continue;
            }
            connected = true;
            last_frame = Instant::now();
            if focused {
                window.mouse(true)?;
            }
            if input_only {
                ui.status("Remote input connected")?;
            }
        }
        if releasing {
            releasing = !pads.pause(send);
        }
        if focused && !releasing {
            if pads.sample().iter().any(|s| {
                s.pad
                    .buttons
                    .matches([Button::Lb, Button::Rb, Button::Start, Button::Back].into())
            }) {
                break Ok(true);
            }
            pads.submit(now, false, send);
        }
        let Some(player) = player.as_mut() else {
            // Keep accepting video without decoding it or repeatedly requesting IDRs.
            if let Some(receiver) = discard.as_mut() {
                receiver.pop();
            }
            sleep(Duration::from_millis(4));
            continue;
        };
        match player.pump() {
            Ok(Some(batch)) => {
                for frame in batch {
                    if player.is_current(&frame) {
                        window.video(&frame.image, mode, &mut scratch, None)?;
                        retries = 0;
                        last_frame = Instant::now();
                    }
                }
            }
            Ok(None) => sleep(Duration::from_millis(2)),
            Err(_) if retries < 2 => retries += 1,
            Err(_) => break Err("Video decoder could not recover".into()),
        }
        if last_frame.elapsed() > Duration::from_secs(15) {
            break Err("Video stopped arriving".into());
        }
    })();
    let restored = window.mouse(false);
    for _ in 0..8 {
        if !connected || pads.disconnect(send) || conn.finished() {
            break;
        }
        sleep(Duration::from_millis(2));
    }
    let stopped = conn.stop();
    if matches!(outcome, Ok(false)) {
        return Ok(End::Exit);
    }
    if connected || outcome.is_err() {
        stopped?;
    }
    restored?;
    outcome?;
    Ok(
        if connected && !input_only && profile.terminate_app_on_disconnect {
            End::Quit
        } else {
            End::Refresh
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn focus_loss_releases_pressed_mouse_and_keys() {
        let mut input = Input::default();
        let mut pointer = Pointer::default();
        let mut sent = vec![];
        for event in [
            Event::Key {
                code: 4,
                down: true,
                mods: 0,
                repeat: false,
            },
            Event::Button(1, true),
        ] {
            assert!(pointer.forward(&mut input, event, 0, |e| {
                sent.push(e);
                true
            }));
        }
        assert!(input.disconnect(|e| {
            sent.push(e);
            true
        }));
        assert!(sent.iter().any(|e| matches!(
            e,
            artemis_input::Event::Key {
                code: 65,
                pressed: false,
                ..
            }
        )));
        assert!(sent
            .iter()
            .any(|e| matches!(e, artemis_input::Event::MouseButton { pressed: false, .. })));
    }
}
