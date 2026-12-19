use artemis_audio::*;

struct TestDecoder {
    config: OpusConfig,
    frame: Vec<i16>,
}
impl Decoder for TestDecoder {
    fn config(&self) -> &OpusConfig {
        &self.config
    }
    fn decode(&mut self, packet: &[u8], pcm: &mut [i16]) -> Result<usize> {
        match packet {
            [0xff] => return Err(Error::Opus(-4)),
            [0xfe] => return Ok(usize::MAX),
            _ => {}
        }
        for frame in pcm.chunks_exact_mut(self.frame.len()) {
            frame.copy_from_slice(&self.frame);
        }
        Ok(self.config.samples_per_frame)
    }
    fn reset(&mut self) -> Result<()> {
        Ok(())
    }
}

struct Dummy {
    output: Output,
    queued: usize,
    blocks: Vec<Vec<i16>>,
    busy: usize,
    fail: bool,
    restart: bool,
}

impl Dummy {
    fn new(output: Output) -> Self {
        Self {
            output,
            queued: 0,
            blocks: Vec::new(),
            busy: 0,
            fail: false,
            restart: false,
        }
    }
}
impl Sink for Dummy {
    fn output(&self) -> Output {
        self.output
    }
    fn queued_frames(&mut self) -> Result<usize> {
        Ok(self.queued)
    }
    fn clear(&mut self) -> Result<()> {
        self.blocks.clear();
        self.queued = 0;
        self.fail = false;
        Ok(())
    }
    fn write(&mut self, pcm: &[i16]) -> Result<Write> {
        if self.fail {
            return Err(Error::Device("offline"));
        }
        if self.busy > 0 {
            self.busy -= 1;
            return Ok(Write::Busy);
        }
        self.blocks.push(pcm.to_vec());
        if std::mem::take(&mut self.restart) {
            Ok(Write::Restarted)
        } else {
            Ok(Write::Queued)
        }
    }
}

fn stereo(samples: usize) -> TestDecoder {
    TestDecoder {
        config: OpusConfig::stereo(samples),
        frame: vec![10_000, -10_000],
    }
}

#[test]
fn invalid_mapping_and_device_mismatch_fail_before_submission() {
    let config = OpusConfig::stereo(240);
    for bad in [
        OpusConfig::stereo(0),
        OpusConfig::stereo(121),
        OpusConfig::stereo(5880),
        OpusConfig {
            sample_rate: 44100,
            ..config.clone()
        },
        OpusConfig {
            mapping: vec![0, 2],
            ..config.clone()
        },
        OpusConfig {
            mapping: vec![0],
            ..config.clone()
        },
        OpusConfig {
            coupled_streams: 2,
            ..config.clone()
        },
        OpusConfig {
            streams: 255,
            ..config.clone()
        },
    ] {
        assert_eq!(bad.validate(), Err(Error::InvalidConfig));
    }
    assert!(matches!(
        Renderer::new(stereo(240), Dummy::new(Output::sdl(6))),
        Err(Error::InvalidConfig)
    ));
}

#[test]
fn sdl_budget_pending_timing_and_volume() {
    let mut sink = Dummy::new(Output::Sdl {
        channels: 2,
        overflow_bytes: 16_000,
    });
    sink.queued = 4001;
    let mut player = Renderer::new(stereo(240), sink).unwrap();
    player.set_volume(500);
    assert_eq!(player.submit(&[1], 0, 31), Ok(Outcome::Dropped));
    assert_eq!(player.sink().queued, 4001);
    assert_eq!(player.submit(&[1], 8, 30), Ok(Outcome::Accepted));
    assert_eq!(player.sink().blocks[0], [i16::MAX, i16::MIN].repeat(240));
    player.set_volume(0);
    assert_eq!(player.submit(&[], 13, 0), Ok(Outcome::Accepted));
    assert_eq!(player.sink().blocks[1], vec![0; 480]);
    let stats = player.take_diagnostics();
    assert_eq!((stats.packets, stats.bytes, stats.missing), (2, 2, 1));
    assert_eq!((stats.drops, stats.clears, stats.queue_max_ms), (1, 1, 83));
    assert_eq!((stats.gap_max_ms, stats.pending_max_ms), (8, 31));
    assert_eq!(player.take_diagnostics(), Diagnostics::default());
}

#[test]
fn six_channel_downmix_clips_before_volume_and_excludes_lfe() {
    let decoder = TestDecoder {
        config: OpusConfig {
            mapping: vec![0, 1, 4, 5, 2, 3],
            streams: 4,
            coupled_streams: 2,
            ..OpusConfig::stereo(600)
        },
        frame: vec![30000, -2000, 10000, 32767, 10000, -10000],
    };
    let mut player = Renderer::new(decoder, Dummy::new(Output::Audren)).unwrap();
    player.set_volume(50);
    assert_eq!(player.submit(&[1], 100, 60), Ok(Outcome::Accepted));
    assert_eq!(
        player.sink().blocks[0],
        [16383, -1000].repeat(AUDREN_FRAMES)
    );
}

#[test]
fn audren_assembles_wave_buffers_and_discards_partial_on_reset() {
    let mut sink = Dummy::new(Output::Audren);
    sink.busy = 2;
    sink.restart = true;
    let mut player = Renderer::new(stereo(240), sink).unwrap();
    assert_eq!(player.submit(&[], 0, 0), Ok(Outcome::Missing));
    player.submit(&[1], 5, 0).unwrap();
    player.reset().unwrap();
    for i in 0..5 {
        player.submit(&[1], 100 + i * 5, 0).unwrap();
        assert_eq!(player.sink().blocks.len(), (i as usize + 1) * 240 / 600);
    }
    for block in &player.sink().blocks {
        assert_eq!(*block, [10000, -10000].repeat(600));
    }
    let stats = player.take_diagnostics();
    assert_eq!(
        (stats.gap_max_ms, stats.waits, stats.restarts, stats.missing),
        (5, 2, 1, 1)
    );
    player.submit(&[1], 130, 0).unwrap();
    assert_eq!(player.take_diagnostics().empty_checks, 1);
}

#[test]
fn bounded_wait_and_half_second_desync_drop() {
    let mut sink = Dummy::new(Output::Audren);
    sink.busy = AUDREN_BUFFERS + 1;
    let mut player = Renderer::new(stereo(600), sink).unwrap();
    assert_eq!(player.submit(&[1], 1, 0), Ok(Outcome::Dropped));
    assert_eq!(player.take_diagnostics().waits, AUDREN_BUFFERS as u64);
    assert_eq!(player.submit(&[1], 2, 0), Ok(Outcome::Accepted));

    let mut sink = Dummy::new(Output::Audren);
    sink.queued = RATE / 2 + 1;
    let mut player = Renderer::new(stereo(240), sink).unwrap();
    assert_eq!(player.submit(&[1], 1, 0), Ok(Outcome::Dropped));
    assert_eq!(player.take_diagnostics().drops, 1);
}

#[test]
fn decoder_errors_are_recoverable_device_errors_require_reset() {
    let mut sink = Dummy::new(Output::sdl(2));
    sink.fail = true;
    let mut player = Renderer::new(stereo(240), sink).unwrap();
    assert_eq!(player.submit(&[0xff], 1, 31), Err(Error::Opus(-4)));
    assert_eq!(player.submit(&[0xfe], 2, 0), Err(Error::InvalidFrame));
    assert_eq!(player.submit(&[1], 3, 0), Err(Error::Device("offline")));
    assert_eq!(player.submit(&[1], 4, 0), Err(Error::NeedsReset));
    player.reset().unwrap();
    assert_eq!(player.submit(&[1], 5, 0), Ok(Outcome::Accepted));
    let stats = player.take_diagnostics();
    assert_eq!((stats.decode_errors, stats.driver_errors), (2, 1));
}
