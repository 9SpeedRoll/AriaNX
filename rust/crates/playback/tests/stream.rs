#![cfg(feature = "stream")]
use artemis_playback::channel;
use artemis_stream::{DecodeResult, DecodeUnit, Fragment, VideoFormat, VideoRenderer, H264};

fn format() -> VideoFormat {
    VideoFormat {
        format: H264,
        width: 32,
        height: 24,
        fps: 5,
    }
}

fn submit(tx: &impl VideoRenderer, idr: bool, bytes: &[u8], pts: u64) -> DecodeResult {
    tx.submit(DecodeUnit {
        number: pts as i32,
        idr,
        host_latency_tenths_ms: 0,
        receive_us: 0,
        enqueue_us: 0,
        presentation_us: pts,
        rtp_timestamp: 0,
        hdr: false,
        color_space: 0,
        fragments: &[
            Fragment {
                kind: 1,
                bytes: &bytes[..2],
            },
            Fragment {
                kind: 0,
                bytes: &bytes[2..],
            },
        ],
    })
}

#[test]
fn callback_buffers_are_owned_and_cleanup_invalidates_pending_packets() {
    let (tx, mut rx) = channel(2).unwrap();
    assert_eq!(tx.capabilities() >> 24, 4);
    assert_ne!(
        tx.setup(VideoFormat {
            format: 0x10001,
            ..format()
        }),
        0
    );
    assert_eq!(tx.setup(format()), 0);
    tx.start();
    let mut data = *b"abcdef";
    assert!(matches!(
        submit(&tx, false, &data, 123),
        DecodeResult::NeedIdr
    ));
    assert!(matches!(submit(&tx, true, &data, 123), DecodeResult::Ok));
    data.fill(0);
    let packet = rx.pop().unwrap();
    assert_eq!(packet.bytes, b"abcdef");
    assert_eq!(packet.presentation_us, 123);
    assert!(matches!(submit(&tx, false, &data, 124), DecodeResult::Ok));
    tx.stop();
    tx.cleanup();
    assert!(rx.pop().is_none());
    assert!(!rx.is_current(packet.generation));
    assert!(matches!(
        submit(&tx, true, &data, 125),
        DecodeResult::NeedIdr
    ));
}

#[cfg(feature = "ffmpeg")]
#[test]
fn decode_failure_discards_deltas_and_recovers_at_an_idr() {
    use artemis_playback::{Options, Player};
    let (tx, rx) = channel(2).unwrap();
    let mut player = Player::new(rx, Options::default());
    assert_eq!(tx.setup(format()), 0);
    tx.start();
    assert!(matches!(submit(&tx, true, b"invalid", 1), DecodeResult::Ok));
    assert!(matches!(submit(&tx, false, b"delta", 2), DecodeResult::Ok));
    assert!(player.pump().is_err());
    assert!(player.pump().unwrap().is_none());
    assert!(matches!(
        submit(&tx, false, b"delta", 3),
        DecodeResult::NeedIdr
    ));
    let idr = &include_bytes!("../../decoder/tests/data/test.h264")[..486];
    assert!(matches!(submit(&tx, true, idr, 4), DecodeResult::Ok));
    let mut frames = player.pump().unwrap().unwrap();
    frames.extend(player.finish().unwrap());
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].presentation_us, Some(4));
    assert!(matches!(submit(&tx, true, idr, 5), DecodeResult::Ok));
    player.pump().unwrap();
    assert!(player.backend().is_some());
    tx.stop();
    assert!(player.pump().unwrap().is_none());
    assert!(player.backend().is_none());
}

#[cfg(feature = "ffmpeg")]
#[test]
fn owner_decodes_borrowed_callbacks_in_display_order_and_keeps_nv12_after_stop() {
    use artemis_decoder::Backend;
    use artemis_playback::{Options, Player};
    const STREAM: &[u8] = include_bytes!("../../decoder/tests/data/test.h264");
    const EXPECTED: &[u8] = include_bytes!("../../decoder/tests/data/expected.nv12");
    let (tx, rx) = channel(3).unwrap();
    let mut player = Player::new(
        rx,
        Options {
            threads: 1,
            low_delay: false,
            ..Options::default()
        },
    );
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                assert_eq!(tx.setup(format()), 0);
                tx.start();
                for (packet, pts) in [
                    (&STREAM[..486], 0),
                    (&STREAM[486..575], 2),
                    (&STREAM[575..], 1),
                ] {
                    assert!(matches!(
                        submit(&tx, pts == 0, packet, pts),
                        DecodeResult::Ok
                    ));
                }
            })
            .join()
            .unwrap();
    });
    let mut pictures = Vec::new();
    while let Some(batch) = player.pump().unwrap() {
        pictures.extend(batch);
    }
    assert_eq!(player.backend(), Some(Backend::Software));
    assert!(pictures.len() < 3);
    pictures.extend(player.finish().unwrap());
    assert_eq!(pictures.len(), 3);
    assert!(player.is_current(&pictures[0]));
    tx.stop();
    assert!(!player.is_current(&pictures[0]));
    drop(player);
    for (i, picture) in pictures.iter().enumerate() {
        assert_eq!(picture.presentation_us, Some(i as u64));
        assert_eq!(picture.image.luma(), &EXPECTED[i * 1152..i * 1152 + 768]);
        assert_eq!(
            picture.image.chroma(),
            &EXPECTED[i * 1152 + 768..(i + 1) * 1152]
        );
    }
}
