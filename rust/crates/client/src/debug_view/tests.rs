use super::*;
use artemis_display::Mode;
use artemis_playback::telemetry::Metrics;

#[test]
fn off_clears_context_and_network_updates_are_edge_triggered() {
    let mut view = DebugView::default();
    assert!(!view.enabled());
    assert!(!view.network(true));
    view.push(Event::ActionFailed);
    assert!(view.console().is_empty());
    assert!(view.set_enabled(true));
    assert!(view.network(true));
    assert!(!view.network(true));
    assert!(view.network(false));
    assert!(view.console().contains("Network unavailable"));
    assert!(!view.console().contains("Action failed"));
    for event in [
        Event::MeshChanged,
        Event::HostJobFinished,
        Event::SettingsClosed,
        Event::ProfilesClosed,
        Event::ActionFailed,
        Event::LogWriteFailed,
        Event::StreamClosed,
    ] {
        view.push(event);
    }
    assert_eq!(
        view.console(),
        "\n[debug] Action failed\n[debug] Log write failed\n[debug] Stream closed"
    );
    assert!(view.set_enabled(false));
    assert!(view.console().is_empty());
    assert!(view.set_enabled(true));
    assert_eq!(view.console(), "\n[debug] Debug view enabled");
}

#[test]
fn telemetry_shows_only_new_events_and_whitelisted_counter_deltas() {
    let mut view = DebugView::default();
    let mut metrics = Metrics {
        decode_errors: 123456,
        discarded_packets: 7654321,
        bytes: 987654321,
        connection_poor: Some(false),
        ..Default::default()
    };
    assert!(view.update(true, &metrics));
    assert!(!view.update(true, &metrics));
    assert!(view.console().contains("Connection stable"));
    metrics.presented += 1;
    assert!(view.update(true, &metrics));
    assert!(view.console().contains("First frame displayed"));
    metrics.connection_poor = Some(true);
    metrics.decode_errors += 2;
    metrics.discarded_packets += 3;
    assert!(view.update(true, &metrics));
    assert_eq!(
        view.console(),
        "\n[debug] Connection degraded\n[debug] Dropped packets +3\n[debug] Decoder errors +2"
    );
    assert!(!view.update(true, &Metrics::default()));
    assert!(view.update(false, &metrics));
    assert!(!view.update(false, &metrics));
    assert!(view.console().is_empty());
}

#[test]
fn drawing_is_optional_and_clipped_in_both_display_modes() {
    let mut view = DebugView::default();
    for mode in [Mode::Handheld, Mode::Docked] {
        let mut frame = Frame::new(mode);
        let (w, h) = mode.dimensions();
        frame.rgba_mut().fill(0);
        view.set_enabled(false);
        view.draw(&mut frame, 0);
        assert!(frame.rgba().iter().all(|&c| c == 0));
        view.set_enabled(true);
        view.network(true);
        view.push(Event::LogWriteFailed);
        for corner in 0..=3 {
            frame.rgba_mut().fill(0);
            view.draw(&mut frame, corner);
            let left = if corner & 1 == 0 { 18 } else { 942 };
            let top = if corner & 2 == 0 { 8 } else { 638 };
            let x = left * w / 1280;
            let y = top * h / 720;
            let line = &frame.rgba()[(y * w + x) * 4..];
            assert_eq!(line[..4], [255, 167, 204, 255]);
            let last = (top + 74) * h / 720;
            assert!(frame.rgba()[last * w * 4..].iter().all(|&c| c == 0));
            let edge = (left + 320) * w / 1280;
            for row in frame.rgba().chunks_exact(w * 4).take(last).skip(y) {
                assert!(row[..x * 4].iter().all(|&c| c == 0));
                assert!(row[edge * 4..].iter().all(|&c| c == 0));
            }
        }
    }
}
