//! Switch playback loop. Only the application thread acquires the default
//! window, touches HID or owns decoded frames.
use crate::{
    connection::{Command, Connection, Request},
    control::{Connected, Result},
    desktop::Desktop,
};
use artemis_audio::stream::StreamAudio;
use artemis_host::App;
use artemis_input::Button;
use artemis_pad::SwitchPads;
use artemis_playback::{Options, Player};
use artemis_render::Renderer;
use artemis_settings::Profile;
use artemis_video::presentation::{DisplayTransform, ScaleMode, Size};
use std::time::{Duration, Instant};

extern "C" {
    fn artemis_docked() -> bool;
    fn artemis_stream_tick() -> bool;
}

fn docked() -> bool {
    // SAFETY: libnx applet services remain active throughout this loop.
    unsafe { artemis_docked() }
}

struct Video {
    filters: artemis_video::upscaling::Filters,
    // Drop the renderer (including any fenced frame) before the decoder.
    display: Option<(Renderer, Size, bool)>,
    player: Player,
    retries: u8,
    mode: ScaleMode,
    transform: DisplayTransform,
    force_full: bool,
}

impl Video {
    fn pump(&mut self) -> Result<bool> {
        let frames = match self.player.pump_frames() {
            Ok(Some(frames)) => frames,
            Ok(None) => return Ok(false),
            Err(_) => return self.retry(),
        };
        let mut presented = false;
        for frame in frames {
            if !self.player.is_live() {
                break;
            }
            let size = Size::new(frame.width() as i32, frame.height() as i32);
            let tv = docked();
            if !matches!(&self.display, Some((_, old, was_tv)) if *old == size && *was_tv == tv) {
                self.display = None;
                let mut renderer =
                    Renderer::open(size, tv).map_err(|_| "Cannot open video display")?;
                renderer.set_filters(self.filters);
                self.display = Some((renderer, size, tv));
            }
            let (display, _, _) = self.display.as_mut().ok_or("Display unavailable")?;
            let direct = display
                .present_nvtegra(&frame, self.force_full, self.mode, self.transform)
                .map_err(|_| "Hardware presentation failed")?;
            if !direct {
                let Ok(image) = frame.to_nv12(self.force_full) else {
                    self.player.recover();
                    return self.retry();
                };
                let color = image.color.transform();
                display
                    .present(
                        image.luma(),
                        image.chroma(),
                        color.matrix,
                        color.offset,
                        self.mode,
                        self.transform,
                    )
                    .map_err(|_| "Video upload failed")?;
            }
            self.retries = 0;
            presented = true;
        }
        Ok(presented)
    }

    fn retry(&mut self) -> Result<bool> {
        self.retries += 1;
        if self.retries > 2 {
            return Err("Video decoder could not recover".into());
        }
        Ok(false)
    }
}

#[derive(PartialEq)]
pub enum End {
    Exit,
    Refresh,
    Quit,
}

pub fn play(
    host: Connected<Desktop>,
    app: App,
    profile: Profile,
    encrypted: bool,
    input_only: bool,
) -> Result<End> {
    let mut pads = SwitchPads::open().map_err(|_| "Controller setup failed")?;
    pads.mapping.deadzones = [profile.deadzone_left, profile.deadzone_right];
    pads.input.controllers.motion.enabled = profile.forward_motion;
    pads.input.controllers.motion.allow_console = profile.console_motion_fallback;
    let screen = if docked() { (1920, 1080) } else { (1280, 720) };
    let request = Request {
        app,
        profile: profile.clone(),
        encrypted,
        screen,
        controllers: pads.sample().len(),
    };
    let (renderer, receiver) =
        artemis_playback::channel(profile.frames_queue_size.clamp(1, 16) as usize)
            .ok_or("Invalid video queue length")?;
    let mut video = Video {
        filters: artemis_render::profile_filters(
            profile.upscaling_mode,
            profile.fsr_preset,
            profile.rcas,
            profile.rcas_strength,
            profile.dithering,
            profile.dithering_strength,
        ),
        display: None,
        player: Player::new(
            receiver,
            Options {
                hardware: profile.use_hw_decoding,
                threads: profile.decoder_threads,
                low_delay: true,
                force_full: profile.force_full_range_video,
            },
        ),
        retries: 0,
        mode: match profile.scale_mode {
            artemis_settings::ScaleMode::Fit => ScaleMode::Fit,
            artemis_settings::ScaleMode::Fill => ScaleMode::Fill,
            artemis_settings::ScaleMode::Stretch => ScaleMode::Stretch,
        },
        transform: DisplayTransform::default(),
        force_full: profile.force_full_range_video,
    };
    let volume = if input_only {
        0
    } else {
        profile.volume.clamp(
            0,
            if profile.volume_amplification {
                500
            } else {
                100
            },
        ) as u16
    };
    let (audio, control) = StreamAudio::audren(volume);
    let mut connection = Connection::start(host, request, renderer, audio)?;
    let epoch = Instant::now();
    let mut connected = false;
    let mut last_frame = Instant::now();
    let mut disconnect = false;
    println!("\x1b[2J\x1b[HStarting stream...    B  Cancel\nL + R + Minus + Plus  Disconnect");
    let outcome: Result<bool> = (|| loop {
        // SAFETY: only the UI thread advances the applet loop. The console is
        // suspended by Renderer when it takes the window for presentation.
        if !unsafe { artemis_stream_tick() } {
            break Ok(false);
        }
        if connection.finished() {
            break Err("Stream startup or input failed".into());
        }
        if let Some(code) = connection.terminated() {
            break Err(format!("Host ended the stream ({code})").into());
        }
        if control.shutdown_requested() {
            break Err("Audio device failed".into());
        }
        let now = epoch.elapsed().as_millis() as u64;
        for event in connection.events() {
            pads.feedback(event, profile.rumble_force, now);
        }
        let samples = pads.sample();
        let close = samples.iter().any(|s| {
            s.pad
                .buttons
                .matches([Button::Lb, Button::Rb, Button::Start, Button::Back].into())
        });
        if close {
            disconnect = connected;
            break Ok(true);
        }
        if connection.features().is_none() {
            if samples.iter().any(|s| s.pad.buttons.has(Button::B)) {
                break Ok(true);
            }
            std::thread::sleep(Duration::from_millis(8));
            continue;
        }
        if !connected {
            connected = true;
            last_frame = Instant::now();
            if input_only {
                println!("Remote input connected");
            }
        }
        pads.submit(now, false, |packet| connection.send(Command::Input(packet)));
        if !input_only && video.pump()? {
            last_frame = Instant::now();
        } else {
            if !input_only && last_frame.elapsed() > Duration::from_secs(15) {
                break Err("Video stopped arriving".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    })();

    pads.disconnect(|packet| connection.send(Command::Input(packet)));
    let stopped = connection.stop();
    drop(video);
    drop(pads);
    // The renderer retains the complete mapping while the GPU still owns
    // a frame. Do not resume the text console or open another swapchain.
    let deadline = Instant::now() + Duration::from_secs(1);
    while !Renderer::recover_display() {
        // SAFETY: on the application thread and before libnx teardown.
        if Instant::now() >= deadline || !unsafe { artemis_stream_tick() } {
            return Ok(End::Exit);
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    if outcome.as_ref().is_ok_and(|resume| !*resume) {
        return Ok(End::Exit);
    }
    if outcome.is_err() || connected {
        stopped?;
    }
    outcome?;
    Ok(
        if disconnect && profile.terminate_app_on_disconnect && !input_only {
            End::Quit
        } else {
            End::Refresh
        },
    )
}
