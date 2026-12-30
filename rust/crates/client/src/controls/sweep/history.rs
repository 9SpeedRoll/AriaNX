//! Read once before connecting. Only the capture worker advances progress
//! after the complete JSON has been renamed. Two slots tolerate a torn write.
use super::{Sweep, ARMS};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct History {
    #[serde(skip)]
    key: String,
    generation: u64,
    pub(super) seed: u64,
    pub(super) counts: [u64; 3],
    pub(super) series: Option<u64>,
    next: u8,
}

fn slot(dir: &Path, key: &str, n: u64) -> PathBuf {
    dir.join(format!("display_t3_{key}_{}.state", n % 2))
}

impl History {
    pub(crate) fn load(home: &Path, key: String, seed: u64) -> Self {
        let dir = home.join("benchmarks");
        let saved = (0..2)
            .filter_map(|i| {
                let data = std::fs::read(slot(&dir, &key, i)).ok()?;
                serde_json::from_slice::<Self>(&data).ok()
            })
            .filter(|s| s.series.is_none() || (2..=ARMS.len() as u8 + 1).contains(&s.next))
            .max_by_key(|s| s.generation)
            .unwrap_or_else(|| Self {
                seed,
                ..Self::default()
            });
        Self { key, ..saved }
    }

    pub(crate) fn save(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::write(
            slot(dir, &self.key, self.generation),
            serde_json::to_vec(self)?,
        )
    }
}

impl Sweep {
    pub(crate) fn progress(&self, attempt: u8) -> History {
        let mut h = self.history.clone();
        h.generation = h.generation.saturating_add(1);
        if attempt == 1 {
            // Count assigned trials, including failed follow-ups, to avoid
            // preferentially retrying interventions that appear to work.
            if let Some(i) = self.baseline.index().filter(|_| !self.events.is_empty()) {
                h.counts[i] = h.counts[i].saturating_add(1);
            }
            if self.continue_extended && h.series.is_none() {
                h.series = Some(self.series);
                h.next = 2;
            }
        } else if attempt > ARMS.len() as u8 {
            h.series = None;
            h.next = 0;
        } else {
            h.next = attempt + 1;
        }
        h
    }

    pub(crate) fn next(&self, attempt: u8) -> Option<(u8, Self)> {
        if let Some(watch) = &self.starts {
            return (!watch.bank.check() && attempt < super::STARTS).then(|| {
                let mut next = Self::starts(self.series, watch.hits());
                next.starts.as_mut().unwrap().bank = watch.bank;
                (attempt + 1, next)
            });
        }
        if !self.continue_extended {
            return None;
        }
        let history = self.progress(attempt);
        let number = history.next;
        let mut s = Self::pass(history.series?, number)?;
        s.history = history;
        Some((number, s))
    }
}
