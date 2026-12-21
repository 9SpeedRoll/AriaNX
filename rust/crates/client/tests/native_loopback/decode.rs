//! Exercise the actual playback adapters without opening audio or video devices.
use crate::{session, Protocol};
use artemis_audio::{
    opus::OpusDecoder,
    stream::{AudioStatus, StreamAudio},
    Output, Result, Sink, Write,
};
use artemis_playback::{channel, Options, Player};
use std::sync::mpsc::{self, Sender};

// A valid 10 ms packet can't fit the negotiated 5 ms Opus buffer.
const LONG_PACKET: &[u8] = &[0xf4, 0xff, 0xfe];
const TONE: &[u8] = include_bytes!("tone.opuspacket");

struct Capture(Sender<Vec<i16>>);
impl Sink for Capture {
    fn output(&self) -> Output {
        Output::sdl(2)
    }
    fn queued_frames(&mut self) -> Result<usize> {
        Ok(0)
    }
    fn write(&mut self, pcm: &[i16]) -> Result<Write> {
        self.0
            .send(pcm.to_vec())
            .map_err(|_| artemis_audio::Error::Device("PCM capture closed"))?;
        Ok(Write::Queued)
    }
    fn clear(&mut self) -> Result<()> {
        Ok(())
    }
}

pub fn verify(host: &crate::Host, protocol: Protocol) {
    let (video, rx) = channel(4).unwrap();
    let mut player = Player::threaded(
        rx,
        Options {
            threads: 1,
            ..Options::default()
        },
    )
    .unwrap();
    let (tx, pcm) = mpsc::channel();
    let (audio, control) = StreamAudio::new(100, move |config| {
        Ok((OpusDecoder::new(config)?, Capture(tx)))
    });
    let mut recovered = false;
    let mut picture = None;
    let mut heard_tone = false;
    session(host, protocol, video, audio, || {
        if let AudioStatus::Failed(error) = control.status() {
            panic!("audio worker failed: {error}");
        }
        if let Some(frame) = player.pump_scheduled().unwrap() {
            assert!(player.can_redraw(&frame));
            if picture.is_none() {
                let image = frame.frame.to_nv12(false).unwrap();
                let layout = image.layout();
                assert_eq!((layout.width, layout.height), (1280, 720));
                assert!(image.luma().iter().all(|&y| y == 16));
                assert!(image.chroma().iter().all(|&c| c == 128));
            }
            if recovered {
                picture = Some(frame);
            } else {
                // Simulate an unusable surface. The next IDR resynchronizes
                // the same decoder and the old picture becomes stale.
                player.request_idr();
                assert!(!player.can_redraw(&frame));
                recovered = true;
            }
        }
        if control.diagnostics().decode_errors == 0 {
            return Some(LONG_PACKET);
        }
        for samples in pcm.try_iter() {
            assert_eq!(samples.len(), 2 * 240);
            heard_tone |= samples
                .as_chunks::<2>()
                .0
                .iter()
                .any(|pair| pair[0] != 0 && pair[1] != 0);
        }
        let live = picture.as_ref().is_some_and(|p| player.can_redraw(p));
        (!(heard_tone && live)).then_some(TONE)
    });
    let stats = control.diagnostics();
    assert!(stats.decode_errors > 0 && stats.packets > stats.decode_errors);
    assert_eq!(stats.driver_errors, 0);
    assert_eq!(control.status(), AudioStatus::Stopped);
    assert!(!player.can_redraw(&picture.unwrap()));
    assert!(player.pump_scheduled().unwrap().is_none());
    assert!(player.backend().is_some());
    player.shutdown_with_pump(|| {});
}
