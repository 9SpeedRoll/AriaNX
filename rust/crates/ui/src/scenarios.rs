//! Global Performance profiles. Never modify a named host profile or its binding.
use crate::{Control, Error, Field, Label::Frontend, Row};
use artemis_settings::{
    PacingPreset::{self, *},
    Settings,
};

#[derive(Clone, Copy)]
struct Tuning {
    pacing: PacingPreset,
    jitter: bool,
    spike: bool,
    gradual: bool,
    preallocate: bool,
    socket: bool,
}

const BASE: Tuning = Tuning {
    pacing: Extreme,
    jitter: false,
    spike: false,
    gradual: false,
    preallocate: false,
    socket: false,
};
const REMOTE: Tuning = Tuning {
    pacing: LowLatency,
    socket: true,
    ..BASE
};
const STABLE: Tuning = Tuning {
    pacing: Balanced,
    ..BASE
};
const JITTER: Tuning = Tuning {
    pacing: Smooth,
    jitter: true,
    ..BASE
};
const SPIKES: Tuning = Tuning {
    spike: true,
    preallocate: true,
    socket: true,
    ..JITTER
};
const MOBILE: Tuning = Tuning {
    gradual: true,
    socket: true,
    ..JITTER
};
const FLUCTUATING: Tuning = Tuning {
    spike: true,
    ..MOBILE
};

// Several scenarios intentionally share one measured combination. Keep the
// chosen name stable across saves instead of guessing it from the switches.
const SCENARIOS: &[(&str, Tuning)] = &[
    ("Excellent local Wi-Fi", BASE),
    ("Competitive gaming", BASE),
    ("Excellent remote Wi-Fi", REMOTE),
    ("Stable Mesh Network VPN Direct", REMOTE),
    ("Congested Wi-Fi", STABLE),
    ("Wi-Fi with moderate jitter", JITTER),
    ("Wi-Fi with intermittent spikes over NX", SPIKES),
    ("Excellent 5G", REMOTE),
    ("Stable 4G/5G", STABLE),
    ("Fluctuating mobile data", FLUCTUATING),
    ("Persistent mobile jitter", MOBILE),
    ("Mesh Network VPN Relay (unstable)", FLUCTUATING),
    ("Moving vehicle or train", FLUCTUATING),
];

fn available(nx: bool) -> impl Iterator<Item = (&'static str, Tuning)> {
    SCENARIOS
        .iter()
        .copied()
        .filter(move |(_, t)| nx || !t.socket)
}

pub(super) fn selector(s: &Settings, nx: bool) -> Row {
    let g = &s.global;
    let p = &s.stream;
    let mut options = vec![Frontend("Custom")];
    let mut selected = 0;
    for (name, t) in available(nx) {
        if name == g.performance_profile
            && p.pacing_preset() == t.pacing
            && p.frames_queue_size == 3
            && p.adaptive_socket_buffer == t.socket
            && g.jitter_buffer == t.jitter
            && g.spike_buffer == t.spike
            && g.gradual_release == t.gradual
            && g.preallocate_frames == t.preallocate
        {
            selected = options.len();
        }
        options.push(Frontend(name));
    }
    Row::new(
        Field::PerformanceProfile,
        Frontend("Performance profile"),
        Control::Choice { selected, options },
    )
}

pub(super) fn apply(s: &mut Settings, nx: bool, index: usize) -> Result<(), Error> {
    let g = &mut s.global;
    if index == 0 {
        // Custom keeps the current values for manual editing.
        g.performance_profile.clear();
        return Ok(());
    }
    let (name, t) = available(nx).nth(index - 1).ok_or(Error::Invalid)?;
    g.performance_profile = name.into();
    g.jitter_buffer = t.jitter;
    g.spike_buffer = t.spike;
    g.gradual_release = t.gradual;
    g.preallocate_frames = t.preallocate;
    s.stream.set_pacing_preset(t.pacing);
    s.stream.frames_queue_size = 3;
    s.stream.adaptive_socket_buffer = t.socket;
    Ok(())
}

pub(super) fn detail(index: usize, nx: bool) -> Option<String> {
    let (_, tuning) = available(nx).nth(index.checked_sub(1)?)?;
    let suffix = if tuning.socket {
        " + adaptive socket"
    } else {
        ""
    };
    Some(format!("{}{suffix}", tuning.pacing.label()))
}
