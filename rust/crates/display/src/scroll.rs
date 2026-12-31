//! Touch moves a temporary viewport. Commit one focus change when it settles.
use crate::{layout::Line, Action, Layout, Page};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub(crate) tabs: bool,
    // The normal controller viewport ends at this line. Offset reveals
    // part of the following line without moving the controller cursor.
    pub(crate) bottom: usize,
    pub(crate) offset: usize,
}

impl Page {
    pub(crate) fn content_scroll(&self) -> Option<Position> {
        self.scroll.filter(|p| !p.tabs)
    }

    pub(crate) fn tab_scroll(&self) -> Option<Position> {
        self.scroll.filter(|p| p.tabs)
    }

    /// Compare transient positions to redraw only when a pixel changed.
    pub fn scroll_position(&self) -> Option<Position> {
        self.scroll
    }

    /// Logical pixels above the viewport of a list.
    pub fn scrolled(&self) -> usize {
        let offset = self.content_scroll().map_or(0, |p| p.offset);
        self.bottom_line().saturating_sub(self.min_bottom()) * crate::layout::LIST_PITCH + offset
    }

    /// Stop on the nearest visible row without activating an offscreen item.
    pub fn stop_scroll(&mut self) -> Option<Action> {
        self.scroll.take()?.finish(self)
    }

    pub(crate) fn min_bottom(&self) -> usize {
        match self.library.first() {
            Some((_, Line::Bar)) => 2,
            _ if self.layout == Layout::Grid => 1,
            _ => crate::layout::LIST_SLOTS - 1,
        }
    }
}

impl Position {
    pub(crate) fn start(page: &Page, tabs: bool) -> Option<Self> {
        let bottom = if tabs {
            if !page.focus_tab_swipes || page.tabs.len() <= 7 {
                return None;
            }
            page.resting_tab_bottom()
        } else {
            if page.total_lines() <= page.min_bottom() + 1 {
                return None;
            }
            page.selected()
                .map(|_| page.resting_line())?
                .max(page.min_bottom())
        };
        Some(Self {
            tabs,
            bottom,
            offset: 0,
        })
    }

    // Distance between consecutive controller viewports. The first app
    // viewport loses both the profile bar and one row of covers.
    pub(crate) fn pitch(self, page: &Page) -> usize {
        if self.tabs {
            return Page::TAB_SPACING;
        }
        if !page.library.is_empty() {
            return match page.library.first() {
                Some((_, Line::Bar)) if self.bottom == 2 => 64 + 234,
                _ if matches!(page.library.get(self.bottom), Some((_, Line::Host))) => 234 + 36,
                _ => 234,
            };
        }
        match page.layout {
            Layout::List => crate::layout::LIST_PITCH,
            Layout::Overlay => page.overlay_rows().1,
            Layout::Grid => 264,
        }
    }

    /// Return the actual travel, including any clamping at an edge.
    fn shift(&mut self, page: &Page, pixels: i32) -> i32 {
        let (first, end) = if self.tabs {
            (6, page.tabs.len())
        } else {
            (page.min_bottom(), page.total_lines())
        };
        let mut offset = self.offset as i32 + pixels;
        while offset < 0 && self.bottom > first {
            self.bottom -= 1;
            offset += self.pitch(page) as i32;
        }
        while self.bottom + 1 < end && offset >= self.pitch(page) as i32 {
            offset -= self.pitch(page) as i32;
            self.bottom += 1;
        }
        self.offset = if self.bottom + 1 < end {
            offset.max(0) as usize
        } else {
            0
        };
        pixels - (offset - self.offset as i32)
    }

    fn nearest(self, page: &Page) -> usize {
        self.bottom + usize::from(self.offset * 2 >= self.pitch(page))
    }

    fn finish(self, page: &mut Page) -> Option<Action> {
        let line = self.nearest(page);
        let end = if self.tabs {
            page.tabs.len()
        } else {
            page.total_lines()
        };
        if line >= end || line == Self::start(page, self.tabs)?.bottom {
            return None;
        }
        if self.tabs {
            return Some(Action::ScrollTabs(line));
        }
        page.selected = page.vertical(page.selected()?, line);
        Some(Action::Focus(page.selected))
    }
}

#[derive(Default)]
pub(crate) struct Pan {
    history: [(u64, i32); 5],
    pub position: Option<Position>,
    coast: Option<Coast>,
}

struct Coast {
    start: u64,
    duration: f32,
    distance: i32,
    travelled: i32,
}

impl Pan {
    pub fn begin(&mut self, now: u64, y: i32) {
        self.history.fill((now, y));
        self.coast = None;
    }

    pub fn track(&mut self, page: &Page, now: u64, y: i32) {
        let (last, previous) = self.history[4];
        if let Some(p) = &mut self.position {
            p.shift(page, previous - y);
        }
        // Always follow the newest point but keep enough history to measure
        // velocity even when input arrives every millisecond.
        if now > last && now.saturating_sub(self.history[3].0) >= 16 {
            self.history.rotate_left(1);
        }
        self.history[4] = (now, y);
    }

    fn velocity(&self, now: u64) -> f32 {
        let (last, y) = self.history[4];
        if now.saturating_sub(last) > 60 {
            return 0.;
        }
        let Some(&(start, from)) = self
            .history
            .iter()
            .find(|&&(t, _)| (8..=100).contains(&last.saturating_sub(t)))
        else {
            return 0.;
        };
        let speed = (from - y) as f32 * 1000. / (last - start) as f32;
        if speed.abs() < 180. {
            0.
        } else {
            speed.clamp(-2400., 2400.)
        }
    }

    pub fn release(&mut self, page: &mut Page, now: u64, drag: i32) -> Option<Action> {
        let mut target = self.position?;
        let speed = self.velocity(now);
        // Borealis pan_gesture.cpp uses 3000 logical pixels/s². Snap the
        // projected stop to a controller viewport, shortening travel at edges.
        let mut distance = target.shift(page, (speed * speed.abs() / 6000.).round() as i32);
        // Keep a deliberate short swipe useful even on tall cover tiles.
        let advance = if drag.abs() >= 48
            && speed == 0.
            && target.offset != 0
            && Position::start(page, target.tabs).is_some_and(|p| p.bottom == target.nearest(page))
        {
            drag > 0
        } else {
            target.nearest(page) > target.bottom
        };
        let snap = if advance {
            target.pitch(page) as i32
        } else {
            0
        };
        distance += target.shift(page, snap - target.offset as i32);
        if distance == 0 || self.history[0].0 == now {
            self.position = None;
            return target.finish(page);
        }
        let duration = if speed == 0. {
            110.
        } else {
            (2000. * distance.abs() as f32 / speed.abs()).clamp(70., 800.)
        };
        self.coast = Some(Coast {
            start: now,
            duration,
            distance,
            travelled: 0,
        });
        None
    }

    pub fn tick(&mut self, page: &mut Page, now: u64) -> Option<Action> {
        let coast = self.coast.as_mut()?;
        let t = (now.saturating_sub(coast.start) as f32 / coast.duration).min(1.);
        let travelled = (coast.distance as f32 * t * (2. - t)).round() as i32;
        let position = self.position.as_mut()?;
        position.shift(page, travelled - coast.travelled);
        coast.travelled = travelled;
        if travelled == coast.distance {
            self.coast = None;
            return self.position.take()?.finish(page);
        }
        None
    }
}
