#![cfg(feature = "stream")]

use artemis_audio::{
    stream::{AudioControl, AudioStatus, StreamAudio},
    Decoder, Error, OpusConfig, Output, Result, Sink, Write,
};
use artemis_stream::{AudioRenderer, OpusConfig as Wire, STEREO, SURROUND_51, SURROUND_71};
use std::{
    sync::mpsc::{self, Receiver, Sender},
    thread::{self, ThreadId},
    time::Duration,
};

fn wire(channels: i32) -> Wire {
    Wire {
        sample_rate: 48000,
        channel_count: channels,
        streams: if channels == 2 { 1 } else { 4 },
        coupled_streams: if channels == 2 { 1 } else { 2 },
        samples_per_frame: 240,
        mapping: if channels == 2 {
            [0, 1, 255, 255, 255, 255, 255, 255]
        } else {
            [0, 4, 1, 2, 3, 5, 255, 255]
        },
    }
}

struct FakeDecoder(OpusConfig);
impl Decoder for FakeDecoder {
    fn config(&self) -> &OpusConfig {
        &self.0
    }
    fn decode(&mut self, packet: &[u8], pcm: &mut [i16]) -> Result<usize> {
        match packet {
            [] => pcm.fill(200),
            [0xff] => return Err(Error::Opus(-4)),
            [n] => pcm.fill(i16::from(*n) * 100),
            _ => return Err(Error::InvalidFrame),
        }
        Ok(self.0.samples_per_frame)
    }
    fn reset(&mut self) -> Result<()> {
        Ok(())
    }
}

enum Behavior {
    Healthy,
    WriteError,
    BrokenEvent,
    RestartThenFail,
}

use Behavior::*;

struct FakeSink {
    owner: ThreadId,
    output: Output,
    tx: Sender<Vec<i16>>,
    block: Option<Receiver<()>>,
    behavior: Behavior,
}

impl Drop for FakeSink {
    fn drop(&mut self) {
        assert_eq!(self.owner, thread::current().id());
    }
}

impl Sink for FakeSink {
    fn output(&self) -> Output {
        self.output
    }
    fn queued_frames(&mut self) -> Result<usize> {
        Ok(0)
    }
    fn write(&mut self, pcm: &[i16]) -> Result<Write> {
        assert_eq!(self.owner, thread::current().id());
        self.tx.send(pcm.to_vec()).unwrap();
        if let Some(rx) = self.block.take() {
            rx.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        match self.behavior {
            Healthy => Ok(Write::Queued),
            BrokenEvent => Ok(Write::Busy),
            WriteError => Err(Error::Device("disconnected")),
            RestartThenFail => {
                self.behavior = WriteError;
                Ok(Write::Restarted)
            }
        }
    }
    fn wait_frame(&mut self) -> Result<()> {
        assert!(matches!(self.behavior, BrokenEvent) && self.output == Output::Audren);
        Err(Error::Device("Audren frame wait failed"))
    }
    fn clear(&mut self) -> Result<()> {
        Ok(())
    }
}

fn fake(
    output: Output,
    behavior: Behavior,
    block: Option<Receiver<()>>,
) -> (StreamAudio, AudioControl, Receiver<Vec<i16>>) {
    let (tx, rx) = mpsc::channel();
    let (audio, ui) = StreamAudio::new(50, move |config| {
        let expected = wire(config.channels() as i32);
        assert_eq!(&config.mapping, &expected.mapping[..config.channels()]);
        Ok((
            FakeDecoder(config),
            FakeSink {
                owner: thread::current().id(),
                output,
                tx,
                behavior,
                block,
            },
        ))
    });
    (audio, ui, rx)
}

fn next(rx: &Receiver<Vec<i16>>) -> Vec<i16> {
    rx.recv_timeout(Duration::from_secs(3)).unwrap()
}

#[test]
fn suspend_during_start_or_playback_rejects_late_audio_and_joins_once() {
    for started in [false, true] {
        let (audio, ui, rx) = fake(Output::sdl(2), Healthy, None);
        if started {
            assert_eq!(audio.init(STEREO, wire(2)), 0);
            audio.start();
            audio.play(Some(&[4]));
            assert_eq!(next(&rx), vec![200; 480]);
        }
        ui.request_stop();
        ui.request_stop();
        if !started {
            assert_ne!(audio.init(STEREO, wire(2)), 0);
        }
        audio.play(Some(&[9]));
        audio.stop();
        audio.cleanup();
        assert_eq!(ui.status(), AudioStatus::Stopped);
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn lifecycle_and_volume_from_ui() {
    let (audio, ui, rx) = fake(Output::sdl(2), Healthy, None);
    assert_eq!(ui.status(), AudioStatus::Waiting);
    audio.play(Some(&[9]));
    assert_eq!(audio.init(STEREO, wire(2)), 0);
    assert_eq!(ui.status(), AudioStatus::Ready);
    audio.play(Some(&[9]));
    audio.start();
    assert_eq!(ui.status(), AudioStatus::Playing);
    let mut packet = [4];
    audio.play(Some(&packet));
    packet[0] = 7;
    assert_eq!(next(&rx), vec![200; 480]);
    ui.set_volume(700);
    assert_eq!(ui.volume(), 500);
    audio.play(None);
    assert_eq!(next(&rx), vec![1000; 480]);
    ui.set_volume(0);
    audio.play(Some(&[0xff]));
    audio.play(Some(&packet));
    assert_eq!(next(&rx), vec![0; 480]);
    audio.stop();
    audio.play(None);
    audio.cleanup();
    audio.cleanup();
    assert_eq!(ui.status(), AudioStatus::Stopped);
    assert!(!ui.shutdown_requested());
    assert!(rx.recv().is_err());
    let stats = ui.diagnostics();
    assert_eq!(
        (stats.missing, stats.packets, stats.decode_errors),
        (1, 3, 1)
    );
}

#[test]
fn surround_loss_is_concealed_before_audren_downmix() {
    let (audio, ui, rx) = fake(Output::Audren, Healthy, None);
    assert_eq!(audio.init(SURROUND_51, wire(6)), 0);
    audio.start();
    audio.play(None);
    audio.play(Some(&[1]));
    audio.play(Some(&[1]));
    let block = next(&rx);
    // PLC samples are 200 on all six channels. The mix omits the LFE.
    assert_eq!(&block[..480], &[241; 480]);
    assert_eq!(&block[480..], &[120; 720]);
    drop(audio);
    assert_eq!(ui.diagnostics().missing, 1);
    assert_eq!(ui.status(), AudioStatus::Stopped);
}

#[test]
fn invalid_negotiation_and_open_failure_do_not_require_cleanup() {
    for (layout, config) in [
        (STEREO, wire(6)),
        (SURROUND_51, wire(2)),
        (SURROUND_71, wire(8)),
        (
            STEREO,
            Wire {
                channel_count: -1,
                ..wire(2)
            },
        ),
        (
            STEREO,
            Wire {
                streams: 257,
                ..wire(2)
            },
        ),
        (
            STEREO,
            Wire {
                coupled_streams: -1,
                ..wire(2)
            },
        ),
        (
            STEREO,
            Wire {
                samples_per_frame: -1,
                ..wire(2)
            },
        ),
    ] {
        let (audio, ui) = StreamAudio::new::<FakeDecoder, FakeSink, _>(100, |_| {
            panic!("invalid negotiation opened a device")
        });
        assert_ne!(audio.init(layout, config), 0);
        assert_eq!(ui.status(), AudioStatus::Failed(Error::InvalidConfig));
        assert!(ui.shutdown_requested());
    }
    let (audio, ui) =
        StreamAudio::new::<FakeDecoder, FakeSink, _>(100, |_| Err(Error::Device("open failed")));
    assert_ne!(audio.init(STEREO, wire(2)), 0);
    drop(audio);
    assert_eq!(
        ui.status(),
        AudioStatus::Failed(Error::Device("open failed"))
    );
}

#[test]
fn cleanup_before_start_and_failure_during_play() {
    let (audio, _, rx) = fake(Output::sdl(2), Healthy, None);
    assert_eq!(audio.init(STEREO, wire(2)), 0);
    audio.cleanup();
    assert!(rx.recv().is_err());
    let (audio, ui, rx) = fake(Output::sdl(2), WriteError, None);
    assert_eq!(audio.init(STEREO, wire(2)), 0);
    audio.start();
    audio.play(Some(&[1]));
    next(&rx);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(3)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    assert!(ui.shutdown_requested());
    audio.stop();
    audio.cleanup();
    assert_eq!(
        ui.status(),
        AudioStatus::Failed(Error::Device("disconnected"))
    );
    assert_eq!(ui.diagnostics().driver_errors, 1);
}

#[test]
fn audren_failed_restart_reaches_the_stream_owner_and_survives_cleanup() {
    let (audio, ui, rx) = fake(Output::Audren, RestartThenFail, None);
    assert_eq!(audio.init(STEREO, wire(2)), 0);
    audio.start();
    // Five 240-frame packets form two 600-frame waves. The first recovers
    // the voice, then the shim reports that the fresh pool also stalled.
    for _ in 0..5 {
        audio.play(Some(&[1]));
    }
    for _ in 0..2 {
        assert_eq!(next(&rx).len(), 600 * 2);
    }
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(3)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    assert!(ui.shutdown_requested());
    audio.stop();
    audio.cleanup();
    assert_eq!(
        ui.status(),
        AudioStatus::Failed(Error::Device("disconnected"))
    );
    let stats = ui.diagnostics();
    assert_eq!(
        (stats.restarts, stats.driver_errors, stats.drops),
        (1, 1, 0)
    );
}

#[test]
fn audren_wait_failure_requests_shutdown_instead_of_retrying() {
    let (audio, ui, rx) = fake(Output::Audren, BrokenEvent, None);
    assert_eq!(audio.init(STEREO, wire(2)), 0);
    audio.start();
    for _ in 0..3 {
        audio.play(Some(&[1]));
    }
    // One 600-frame wave is attempted. The event failure must end playback
    // immediately, with no retry of the wave and no stale data on cleanup.
    assert_eq!(next(&rx).len(), 600 * 2);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(3)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    audio.cleanup();
    assert!(ui.shutdown_requested());
    assert_eq!(
        ui.status(),
        AudioStatus::Failed(Error::Device("Audren frame wait failed"))
    );
    let stats = ui.diagnostics();
    assert_eq!((stats.driver_errors, stats.drops, stats.waits), (1, 0, 0));
}

#[test]
fn bounded_queue_drops_excess_during_device_stall() {
    let (resume, blocked) = mpsc::channel();
    let (audio, ui, rx) = fake(Output::sdl(2), Healthy, Some(blocked));
    assert_eq!(audio.init(STEREO, wire(2)), 0);
    audio.start();
    audio.play(Some(&[1]));
    next(&rx);
    for _ in 0..10 {
        audio.play(Some(&[2]));
    }
    assert_eq!(ui.diagnostics().drops, 4);
    resume.send(()).unwrap();
    thread::scope(|scope| {
        scope.spawn(|| audio.cleanup());
        scope.spawn(|| audio.stop());
    });
    assert_eq!(ui.status(), AudioStatus::Stopped);
}
