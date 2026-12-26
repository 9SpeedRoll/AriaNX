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
fn switch_burst_room_preserves_depth_and_requires_an_idr_after_real_overflow() {
    use artemis_playback::switch_channel;
    assert!(switch_channel(0).is_none() && switch_channel(17).is_none());
    for (depth, capacity) in [(1, 6), (2, 7), (3, 8), (5, 10), (16, 16)] {
        let (tx, mut rx) = switch_channel(depth).unwrap();
        assert_eq!(tx.setup(format()), 0);
        tx.start();
        assert!(matches!(submit(&tx, true, b"IDR", 1), DecodeResult::Ok));
        let first = rx.pop().unwrap();
        assert_eq!(usize::from(first.config.queue_depth), depth);
        for n in 0..capacity {
            assert!(matches!(
                submit(&tx, false, b"delta", n + 2),
                DecodeResult::Ok
            ));
        }
        assert!(rx.is_current(first.generation));
        assert_eq!(rx.metrics().pending_packets as u64, capacity);
        assert!(matches!(
            submit(&tx, false, b"delta", 30),
            DecodeResult::NeedIdr
        ));
        assert!(!rx.is_current(first.generation));
        assert_eq!(rx.metrics().discarded_packets, capacity);
        assert!(rx.pop().is_none());
        assert!(matches!(
            submit(&tx, false, b"delta", 31),
            DecodeResult::NeedIdr
        ));
        assert!(matches!(submit(&tx, true, b"IDR", 32), DecodeResult::Ok));
        assert_eq!(rx.pop().unwrap().number, 32);
    }
}

#[test]
fn switch_4k_still_rejects_a_fragmented_unit_at_one_mebibyte() {
    use artemis_decoder::MAX_PACKET_BYTES;
    let (tx, mut rx) = artemis_playback::switch_channel(1).unwrap();
    assert_eq!(
        tx.setup(VideoFormat {
            width: 3840,
            height: 2160,
            fps: 60,
            ..format()
        }),
        0
    );
    tx.start();
    let data = vec![7; MAX_PACKET_BYTES];
    let valid = &data[..MAX_PACKET_BYTES - 1];
    assert!(matches!(submit(&tx, true, valid, 1), DecodeResult::Ok));
    let first = rx.pop().unwrap();
    assert_eq!(first.bytes, valid);
    assert!(matches!(
        submit(&tx, false, &data, 2),
        DecodeResult::NeedIdr
    ));
    assert!(!rx.is_current(first.generation));
    assert!(rx.pop().is_none());
    assert!(matches!(submit(&tx, true, valid, 3), DecodeResult::Ok));
}

#[test]
fn only_slice_workers_request_split_frames_and_other_capabilities_stay_intact() {
    let (tx, _rx) = artemis_playback::switch_channel(2).unwrap();
    let single = tx.capabilities();
    let split = tx.with_slice_threads(true).capabilities();
    assert_eq!(single >> 24, 1);
    assert_eq!(split >> 24, 4);
    assert_eq!(single & 0xffffff, split & 0xffffff);
}

#[test]
fn callback_buffers_are_owned_and_cleanup_invalidates_pending_packets() {
    let (tx, mut rx) = channel(2).unwrap();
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
fn decode_failure_is_terminal_and_requires_a_new_player() {
    use artemis_playback::{Options, Player};
    let (tx, rx) = channel(2).unwrap();
    let mut player = Player::new(rx, Options::default());
    assert_eq!(tx.setup(format()), 0);
    tx.start();
    assert!(matches!(submit(&tx, true, b"invalid", 1), DecodeResult::Ok));
    assert!(matches!(submit(&tx, false, b"delta", 2), DecodeResult::Ok));
    assert!(player.pump().is_err());
    assert!(!player.is_live());
    assert!(player.pump().is_err());
    assert!(matches!(
        submit(&tx, false, b"delta", 3),
        DecodeResult::NeedIdr
    ));
    let idr = &include_bytes!("../../decoder/tests/data/test.h264")[..486];
    assert!(matches!(submit(&tx, true, idr, 4), DecodeResult::Ok));
    assert!(player.pump().is_err());
    assert!(!player.is_live());

    let (tx, rx) = channel(2).unwrap();
    let mut replacement = Player::new(rx, Options::default());
    assert_eq!(tx.setup(format()), 0);
    tx.start();
    assert!(matches!(submit(&tx, true, idr, 4), DecodeResult::Ok));
    let mut frames = replacement.pump().unwrap().unwrap();
    frames.extend(replacement.finish().unwrap());
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].presentation_us, Some(4));
    assert!(replacement.backend().is_some());
    tx.stop();
    assert!(replacement.pump().unwrap().is_none());
}

#[cfg(feature = "ffmpeg")]
#[test]
fn raw_frame_survives_stop_and_decoder_lives_until_player_drop() {
    use artemis_playback::{Options, Player};
    let stream = include_bytes!("../../decoder/tests/data/test.h264");
    let expected = include_bytes!("../../decoder/tests/data/expected.nv12");
    let (tx, rx) = channel(2).unwrap();
    let mut player = Player::new(
        rx,
        Options {
            threads: 1,
            low_delay: false,
            ..Options::default()
        },
    );
    assert_eq!(tx.setup(format()), 0);
    tx.start();
    assert!(!player.is_live());
    let mut frames = Vec::new();
    for (packet, pts) in [
        (&stream[..486], 91),
        (&stream[486..575], 93),
        (&stream[575..], 92),
    ] {
        assert!(matches!(
            submit(&tx, pts == 91, packet, pts),
            DecodeResult::Ok
        ));
        frames.extend(player.pump_frames().unwrap().unwrap());
    }
    assert!(player.is_live());
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].pts(), Some(91));
    assert_eq!(frames[1].pts(), Some(92));
    assert!(!frames[0].hardware());
    tx.stop();
    assert!(!player.is_live());
    assert!(player.pump_frames().unwrap().is_none());
    assert!(player.backend().is_some());
    drop(player);
    let nv12 = frames[0].to_nv12(false).unwrap();
    assert_eq!(nv12.luma(), &expected[..768]);
    assert_eq!(nv12.chroma(), &expected[768..1152]);
}

#[cfg(feature = "ffmpeg")]
#[test]
fn recovery_and_resync_never_reopen_a_failed_player() {
    use artemis_playback::{Options, Player};
    let (tx, rx) = channel(2).unwrap();
    let mut player = Player::new(rx, Options::default());
    assert_eq!(tx.setup(format()), 0);
    tx.start();
    let idr = &include_bytes!("../../decoder/tests/data/test.h264")[..486];
    assert!(matches!(submit(&tx, true, idr, 1), DecodeResult::Ok));
    player.pump().unwrap();
    assert!(matches!(submit(&tx, false, idr, 2), DecodeResult::Ok));
    player.recover();
    assert!(!player.is_live());
    assert!(player.pump().is_err());
    assert!(matches!(
        submit(&tx, false, b"delta", 3),
        DecodeResult::NeedIdr
    ));
    assert!(matches!(submit(&tx, true, idr, 4), DecodeResult::Ok));
    assert!(player.pump().is_err());
    tx.stop();
    assert_eq!(tx.setup(format()), 0);
    tx.start();
    assert!(matches!(submit(&tx, true, idr, 5), DecodeResult::Ok));
    assert!(player.pump().is_err());
    assert!(!player.is_live());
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
