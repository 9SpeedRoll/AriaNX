#![cfg(all(
    feature = "native-stream",
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]

mod control;
#[cfg(not(any(feature = "switch-remote", feature = "switch-tailscale")))]
mod controller;
#[cfg(feature = "native-loopback-decode")]
mod decode;
mod host;
mod media;
#[cfg(feature = "test-switch-rtsp")]
mod netbird;
#[cfg(any(feature = "switch-remote", feature = "switch-tailscale"))]
mod ports;
mod rtsp;
mod trackpad;

use artemis_client::connection::Command;
use artemis_stream::{AudioRenderer, Event, Input, VideoRenderer, H264};
use host::Host;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Protocol {
    EncryptedControl,
    SeparateInput,
}

/// Drive a single native connection. Poll the owner-thread consumer before each
/// audio packet. None indicates that both renderer checks have completed.
fn session(
    host: &Host,
    protocol: Protocol,
    video_renderer: impl VideoRenderer,
    audio_renderer: impl AudioRenderer,
    mut next_audio: impl FnMut() -> Option<&'static [u8]>,
) {
    let audio = media::Socket::bind();
    let video = media::Socket::bind();
    let mut control = control::Control::bind(protocol);
    let advertised = [audio.port(), video.port(), control.port()];
    let mut rtsp = rtsp::Server::bind(advertised, protocol);
    #[cfg(feature = "test-switch-rtsp")]
    let mut relays = host.fixed.as_ref().map(|fixed| {
        rtsp.expect_fixed();
        fixed.relays(advertised)
    });
    #[cfg(any(feature = "switch-remote", feature = "switch-tailscale"))]
    let (endpoint, tunnel) = ports::endpoint(protocol, host, rtsp.port(), advertised, None);
    #[cfg(not(any(feature = "switch-remote", feature = "switch-tailscale")))]
    let endpoint = host.endpoint.clone();
    let (mut owner, client, app, mut input_key) = host.start(
        endpoint,
        protocol,
        rtsp.port(),
        video_renderer,
        audio_renderer,
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut events = Vec::new();
    let mut wait = |stage: &str,
                    control: &mut control::Control,
                    condition: &mut dyn FnMut(&control::Control) -> bool| {
        loop {
            events.extend(owner.events());
            if owner.finished() || Instant::now() >= deadline {
                panic!(
                    "{protocol:?} {stage} failed. Events {events:?}, control {:?}, keys {}",
                    control.started, control.keys
                );
            }
            #[cfg(feature = "test-switch-rtsp")]
            if let Some(relays) = &mut relays {
                for relay in relays {
                    relay.poll();
                }
            }
            control.poll();
            if condition(control) {
                break;
            }
        }
    };
    wait("RTSP negotiation", &mut control, &mut |_| rtsp.poll());
    let mut audio_peer = None;
    let mut video_peer = None;
    wait("stream startup", &mut control, &mut |server| {
        audio_peer = audio_peer.or_else(|| audio.ping());
        video_peer = video_peer.or_else(|| video.ping());
        audio_peer.is_some()
            && video_peer.is_some()
            && server.started == [true, true]
            && owner.features().is_some()
    });
    // Ready features and host metadata must belong to the same startup.
    assert_eq!(client.info().hostname, "Loopback");
    let server = owner.server_info().unwrap();
    assert_eq!(server.kind, artemis_host::HostKind::Apollo);
    assert_eq!(server.current_game, app.id);
    match protocol {
        Protocol::EncryptedControl => {
            assert_eq!(server.hostname, "Launching");
            assert_eq!(server.commands(), ["Restart host"]);
        }
        Protocol::SeparateInput => {
            assert_eq!(server.hostname, "Resuming");
            assert!(server.commands().is_empty());
        }
    }
    #[cfg(feature = "test-switch-rtsp")]
    if host.fixed.is_some() {
        assert_eq!(audio_peer.unwrap().port(), ports::UDP[0]);
        assert_eq!(video_peer.unwrap().port(), ports::UDP[1]);
    }
    let mut seq = 0_u16;
    let start = Instant::now();
    let mut frame = 0_u16;
    wait("media delivery", &mut control, &mut |_| {
        let elapsed = start.elapsed();
        if elapsed.as_micros() * 60 >= u128::from(frame) * 1_000_000 {
            frame += 1;
            video.video(video_peer.unwrap(), frame);
        }
        if elapsed.as_millis() >= u128::from(seq) * 5 {
            let Some(payload) = next_audio() else {
                return true;
            };
            audio.audio(audio_peer.unwrap(), seq, payload);
            seq += 1;
        }
        false
    });
    for (before, pressed) in [true, false].into_iter().enumerate() {
        assert_eq!(control.keys, before);
        assert!(owner.send(Command::Input(Input::Key {
            code: 0x41,
            pressed,
            modifiers: 0
        })));
        wait("keyboard packet", &mut control, &mut |server| {
            server.keys == before + 1
        });
    }
    trackpad::play(&owner, &client, protocol, |due| {
        wait("trackpad sample", &mut control, &mut |_| {
            Instant::now() >= due
        });
    });
    wait("trackpad double click", &mut control, &mut |server| {
        server
            .mouse
            .iter()
            .filter(|p| matches!(p.len(), 31 | 37))
            .count()
            >= 4
    });
    input_key.verify(protocol, &mut control.mouse);
    if protocol == Protocol::SeparateInput {
        host.remove_app(&client);
        assert!(!owner.finished() && owner.terminated().is_none());
    }
    control.terminate();
    wait("termination callback", &mut control, &mut |_| {
        owner.terminated().is_some()
    });
    let reason = match protocol {
        Protocol::EncryptedControl => -1, // unexpected ENet disconnect
        Protocol::SeparateInput => 0,     // graceful host shutdown
    };
    assert_eq!(owner.terminated(), Some(reason));
    assert_eq!(control.keys, 2);
    assert!(!owner.send(Command::Input(Input::MouseMove(1, 1))));
    owner.stop().unwrap();
    assert!(owner.finished());
    owner.stop().unwrap();
    events.extend(owner.events());
    #[cfg(feature = "test-switch-rtsp")]
    {
        assert!(artemis_remote::StreamPorts::take_test_setup().is_empty());
        if let Some(relays) = relays {
            for relay in relays {
                relay.check();
            }
        }
    }
    assert!(events.contains(&Event::Started));
    assert!(events.contains(&Event::Terminated(reason)));
    if protocol == Protocol::SeparateInput {
        host.finish(client, &app);
    }
    // The final pinned HTTPS operation also owns the route until it exits.
    #[cfg(any(feature = "switch-remote", feature = "switch-tailscale"))]
    if let Some(manager) = tunnel {
        assert!(!manager.has_route());
    }
}
fn callbacks(host: &Host, protocol: Protocol) {
    let probe = media::Probe::default();
    session(host, protocol, probe.clone(), probe.clone(), || {
        let seen = probe.0.lock().unwrap();
        (!(seen.idr && seen.silence)).then_some(media::SILENCE)
    });
    let seen = probe.0.lock().unwrap();
    #[cfg(any(feature = "switch-remote", feature = "switch-tailscale"))]
    assert_eq!(seen.tunneled, [protocol == Protocol::SeparateInput; 2]);
    assert_eq!(seen.video, ["setup", "start", "stop", "cleanup"]);
    assert_eq!(seen.audio, ["init", "start", "stop", "cleanup"]);
    let format = seen.format.as_ref().unwrap();
    assert_eq!(
        (format.format, format.width, format.height, format.fps),
        (H264, 1280, 720, 60)
    );
    let opus = seen.opus.unwrap();
    assert_eq!(
        (opus.channel_count, opus.sample_rate, opus.samples_per_frame),
        (2, 48000, 240)
    );
}

// The native client can only run one session, including with --include-ignored.
static SESSION: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn native_stream_delivers_media_input_and_reconnects() {
    let _guard = SESSION.lock().unwrap();
    if let Some(request) = std::env::var_os("ARTEMIS_TEST_NETBIRD_UDP") {
        assert_eq!(request, "1", "set ARTEMIS_TEST_NETBIRD_UDP=1 or unset it");
        #[cfg(not(feature = "test-switch-rtsp"))]
        panic!("ARTEMIS_TEST_NETBIRD_UDP requires the test-switch-rtsp feature");
        #[cfg(feature = "test-switch-rtsp")]
        {
            let mut netbird = Host::new();
            netbird.fixed = Some(netbird::Fixed::reserve());
            callbacks(&netbird, Protocol::SeparateInput);
            eprintln!("NetBird fixed loopback UDP translation passed");
        }
    }
    let host = Host::new();
    callbacks(&host, Protocol::EncryptedControl);
    #[cfg(feature = "test-switch-rtsp")]
    for channel in 0..3 {
        ports::refused(&host, channel);
    }
    callbacks(&host, Protocol::SeparateInput);
    #[cfg(feature = "native-loopback-decode")]
    {
        decode::verify(&host, Protocol::EncryptedControl);
        decode::verify(&host, Protocol::SeparateInput);
    }
    #[cfg(feature = "test-switch-transport")]
    {
        // Shutdown is process-wide. Exercise it only after the last session
        // and prove the client and route resolver used the same adapter.
        use artemis_transport::{resolve_for_route, shutdown_switch_transport, Error};
        shutdown_switch_transport();
        let result = host
            .endpoint
            .probe(&artemis_client::desktop::Desktop::plain());
        assert_eq!(result.unwrap_err().downcast_ref(), Some(&Error::Cancelled));
        assert_eq!(
            resolve_for_route("localhost", &|| false),
            Err(Error::Cancelled)
        );
    }
}
