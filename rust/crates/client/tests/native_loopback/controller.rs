//! Measure the direct input path up to delivery by the host's ENet service.
//! Synthetic HID and timed reads isolate the path from real GPU and HID waits.
use super::{control::Control, media, rtsp, Host, Protocol, SESSION};
use artemis_client::{
    connection::{Command, Connection},
    playing_input::PlayingInput,
};
use artemis_input::{Button, Motors, MAX_CONTROLLERS};
use artemis_pad::{Backend, Pads, Sample};
use artemis_settings::Settings;
use artemis_stream::{DecodeResult, DecodeUnit, Input, VideoFormat, VideoRenderer};
use artemis_video::presentation::Size;
use std::{
    cell::Cell,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

struct Device<'a>(&'a Cell<(u32, u32)>);

fn y_state(n: u32) -> artemis_input::Pad {
    let mut pad = artemis_input::Pad::default();
    if n % 2 == 1 {
        pad.buttons.insert(Button::Y);
    }
    pad
}

impl Backend for Device<'_> {
    fn sample(&mut self, out: &mut [Sample; MAX_CONTROLLERS]) -> usize {
        out[0] = Sample {
            handheld: true,
            device: 1,
            pad: y_state(self.0.get().1),
            ..Sample::default()
        };
        1
    }
    fn previous_pad(&self, _: u32, index: u32) -> Option<artemis_input::Pad> {
        let (last, current) = self.0.get();
        let n = last + 1 + index;
        (current - last < 17 && n < current).then(|| y_state(n))
    }
    fn rumble(&mut self, _: u32, _: Motors) -> bool {
        true
    }
    fn suspend(&mut self) -> bool {
        true
    }
}

#[derive(Clone, Default)]
struct Frames(Arc<Mutex<Vec<(i32, Instant)>>>);

impl VideoRenderer for Frames {
    fn setup(&self, _: VideoFormat) -> i32 {
        0
    }
    fn submit(&self, frame: DecodeUnit<'_>) -> DecodeResult {
        let at = Instant::now();
        self.0.lock().unwrap().push((frame.number, at));
        DecodeResult::Ok
    }
}

fn stats(samples: impl Iterator<Item = Duration>) -> (f64, f64, f64) {
    let mut ms: Vec<_> = samples.map(|d| d.as_secs_f64() * 1000.).collect();
    assert!(!ms.is_empty());
    ms.sort_by(f64::total_cmp);
    (
        ms[ms.len().div_ceil(2) - 1],
        ms.iter().sum::<f64>() / ms.len() as f64,
        ms[(ms.len() * 99).div_ceil(100) - 1],
    )
}

const PHASE: Duration = Duration::from_secs(4);
const FRAMES: u32 = 240;
const EDGES: u32 = 476; // 119 changes/s, independent of polling and video

struct Edge {
    ready: Instant,
    read: Instant,
    submitted: Instant,
}

fn sample(link: &Connection, start: Instant, hz: u32, hid_stalls: bool) -> (usize, Vec<Edge>) {
    let mut polls = 0;
    let mut sent = Vec::with_capacity(EDGES as usize);
    let settings = Settings::default();
    let interval = Cell::new((0, 0));
    let mut input = PlayingInput::new(Pads::new(Device(&interval)), &settings, &settings.stream);
    let mut next_stall = 40;
    let size = Size::new(1280, 720);
    let features = link.features().unwrap();
    let period = Duration::from_secs(1) / hz;
    let epoch = Instant::now();
    loop {
        let read = Instant::now();
        let ms = (read - epoch).as_millis() as u64;
        let elapsed = read.saturating_duration_since(start).min(PHASE);
        let n = (elapsed.as_nanos() * u128::from(EDGES) / PHASE.as_nanos()) as u32;
        let last = interval.get().1;
        interval.set((last, n));
        let mut change = if n - last < 17 { last + 1 } else { n };
        polls += usize::from(read >= start);
        input.sample(ms);
        assert!(input.submit(
            ms,
            features,
            size,
            size,
            |packet| {
                if n > 0 && matches!(packet, Input::Controller(_)) {
                    sent.push(Edge {
                        ready: start + PHASE * change / EDGES,
                        read,
                        submitted: Instant::now(),
                    });
                    change += 1;
                }
                link.send(Command::Input(packet))
            },
            |_| {}
        ));
        if n == EDGES {
            return (polls, sent);
        }
        // Same rebase rule as GameplayClock. Never catch up missed polls.
        let wait = if hid_stalls && n >= next_stall {
            next_stall += 40;
            Duration::from_millis(24)
        } else {
            period
        };
        thread::sleep((read + wait).saturating_duration_since(Instant::now()));
    }
}

#[test]
#[ignore = "wall-clock direct GameStream timing, run alone in release mode"]
fn controller_delivery() {
    let _guard = SESSION.lock().unwrap();
    let host = Host::new();
    let protocol = Protocol::EncryptedControl;
    let audio = media::Socket::bind();
    let video = media::Socket::bind();
    let mut control = Control::bind(protocol);
    let mut rtsp = rtsp::Server::bind([audio.port(), video.port(), control.port()], protocol);
    let frames = Frames::default();
    let (mut owner, ..) = host.start(
        host.endpoint.clone(),
        protocol,
        rtsp.port(),
        frames.clone(),
        media::Probe::default(),
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut negotiated = false;
    let mut peer = None;
    while !owner.can_present() || peer.is_none() || control.started != [true, true] {
        assert!(Instant::now() < deadline && !owner.finished());
        negotiated = negotiated || rtsp.poll();
        peer = peer.or_else(|| video.ping());
        control.poll();
    }
    let peer = peer.unwrap();
    let mut id = 0;
    // Repeat in reverse order so neither cap always goes first.
    let trials = [(250, false), (500, false), (500, true), (250, true)];
    for (hz, stalls, hid_stalls) in trials
        .into_iter()
        .chain(trials.into_iter().rev())
        .map(|(hz, stalls)| (hz, stalls, false))
        .chain([(250, false, true), (500, false, true)])
    {
        // Give registration and the automatic neutral report their own window.
        let start = Instant::now() + Duration::from_millis(100);
        let mut issued = Vec::with_capacity(FRAMES as usize);
        let (polls, sent) = thread::scope(|scope| {
            let link = &mut owner;
            let sampler = scope.spawn(move || sample(link, start, hz, hid_stalls));
            let producer = scope.spawn(|| {
                for i in 0..FRAMES {
                    // Hold three 60 Hz frames, then release the burst together.
                    let slot = if stalls && i % 24 >= 20 {
                        i + (23 - i % 24)
                    } else {
                        i
                    };
                    let due = start + PHASE * slot / FRAMES;
                    thread::sleep(due.saturating_duration_since(Instant::now()));
                    id += 1;
                    issued.push((i32::from(id), Instant::now()));
                    video.video(peer, id);
                }
            });
            while Instant::now() < start + PHASE + Duration::from_millis(100) {
                control.poll();
            }
            producer.join().unwrap();
            sampler.join().unwrap()
        });
        let received = std::mem::take(&mut control.gamepad);
        let packets: Vec<_> = received.into_iter().filter(|t| *t >= start).collect();
        // Changes alternate buttons on one reliable channel. A missing or extra
        // packet would invalidate ordinal matching, so fail the entire run.
        assert_eq!(packets.len(), sent.len());
        assert_eq!(sent.len(), EDGES as usize);
        let callbacks = std::mem::take(&mut *frames.0.lock().unwrap());
        assert_eq!(callbacks.len(), issued.len());
        let source_gap = stats(issued.windows(2).map(|w| w[1].1 - w[0].1));
        let frame_gap = stats(callbacks.windows(2).map(|w| w[1].1 - w[0].1));
        let video_delay = stats(callbacks.iter().zip(&issued).map(|((a, end), (b, begin))| {
            assert_eq!(a, b);
            *end - *begin
        }));
        let pickup = stats(sent.iter().map(|edge| edge.read - edge.ready));
        let arrivals = packets.iter().zip(&sent);
        let transport = stats(arrivals.clone().map(|(end, edge)| {
            end.checked_duration_since(edge.submitted)
                .expect("mismatched controller report")
        }));
        let total = stats(arrivals.map(|(end, edge)| *end - edge.ready));
        println!(
            "hz={hz} stalls={stalls} hid_stalls={hid_stalls} polls={polls} edges={}/{EDGES} median/mean/p99 ms \
             pickup={pickup:.3?} submit_to_host={transport:.3?} ready_to_host={total:.3?} \
             video_callback={video_delay:.3?} source_gap={source_gap:.3?} frame_gap={frame_gap:.3?}",
            sent.len()
        );
    }
    owner.stop_with_pump(|| control.poll()).unwrap();
}
