#![cfg(feature = "opus")]
use artemis_audio::{opus::OpusDecoder, Decoder, Error, OpusConfig};

// First raw packet from a 440 Hz sine generated locally with ffmpeg:
// -f lavfi -i sine=frequency=440:sample_rate=48000:duration=0.02
// -ac 2 -c:a libopus -frame_duration 5 -b:a 64k -vbr off -f opus
const TONE: &[u8] = &[
    0xec, 0xb5, 0x29, 0x44, 0x19, 0x4f, 0x76, 0x65, 0x44, 0xd4, 0xf1, 0x4f, 0x41, 0xa9, 0x4b, 0x6f,
    0xe1, 0xd3, 0xcf, 0x81, 0x6e, 0x13, 0x84, 0xc0, 0x46, 0x73, 0xbe, 0x7e, 0x5e, 0x7b, 0xa2, 0xf8,
    0x16, 0x4c, 0x3b, 0xc0, 0x5f, 0x98, 0x07, 0x2c,
];

// Same settings as TONE with a 5.1 source, only FL active, mapping family 1,
// and a total bitrate of 128 kbit/s across two coupled and two mono streams.
const SURROUND_TONE: &[u8] = &[
    0xec, 0x1c, 0x74, 0x74, 0xeb, 0xea, 0x9d, 0x5a, 0x00, 0x8d, 0x74, 0x29, 0xf4, 0x16, 0xb5, 0xa7,
    0xec, 0x70, 0x24, 0xb5, 0x4e, 0x46, 0x7c, 0x5d, 0xa4, 0xc9, 0xf3, 0x2b, 0xdc, 0x45, 0xec, 0x1c,
    0xff, 0xfe, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xe8,
    0x10, 0xff, 0xfe, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xeb, 0x01,
];

#[test]
fn decode_four_stream_surround_and_remap_front_left() {
    let mut config = OpusConfig {
        streams: 4,
        coupled_streams: 2,
        mapping: vec![0, 1, 4, 5, 2, 3],
        ..OpusConfig::stereo(240)
    };
    let mut pcm = [0; 240 * 6];
    let mut decoder = OpusDecoder::new(config.clone()).unwrap();
    assert_eq!(decoder.decode(SURROUND_TONE, &mut pcm), Ok(240));
    assert!(pcm
        .as_chunks::<6>()
        .0
        .iter()
        .any(|f| f[0].unsigned_abs() > 100));
    config.mapping.swap(0, 1);
    let mut swapped = [0; 240 * 6];
    let mut decoder = OpusDecoder::new(config).unwrap();
    assert_eq!(decoder.decode(SURROUND_TONE, &mut swapped), Ok(240));
    assert_ne!(pcm, swapped);
    for frame in pcm.as_chunks_mut::<6>().0 {
        frame.swap(0, 1);
    }
    assert_eq!(pcm, swapped);
}

#[test]
fn decode_real_opus_and_reset() {
    let mut decoder = OpusDecoder::new(OpusConfig::stereo(240)).unwrap();
    let mut pcm = [0; 480];
    assert_eq!(
        decoder.decode(TONE, &mut pcm[..479]),
        Err(Error::InvalidFrame)
    );
    assert_eq!(decoder.decode(TONE, &mut pcm), Ok(240));
    assert!(pcm.iter().any(|sample| sample.unsigned_abs() > 100));
    let first = pcm;
    assert_eq!(decoder.decode(&[], &mut pcm), Ok(240));
    assert!(matches!(
        decoder.decode(&[0xff], &mut pcm),
        Err(Error::Opus(_))
    ));
    decoder.reset().unwrap();
    assert_eq!(decoder.decode(TONE, &mut pcm), Ok(240));
    assert_eq!(pcm, first);
}

#[test]
#[cfg(any(feature = "sdl2", feature = "sdl3"))]
#[ignore = "requires explicit SDL dummy driver"]
fn muted_dummy_device() {
    use artemis_audio::{sdl::SdlSink, Outcome, Renderer};
    use std::ffi::{c_char, CStr};
    extern "C" {
        fn SDL_GetCurrentAudioDriver() -> *const c_char;
    }
    for key in ["SDL_AUDIO_DRIVER", "SDL_AUDIODRIVER"] {
        assert_eq!(std::env::var(key).as_deref(), Ok("dummy"));
    }
    for _ in 0..2 {
        let decoder = OpusDecoder::new(OpusConfig::stereo(240)).unwrap();
        let sink = SdlSink::open(2, 240).unwrap();
        // SAFETY: SDL audio is initialized and its driver string is valid until quit.
        let driver = unsafe { SDL_GetCurrentAudioDriver() };
        assert!(!driver.is_null());
        assert_eq!(unsafe { CStr::from_ptr(driver) }.to_bytes(), b"dummy");
        let mut player = Renderer::new(decoder, sink).unwrap();
        player.set_volume(0);
        assert_eq!(player.submit(TONE, 0, 0), Ok(Outcome::Accepted));
        player.reset().unwrap();
    }

    #[cfg(feature = "stream")]
    for surround in [false, true] {
        use artemis_audio::stream::{AudioStatus, StreamAudio};
        use artemis_stream::{AudioRenderer, STEREO};
        use std::time::{Duration, Instant};
        let (audio, ui) = StreamAudio::sdl(0);
        let mut config = artemis_stream::OpusConfig {
            sample_rate: 48000,
            channel_count: 2,
            streams: 1,
            coupled_streams: 1,
            samples_per_frame: 240,
            mapping: [0, 1, 0, 0, 0, 0, 0, 0],
        };
        let (layout, packet) = if surround {
            config.channel_count = 6;
            config.streams = 4;
            config.coupled_streams = 2;
            config.mapping = [0, 1, 4, 5, 2, 3, 0, 0];
            (artemis_stream::SURROUND_51, SURROUND_TONE)
        } else {
            (STEREO, TONE)
        };
        assert_eq!(audio.init(layout, config), 0);
        let driver = unsafe { SDL_GetCurrentAudioDriver() };
        assert!(!driver.is_null());
        assert_eq!(unsafe { CStr::from_ptr(driver) }.to_bytes(), b"dummy");
        audio.start();
        audio.play(Some(packet));
        audio.play(None);
        let deadline = Instant::now() + Duration::from_secs(3);
        while ui.diagnostics().missing == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        audio.stop();
        audio.cleanup();
        let stats = ui.diagnostics();
        assert_eq!(
            (
                stats.packets,
                stats.missing,
                stats.decode_errors,
                stats.driver_errors
            ),
            (1, 1, 0, 0)
        );
        assert_eq!(ui.status(), AudioStatus::Stopped);
    }
}
