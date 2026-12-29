//! Synthetic data for cross-checking the Python and Node readers on Windows.
use super::*;

#[test]
#[ignore = "writes a 102-second synthetic benchmark for the external readers"]
fn synthetic_manual_export_for_reader_validation() {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    s.stream.fps = 60;
    s.stream.bitrate_kbps = 11_000;
    s.stream
        .set_pacing_preset(artemis_settings::PacingPreset::Extreme);
    let mut r = Rig::new(s);
    let size = Size::new(1280, 720);
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/benchmark-parity-validation")
        .join(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                .to_string(),
        );
    r.menu.configure("Synthetic 102 s", &path, (1280, 720));
    r.menu.renderer_opened(true, false, size, size);
    r.menu.capture_queue(3, Default::default(), false, false);
    r.open();
    r.menu.model.select_tab(Page::Performance);
    r.activate(Action::StartBenchmark);
    let start = r.now;
    r.menu.trace_pump();
    r.press(B);
    let mut s = StreamSnapshot::default();
    s.pipeline.first_present = Some(Duration::ZERO);
    s.render.rendered_fps = 60.;
    s.decode.received_fps = 60.;
    s.decode.decoded_fps = 60.;
    s.decoder_pipeline_ms = 5.;
    s.queue.pacing = Some(r.menu.effective_pacing());
    s.delivery = Some(Default::default());
    let runtime = RuntimeMetadata::switch(bench::OperationMode::Handheld);
    // 60 fps, 3 ms to decode, 1.5 ms to selection and 5 ms to return.
    // Transport and owner microseconds have deliberately different epochs.
    for i in 0..6120i64 {
        if i % 15 == 0 {
            r.menu.observe(start + i as u64 / 15 * 250, &s, &runtime);
        }
        let id = 5000 + i;
        let t = 1_000_000 + i * 1_000_000 / 60;
        let n = 7_000_000 + t;
        let mut row = [0; network::COLUMNS.len()];
        row[..7].copy_from_slice(&[id, 90000 + 1500 * i, 500, n, n + 1500, n + 2000, 12]);
        row[14] = 1392;
        let trace = r.menu.capture.active.as_mut().unwrap();
        trace.network.rows.push(row.map(|x| x as u64));
        let mut decoded = [0; bench::DECODE_COLUMNS.len()];
        decoded[..7].copy_from_slice(&[id, n, n + 2000, t, t + 3000, 0, t + 500]);
        r.menu.capture_decoded().unwrap().push(decoded);
        r.menu.capture_present(
            [id, t, t + 3000, t + 4500, t + 5000, 200, 10, 50, 0],
            Some(false),
            true,
            None,
            Some(40),
            &Default::default(),
        );
        // A calibrated 0.5 ms submit-to-GPU delay and 3 ms draw every
        // sixth frame. As on hardware, the other rows have no GPU ticks.
        let a = t * 192 / 10 + 100_000;
        let mut gpu = [0; 20];
        gpu[..5].copy_from_slice(&[i + 1, id, 1, i % 2, i % 3]);
        gpu[6..10].copy_from_slice(&[a - 4000, a, a + 1000, a + 1700]);
        gpu[10..14].copy_from_slice(&[a + 2000, a + 2960, a + 180000, a + 185000]);
        if i % 6 == 0 {
            gpu[14] = (a + 10600) * 32 + 5000;
            gpu[15] = gpu[14] + 1_843_200;
        }
        if i % 60 == 0 {
            gpu[16] = a - 10;
            gpu[17] = a * 32 + 5000;
            gpu[18] = a + 10;
        }
        r.menu.capture_gpu(gpu);
    }
    r.menu.observe(start + 102000, &s, &runtime);
    r.reopen(Page::Performance);
    r.now = start + 102000;
    r.activate(Action::StopBenchmark);
    r.activate(Action::SaveBenchmark);
    r.wait_job();
    let report = std::fs::read_dir(path.join("benchmarks"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "json"))
        .unwrap();
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    assert_eq!(data["stats"]["sample_count"], 409);
    for table in ["network_frames", "decoded", "presented", "graphics", "gpu"] {
        assert_eq!(data[table].as_array().unwrap().len(), 6120);
    }
    assert_eq!(data["fresh"]["gpu_timed"], 1020);
    assert_eq!(data["fresh"]["pipeline_ms_median"], 5.);
    assert_eq!(data["fresh"]["gap_ms_p99"], 16.667);
    println!("{}", report.display());
}
