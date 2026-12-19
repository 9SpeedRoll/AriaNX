use crate::{
    devices::{Devices, SdlPads},
    sdl::{Event, Window},
    ui::Ui,
};
use artemis_audio::stream::StreamAudio;
use artemis_client::{
    connection::{Connection, Request},
    control::{Connected, Result},
    controls::{Outcome, Queue, StreamMenu},
    desktop::Desktop,
    hosts::Library,
    playing_input::PlayingInput,
};
use artemis_display::{Layout, Page};
use artemis_host::App;
use artemis_pad::Pads;
use artemis_playback::{telemetry::Pacing, Options, Player};
use artemis_settings::{Profile, ZoomPan};
use artemis_video::presentation::{ScaleMode, Size};
use std::{
    cell::RefCell,
    thread::sleep,
    time::{Duration, Instant},
};

pub enum End {
    Exit,
    Quit,
    Refresh,
}

struct Video {
    player: Player,
    source: Size,
    scratch: Vec<u8>,
    pacing: Option<(bool, u32)>,
    retries: u8,
    last_frame: Instant,
}
impl Video {
    fn pump(
        &mut self,
        window: &Window,
        input: &PlayingInput<SdlPads<'_>>,
        menu: &mut StreamMenu,
        now: u64,
    ) -> Result<bool> {
        let live = menu.live();
        let pacing = (live.profile.low_latency_pacing, window.refresh());
        if self.pacing != Some(pacing) {
            self.player.set_pacing(
                if pacing.0 {
                    Pacing::LowLatency
                } else {
                    Pacing::Adaptive
                },
                pacing.1,
            );
            self.pacing = Some(pacing);
        }
        if !window.size()?.valid() {
            // A minimized window cannot produce a draw for the watchdog.
            self.last_frame = Instant::now();
        } else if self.last_frame.elapsed() > Duration::from_secs(15) {
            return Err("Video stopped arriving".into());
        }
        let full = live.profile.force_full_range_video;
        let scheduled = self.player.pump_scheduled();
        if self.player.is_live() {
            menu.observe(now, &self.player.metrics().snapshot, &Default::default());
        }
        let next = match scheduled {
            Ok(Some(next)) if self.player.is_live() => next,
            Ok(_) => return Ok(false),
            Err(_) => return self.retry(),
        };
        let Ok(image) = next.frame.to_nv12(full) else {
            self.player.recover();
            return self.retry();
        };
        let layout = image.layout();
        let size = Size::new(layout.width.try_into()?, layout.height.try_into()?);
        if !self.player.is_live() || !window.size()?.valid() {
            return Ok(false);
        }
        window.video(&image, input.mode, input.transform, &mut self.scratch, None)?;
        self.player.presented(next, false, Default::default(), None);
        self.source = size;
        self.last_frame = Instant::now();
        self.retries = 0;
        Ok(true)
    }
    fn retry(&mut self) -> Result<bool> {
        self.retries += 1;
        if self.retries > 2 {
            return Err("Video decoder could not recover".into());
        }
        Ok(false)
    }
}

fn volume(p: &Profile, input_only: bool) -> u16 {
    if input_only {
        0
    } else {
        p.volume
            .clamp(0, if p.volume_amplification { 500 } else { 100 }) as u16
    }
}

fn key_help() -> Page {
    let mut page = Page::rows(
        "Text input",
        [
            "Typing sends text directly to the host",
            "F9 or Esc    Return to game",
        ],
    );
    page.layout = Layout::Overlay;
    page.footer = "F9  Done".into();
    page
}

pub fn play(
    ui: &mut Ui,
    library: &mut Library,
    host: Connected<Desktop>,
    app: App,
    profile: Profile,
    encrypted: bool,
    input_only: bool,
) -> Result<End> {
    let mut page = Page::rows(
        "Starting stream",
        [
            "F10    Quick Actions",
            "F9    Type text",
            "Ctrl + Alt + Shift + Q    Disconnect",
            "LB + RB + Back + Start    Disconnect",
        ],
    );
    page.footer = "Esc  Cancel".into();
    ui.draw(&page)?;
    let window = &ui.window;
    let devices = RefCell::new(Devices::default());
    let pads = Pads::new(SdlPads {
        window,
        events: &devices,
    });
    let mut input = PlayingInput::new(pads, &library.settings, &profile);
    let size = window.size()?;
    let screen = (size.width, size.height);
    let mut menu = StreamMenu::new(&library.settings, &profile, &host);
    menu.configure(&app.name, library.home(), screen);
    menu.set_upscaling_supported(false);
    menu.set_quit_allowed(!input_only && host.info().paired);
    let request = Request {
        app,
        profile: profile.clone(),
        encrypted,
        screen,
        controllers: input.sample(0).controllers,
    };
    let (renderer, receiver) =
        artemis_playback::channel(profile.frames_queue_size.clamp(1, 16) as usize)
            .ok_or("Invalid video queue length")?;
    let mut discard = None;
    let mut video = if input_only {
        discard = Some(receiver);
        None
    } else {
        Some(Video {
            player: Player::new(
                receiver,
                Options {
                    hardware: profile.use_hw_decoding,
                    threads: profile.decoder_threads,
                    low_delay: true,
                    force_full: profile.force_full_range_video,
                },
            ),
            source: Size::default(),
            scratch: vec![],
            pacing: None,
            retries: 0,
            last_frame: Instant::now(),
        })
    };
    let (audio, control) = StreamAudio::sdl(volume(&profile, input_only));
    let mut conn = Connection::start(host, request, renderer, audio)?;
    let epoch = Instant::now();
    let mut connected = false;
    let mut focused = window.focused();
    let mut releasing = false;
    let mut typing = false;
    let mut visible = false;
    let mut updated = Instant::now();
    let mut overlay_dirty = false;
    let mut extra_volume = 0;
    let mut profile_volume = volume(&profile, input_only);
    let send = |packet| conn.input(packet);
    let outcome: Result<End> = (|| 'stream: loop {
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
        let screen = window.size()?;
        for _ in 0..64 {
            let Some(e) = window.poll() else { break };
            match e {
                Event::Quit => break 'stream Ok(End::Exit),
                Event::Redraw => overlay_dirty = true,
                Event::Focus(focus) => {
                    focused = focus;
                    if !focus {
                        if typing {
                            window.text(false)?;
                            typing = false;
                            overlay_dirty = true;
                        }
                        devices.borrow_mut().reset(visible);
                        releasing = connected;
                    }
                    window.mouse(focus && connected && !visible)?;
                }
                Event::Key {
                    code: 41,
                    down: true,
                    ..
                }
                | Event::Gamepad(1)
                    if !connected =>
                {
                    break 'stream Ok(End::Refresh)
                }
                Event::Key {
                    code: 20,
                    down: true,
                    mods,
                    ..
                } if mods & 7 == 7 => {
                    break 'stream Ok(
                        if connected
                            && !input_only
                            && menu.live().profile.terminate_app_on_disconnect
                        {
                            End::Quit
                        } else {
                            End::Refresh
                        },
                    )
                }
                _ if !connected || !focused || releasing => {}
                Event::Key {
                    code: 66,
                    down: true,
                    repeat: false,
                    ..
                } if !visible => {
                    typing = !typing;
                    window.text(typing)?;
                    devices.borrow_mut().reset(false);
                    releasing = true;
                    overlay_dirty = true;
                    break;
                }
                Event::Key {
                    code: 41,
                    down: true,
                    ..
                } if typing => {
                    window.text(false)?;
                    typing = false;
                    overlay_dirty = true;
                    break;
                }
                Event::Text(text) if typing => {
                    if !text.is_empty() && !conn.text(text.to_string()) {
                        return Err("Host text queue unavailable".into());
                    }
                }
                _ if typing => {}
                Event::Key {
                    code: 67,
                    down: true,
                    repeat: false,
                    ..
                } if !visible => {
                    menu.open();
                    devices.borrow_mut().reset(true);
                    break;
                }
                Event::Key {
                    code: code @ (45 | 46 | 19),
                    down: true,
                    mods,
                    repeat: false,
                } if mods & 7 == 7 => {
                    if code == 19 {
                        input.pinch = !input.pinch;
                    } else {
                        extra_volume = if code == 45 { -5 } else { 5 };
                    }
                }
                _ => {
                    if devices
                        .borrow_mut()
                        .apply(e, screen, menu.live().profile.swap_ui_ab)
                    {
                        break;
                    }
                }
            }
        }
        if !connected {
            if conn.features().is_none() {
                sleep(Duration::from_millis(5));
                continue;
            }
            connected = true;
            if let Some(v) = &mut video {
                v.last_frame = Instant::now();
            }
            if focused {
                window.mouse(true)?;
            }
            if input_only {
                ui.status("Remote input connected")?;
            }
        }
        if releasing {
            releasing = !input.pause(send);
        }
        let frame = video.as_ref().map(|v| v.source).unwrap_or_default();
        if focused && !typing && !releasing {
            let capture = input.sample(now);
            match menu.frame(&mut input, capture, &conn, now, frame, screen) {
                Outcome::Continue => {}
                Outcome::Disconnect { quit } => {
                    break Ok(if quit && !input_only {
                        End::Quit
                    } else {
                        End::Refresh
                    })
                }
                Outcome::Exit => break Ok(End::Exit),
            }
            if menu.visible() != visible {
                visible = menu.visible();
                window.mouse(!visible)?;
                devices.borrow_mut().reset(visible);
                overlay_dirty = true;
            }
            if menu.changes().count() > 0 {
                let current = volume(&menu.live().profile, input_only);
                if current != profile_volume {
                    control.set_volume(current);
                    profile_volume = current;
                }
                overlay_dirty = true;
            }
            if extra_volume != 0 && !input_only {
                let maximum = if menu.live().profile.volume_amplification {
                    500
                } else {
                    100
                };
                control.set_volume(
                    (i32::from(control.volume()) + extra_volume).clamp(0, maximum) as u16,
                );
                extra_volume = 0;
            }
        } else {
            // Do not forward gameplay or start rumble while focus is elsewhere.
            for _ in conn.events() {}
        }
        let redraw = overlay_dirty || visible && updated.elapsed() >= Duration::from_millis(50);
        if redraw {
            let panel = if typing {
                Some(key_help())
            } else {
                menu.page()
            };
            ui.overlay(panel.as_ref())?;
            updated = Instant::now();
            overlay_dirty = false;
        }
        let presented = if let Some(v) = &mut video {
            v.pump(window, &input, &mut menu, now)?
        } else {
            if let Some(receiver) = discard.as_mut() {
                receiver.pop();
            }
            false
        };
        if !presented {
            if redraw {
                if frame.valid() {
                    window.draw(frame, input.mode, input.transform, None)?;
                } else {
                    window.draw(
                        Size::new(1280, 720),
                        ScaleMode::Fit,
                        Default::default(),
                        None,
                    )?;
                }
            }
            sleep(Duration::from_millis(2));
        }
    })();
    if typing {
        let _ = window.text(false);
    }
    let restored = window.mouse(false);
    for _ in 0..8 {
        if !connected || input.disconnect(send) || conn.finished() {
            break;
        }
        sleep(Duration::from_millis(2));
    }
    let stopped = conn.stop();
    let remember = connected && !input_only && menu.live().profile.remember_zoom_pan;
    let mut closing = false;
    menu.shutdown(|| {
        if matches!(window.poll(), Some(Event::Quit)) {
            closing = true;
        }
    })?;
    if closing || matches!(outcome, Ok(End::Exit)) {
        return Ok(End::Exit);
    }
    if connected || outcome.is_err() {
        stopped?;
    }
    restored?;
    if remember {
        let t = input.transform;
        let zoom = ZoomPan {
            zoom: t.zoom,
            pan_x: t.pan[0],
            pan_y: t.pan[1],
        }
        .normalized();
        if zoom != library.settings.zoom_pan {
            let mut settings = library.settings.clone();
            settings.zoom_pan = zoom;
            settings.save(library.home())?;
            library.settings = settings;
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn input_only_always_muted_and_boost_is_opt_in() {
        let mut p = Profile {
            volume: 420,
            volume_amplification: false,
            ..Default::default()
        };
        assert_eq!(volume(&p, false), 100);
        p.volume_amplification = true;
        assert_eq!(volume(&p, false), 420);
        assert_eq!(volume(&p, true), 0);
    }
}
