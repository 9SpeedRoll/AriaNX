//! The display keeps only completed one-second transfer samples. Graphs share
//! a time axis, with a separate, labeled peak for each direction.
use crate::{bulk::Traffic, icon, theme::*};
use gpui::{Div, div, prelude::*, px, rgb};
use std::collections::VecDeque;

const SAMPLES: usize = 30;

#[derive(Default)]
pub(super) struct History(VecDeque<Traffic>);

fn rate(bps: u64) -> (String, &'static str) {
    match bps {
        0..=999 => (bps.to_string(), "bit/s"),
        1_000..=999_949 => (format!("{:.1}", bps as f64 / 1_000.), "kbit/s"),
        _ => (format!("{:.1}", bps as f64 / 1_000_000.), "Mbit/s"),
    }
}

fn clock(ms: u64) -> String {
    let s = ms / 1000;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

impl History {
    pub fn active(&self) -> bool {
        !self.0.is_empty()
    }

    pub fn push(&mut self, sample: Option<Traffic>) {
        let Some(sample) = sample else {
            self.0.clear();
            return;
        };
        if let Some(last) = self.0.back() {
            if *last == sample {
                return;
            }
            // A restart or missing update breaks the continuity of the graph.
            if sample.elapsed_ms <= last.elapsed_ms || sample.elapsed_ms - last.elapsed_ms > 1800 {
                self.0.clear();
            }
        }
        if self.0.len() == SAMPLES {
            self.0.pop_front();
        }
        self.0.push_back(sample);
    }

    fn row(&self, outbound: bool, compact: bool) -> Div {
        let field = |s: &Traffic| {
            if outbound {
                s.to_switch_bps
            } else {
                s.to_pc_bps
            }
        };
        let ink = if outbound { ACCENT } else { SECONDARY };
        let scale = self.0.iter().map(field).max().unwrap_or(0);
        let (peak, unit) = rate(scale);
        let (value, suffix) = rate(self.0.back().map(field).unwrap_or(0));
        let h = if compact { 42. } else { 56. };
        let mut bars = div().flex().items_end().gap_1().h(px(h)).w_full();
        for i in 0..SAMPLES {
            let sample = (i + self.0.len())
                .checked_sub(SAMPLES)
                .and_then(|j| self.0.get(j));
            let level = sample.map(field).unwrap_or(0) as f32 / scale.max(1) as f32;
            bars = bars.child(
                div()
                    .flex_1()
                    .h(px(h * level))
                    .bg(rgb(if i == SAMPLES - 1 { TEXT } else { ink }))
                    .rounded_t(px(2.)),
            );
        }
        div()
            .flex()
            .items_center()
            .gap_6()
            .py(px(if compact { 16. } else { 24. }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .w(px(180.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .aria_text()
                            .child(icon(if outbound { "up" } else { "down" }, 18., ink))
                            .child(if outbound { "To Switch" } else { "To PC" }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(div().aria_heading(HERO).text_color(rgb(ink)).child(value))
                            .child(div().aria_caption().child(suffix)),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .aria_caption()
                            .child(format!("Peak {peak} {unit}")),
                    )
                    .child(bars)
                    .child(div().w_full().h(px(1.)).bg(rgb(LINE))),
            )
    }

    pub fn panel(&self, compact: bool) -> Div {
        let Some(latest) = self.0.back() else {
            return div();
        };
        let count = self.0.len();
        div()
            .flex()
            .flex_col()
            .gap(px(if compact { 16. } else { 24. }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .aria_heading(if compact { TITLE } else { HERO })
                            .child("Streaming to Switch"),
                    )
                    .child(
                        div()
                            .aria_heading(DIALOG)
                            .text_color(rgb(ACCENT))
                            .child(clock(latest.elapsed_ms)),
                    ),
            )
            .child(
                div()
                    .bg(rgb(PANEL))
                    .rounded(px(GROUP_RADIUS))
                    .px_6()
                    .child(self.row(true, compact))
                    .child(div().h(px(1.)).bg(rgb(LINE)))
                    .child(self.row(false, compact))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .pb_4()
                            .aria_caption()
                            .child(if count == 1 {
                                "First sample".to_owned()
                            } else {
                                format!("Last {count} samples")
                            })
                            .child("Now"),
                    ),
            )
    }

    // Hidden offline layout exercise, never injected into a real connection.
    pub fn smoke() -> Self {
        let mut h = Self::default();
        for i in 1..=30 {
            h.push(Some(Traffic {
                elapsed_ms: 7_200_000 + i * 1000,
                to_switch_bps: 20_000_000 + i * 777_123 % 9_000_000,
                to_pc_bps: 815_000 + i * 21_900 % 150_000,
            }));
        }
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_are_decimal_and_duration_does_not_wrap_at_midnight() {
        assert_eq!(rate(340_100), ("340.1".into(), "kbit/s"));
        assert_eq!(rate(12_500_000), ("12.5".into(), "Mbit/s"));
        assert_eq!(rate(0), ("0".into(), "bit/s"));
        assert_eq!(clock(90_061_999), "25:01:01");
    }

    #[test]
    fn bounded_history_clears_on_stop_gaps_and_new_sessions() {
        let mut history = History::smoke();
        let mut last = *history.0.back().unwrap();
        history.push(Some(last));
        last.elapsed_ms += 1000;
        history.push(Some(last));
        assert_eq!(history.0.len(), SAMPLES);
        last.elapsed_ms += 2000;
        history.push(Some(last));
        assert_eq!(history.0.len(), 1);
        last.elapsed_ms = 1000;
        history.push(Some(last));
        assert_eq!(history.0.len(), 1);
        history.push(None);
        assert!(!history.active());
    }
}
