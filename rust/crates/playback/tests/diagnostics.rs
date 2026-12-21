#![cfg(all(feature = "stream", feature = "ffmpeg"))]

use artemis_benchmark::OperationMode;
use artemis_playback::{
    channel,
    telemetry::{DeviceReadings, DisplaySettings, Link, NetworkReadings, RoundTrip},
    Options, Player,
};
use std::time::Duration;

#[test]
fn probes_are_owner_bound_throttled_and_deliver_to_the_overlay_and_log() {
    let (tx, rx) = channel(2).unwrap();
    let mut player = Player::new(rx, Options::default());
    assert!(player.diagnostic_probe().is_none());
    assert!(tx.configure(1, 1280, 720, 60));
    tx.begin();
    let probe = player.diagnostic_probe().unwrap();
    assert!(player.diagnostic_probe().is_none());
    let network = NetworkReadings {
        round_trip: Some(RoundTrip {
            ms: 11,
            variance_ms: 2,
        }),
        pending_audio_ms: Some(10),
        pending_video_frames: Some(3),
    };
    let device = DeviceReadings {
        operation_mode: OperationMode::Handheld,
        battery_percent: Some(62),
        link: Link::Ethernet,
        ..DeviceReadings::default()
    };
    assert!(
        std::thread::spawn(move || probe.publish(network, Some(device)))
            .join()
            .unwrap()
    );
    player.connection_status(1);
    let metrics = player.metrics();
    assert_eq!(metrics.connection_poor, Some(true));
    assert_eq!(metrics.network, Some(network));
    assert_eq!(metrics.runtime().battery_percent, Some(62));
    let status = player.refresh_lite(DisplaySettings::default());
    assert!(status.network.ends_with("11 ms"));
    assert!(!status.healthy);
    let log = player.take_log(Duration::ZERO).unwrap().to_string();
    for field in [
        "rtt=11ms",
        "rttvar=2ms",
        "video_pending=3",
        "audio_pending=10ms",
        "mode=handheld",
        "link=LAN",
        "battery=62%",
        "link_poor=true",
    ] {
        assert!(log.contains(field), "{field}");
    }
    player.connection_status(0);
    assert_eq!(player.metrics().connection_poor, Some(false));
    player.connection_status(7);
    assert_eq!(player.metrics().connection_poor, None);
}

#[test]
fn stalled_device_read_never_queues_a_second_refresh_or_replaces_network_stats() {
    use artemis_playback::telemetry::DeviceSampler;
    use std::sync::mpsc;
    let (tx, rx) = channel(2).unwrap();
    let player = Player::new(rx, Options::default());
    assert!(tx.configure(1, 1280, 720, 60));
    tx.begin();
    let probe = player.diagnostic_probe().unwrap();
    let (release, wait) = mpsc::channel();
    let mut sampler = DeviceSampler::start(move || {
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        DeviceReadings {
            battery_percent: Some(77),
            ..Default::default()
        }
    })
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !sampler.request(&probe) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    let network = NetworkReadings {
        pending_audio_ms: Some(9),
        ..Default::default()
    };
    let previous = DeviceReadings {
        battery_percent: Some(78),
        ..Default::default()
    };
    assert!(probe.clone().publish(network, Some(previous)));
    for _ in 0..100 {
        assert!(!sampler.request(&probe));
    }
    assert_eq!(player.metrics().device, Some(previous));
    assert!(!sampler.finish(std::time::Instant::now()));
    release.send(()).unwrap();
    assert!(sampler.finish(deadline));
    drop(sampler);
    assert_eq!(player.metrics().device.unwrap().battery_percent, Some(77));
    assert_eq!(player.metrics().network, Some(network));
}

#[test]
fn stale_probes_cannot_overwrite_reconnected_or_dropped_sessions() {
    let (tx, rx) = channel(2).unwrap();
    let player = Player::new(rx, Options::default());
    assert!(tx.configure(1, 1280, 720, 60));
    tx.begin();
    let stale = player.diagnostic_probe().unwrap();
    tx.halt();
    assert!(tx.configure(1, 1280, 720, 60));
    tx.begin();
    let next = player.diagnostic_probe().unwrap();
    assert!(!stale.publish(Default::default(), Some(Default::default())));
    assert_eq!(player.metrics().network, None);
    drop(player);
    assert!(!next.publish(Default::default(), None));
}
