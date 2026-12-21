//! Short-lived onscreen diagnostics, independent of SD log recording.
//! This is a closed list of events. Never accept formatted messages, error
//! strings, input, URLs, host names, titles or file contents at this boundary.
use artemis_display::{Frame, Labels};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Enabled,
    Online,
    Offline,
    MeshChanged,
    HostJobFinished,
    SettingsClosed,
    ProfilesClosed,
    ActionFailed,
    LogWriteFailed,
    StreamClosed,
    #[cfg(any(test, feature = "stream-hud"))]
    VideoStarted,
    #[cfg(any(test, feature = "stream-hud"))]
    VideoGap(crate::hud::Stage),
    #[cfg(any(test, feature = "stream-hud"))]
    Keyframe(u8),
    #[cfg(any(test, feature = "stream-hud"))]
    Link(bool),
    #[cfg(any(test, feature = "stream-hud"))]
    DecoderErrors(u64),
    #[cfg(any(test, feature = "stream-hud"))]
    Discarded(u64),
}

impl Event {
    fn text(self) -> String {
        use Event::*;
        match self {
            Enabled => "Debug view enabled",
            Online => "Network available",
            Offline => "Network unavailable",
            MeshChanged => "Remote access changed",
            HostJobFinished => "Host task finished",
            SettingsClosed => "Returned from settings",
            ProfilesClosed => "Returned from profiles",
            ActionFailed => "Action failed",
            LogWriteFailed => "Log write failed",
            StreamClosed => "Stream closed",
            #[cfg(any(test, feature = "stream-hud"))]
            VideoStarted => "First frame displayed",
            #[cfg(any(test, feature = "stream-hud"))]
            VideoGap(stage) => stage.label(),
            #[cfg(any(test, feature = "stream-hud"))]
            Keyframe(n) => return format!("Keyframe request #{n} queued"),
            #[cfg(any(test, feature = "stream-hud"))]
            Link(true) => "Connection degraded",
            #[cfg(any(test, feature = "stream-hud"))]
            Link(false) => "Connection stable",
            #[cfg(any(test, feature = "stream-hud"))]
            DecoderErrors(n) => return format!("Decoder errors +{n}"),
            #[cfg(any(test, feature = "stream-hud"))]
            Discarded(n) => return format!("Dropped packets +{n}"),
        }
        .into()
    }
}

#[cfg(any(test, feature = "stream-hud"))]
#[derive(Default)]
struct Counters {
    errors: u64,
    discarded: u64,
    displayed: bool,
    poor: Option<bool>,
}

#[derive(Default)]
pub struct DebugView {
    enabled: bool,
    online: Option<bool>,
    lines: [Option<Event>; 3],
    labels: Option<Labels>,
    #[cfg(any(test, feature = "stream-hud"))]
    previous: Counters,
}

impl DebugView {
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) -> bool {
        if self.enabled == enabled {
            return false;
        }
        // Forget all history and counters immediately when turned off.
        *self = Self {
            enabled,
            ..Self::default()
        };
        if enabled {
            self.push(Event::Enabled);
        }
        true
    }

    pub fn network(&mut self, available: bool) -> bool {
        if !self.enabled || self.online == Some(available) {
            return false;
        }
        self.online = Some(available);
        self.push(if available {
            Event::Online
        } else {
            Event::Offline
        });
        true
    }

    pub fn push(&mut self, event: Event) {
        if self.enabled {
            self.lines.rotate_left(1);
            self.lines[2] = Some(event);
        }
    }

    /// Call at telemetry cadence. A true result requires a redraw, including
    /// when the setting changed to Off. Suppress events from before opt-in.
    #[cfg(any(test, feature = "stream-hud"))]
    pub fn update(&mut self, enabled: bool, sample: &artemis_playback::telemetry::Metrics) -> bool {
        let toggled = self.set_enabled(enabled);
        if !enabled {
            return toggled;
        }
        let now = Counters {
            errors: sample.decode_errors,
            discarded: sample.discarded_packets,
            displayed: sample.presented > 0,
            poor: sample.connection_poor,
        };
        let before = self.lines;
        let prev = std::mem::replace(&mut self.previous, now);
        if self.previous.displayed && !prev.displayed && !toggled {
            self.push(Event::VideoStarted);
        }
        if self.previous.poor != prev.poor {
            if let Some(poor) = self.previous.poor {
                self.push(Event::Link(poor));
            }
        }
        if !toggled {
            if self.previous.discarded > prev.discarded {
                self.push(Event::Discarded(self.previous.discarded - prev.discarded));
            }
            if self.previous.errors > prev.errors {
                self.push(Event::DecoderErrors(self.previous.errors - prev.errors));
            }
        }
        toggled || self.lines != before
    }

    /// Overwrite the complete panel on an already-rendered frame. The caller
    /// clears the previous panel when changing corners or hiding diagnostics.
    pub fn draw(&mut self, frame: &mut Frame, corner: i32) {
        if !self.enabled {
            return;
        }
        let x = if matches!(corner, 1 | 3) { 942 } else { 18 };
        let y = if matches!(corner, 2 | 3) { 638 } else { 8 };
        frame.fill_rect([x, y, 320, 74], [22, 19, 33, 236]);
        frame.fill_rect([x, y, 4, 74], [255, 167, 204, 255]);
        let labels = self.labels.get_or_insert_with(Labels::default);
        for (i, event) in self.lines.iter().flatten().enumerate() {
            labels.draw(
                frame,
                [x + 14, y + 5 + i * 22, 296],
                &event.text(),
                18,
                [244, 242, 251, 255],
                false,
            );
        }
    }

    pub fn console(&self) -> String {
        let mut out = String::new();
        for event in self.lines.iter().flatten() {
            out.push_str("\n[debug] ");
            out.push_str(&event.text());
        }
        out
    }
}

#[cfg(test)]
mod tests;
