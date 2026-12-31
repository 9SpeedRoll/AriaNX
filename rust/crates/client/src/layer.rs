//! Keep the CPU overlay and the deko3d texture in sync. A menu navigation
//! event changes a few rows, but uploading a docked frame costs over 8 MB.
use artemis_display::{Frame, Layout, Mode, Page, Renderer};
use artemis_video::{
    presentation::{DisplayTransform, ScaleMode},
    upscaling::Filters,
};

/// Video can change independently of the overlay, for example when two
/// fingers zoom a static desktop. Remember only successful presentations.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct VideoView {
    pub output: Mode,
    pub scale: ScaleMode,
    pub transform: DisplayTransform,
    pub filters: Filters,
    pub full_range: bool,
}

impl VideoView {
    pub fn needs_draw(self, previous: Option<Self>, fresh: bool, overlay_changed: bool) -> bool {
        fresh || overlay_changed || previous != Some(self)
    }
}

/// The canvas behind the live dashboard. The caller owns its right side.
pub(crate) struct Dashboard<'a> {
    pub frame: &'a mut Frame,
    /// None if the canvas has more than the two fixed panels.
    pub menu_revision: Option<u64>,
    /// The right side was cleared and must be painted again.
    pub cleared: bool,
}

#[derive(Default)]
pub(crate) struct Layer {
    renderer: Option<Renderer>,
    frame: Option<Frame>,
    current: Option<Page>,
    mode: Mode,
    dashboard_cached: bool,
    // The canvas already holds this menu beside a painted live panel.
    split: bool,
    // Never reset the revision when the menu closes. An older GPU surface
    // may still have a valid, but different, left panel at the same size.
    dashboard_revision: u64,
}

fn same(a: &Page, b: &Page, ignore_readings: bool) -> bool {
    a.layout == Layout::Overlay
        && b.layout == Layout::Overlay
        && a.theme == b.theme
        && a.note == b.note
        && a.confirmation.is_none()
        && b.confirmation.is_none()
        && a.mouse_hints == b.mouse_hints
        && a.title == b.title
        && a.selected == b.selected
        && a.scroll_position() == b.scroll_position()
        && a.footer == b.footer
        && a.tabs == b.tabs
        && a.tab == b.tab
        && a.rows.len() == b.rows.len()
        && a.rows.iter().zip(&b.rows).all(|(a, b)| {
            a.art.is_none()
                && b.art.is_none()
                && a.label == b.label
                && ((ignore_readings && a.disabled) || a.detail == b.detail)
                && a.percent == b.percent
                && a.buttons == b.buttons
                && a.button == b.button
                && a.disabled == b.disabled
                && a.running == b.running
                && a.favorite == b.favorite
                && a.hide_star == b.hide_star
        })
}

impl Layer {
    /// Compare without committing a page. Navigation, scroll, control values
    /// and notices must still repaint immediately, even on a stalled stream.
    pub(crate) fn readings_only(&self, next: Option<&Page>) -> bool {
        matches!((&self.current, next), (Some(a), Some(b)) if same(a, b, true))
    }

    pub fn reset(&mut self) {
        self.current = None;
        self.dashboard_cached = false;
        self.split = false;
    }

    /// Returns true if a previous overlay must be cleared or a new one drawn.
    pub fn update(&mut self, mode: Mode, next: Option<Page>) -> bool {
        if self.mode == mode
            && match (&self.current, &next) {
                (Some(a), Some(b)) => same(a, b, false),
                (None, None) => true,
                _ => false,
            }
        {
            return false;
        }
        // The live readings may change above the scrolled controls. Keep
        // the menu pixels only when every visible detail is unchanged.
        if self.dashboard_cached {
            let same_menu = self.mode == mode
                && self.readings_only(next.as_ref())
                && self
                    .current
                    .as_ref()
                    .zip(next.as_ref())
                    .is_some_and(|(a, b)| {
                        a.visible_rows() == b.visible_rows()
                            && a.visible_rows()
                                .all(|i| a.rows[i].detail == b.rows[i].detail)
                    });
            if !same_menu {
                self.dashboard_cached = false;
            }
        }
        self.mode = mode;
        self.current = next;
        true
    }

    pub fn page(&self) -> Option<&Page> {
        self.current.as_ref()
    }

    /// The live dashboard replaces its whole rectangle with straight RGBA.
    /// Reuse the surrounding menu until the viewport or panel shape changes.
    /// Navigation then repaints the menu alone, not the readings beside it.
    pub fn dashboard(&mut self) -> Option<Dashboard<'_>> {
        let page = self.current.as_ref()?;
        let standard = page.layout == Layout::Overlay
            && !page.mouse_hints
            && page.confirmation.is_none()
            && page.pairing.is_none()
            && page.link.is_none();
        let mut cleared = !standard;
        if !self.dashboard_cached {
            match (&mut self.frame, &mut self.renderer) {
                (Some(frame), Some(renderer))
                    if standard && self.split && frame.mode() == self.mode =>
                {
                    renderer.draw_video_panel(frame, page);
                }
                _ => {
                    self.draw()?;
                    cleared = true;
                }
            }
            self.dashboard_cached = true;
            self.split = standard;
            self.dashboard_revision = self.dashboard_revision.wrapping_add(1).max(1);
        }
        Some(Dashboard {
            frame: self.frame.as_mut()?,
            menu_revision: standard.then_some(self.dashboard_revision),
            cleared,
        })
    }

    pub fn draw(&mut self) -> Option<&mut Frame> {
        self.dashboard_cached = false;
        self.split = false;
        let page = self.current.as_ref()?;
        if self.frame.as_ref().is_none_or(|f| f.mode() != self.mode) {
            self.frame = Some(Frame::new(self.mode));
        }
        let frame = self.frame.as_mut()?;
        self.renderer
            .get_or_insert_with(Renderer::default)
            .draw_video_layer(frame, page);
        Some(frame)
    }
}

/// Mirrors dashboard_upload in dashboard.h. Returns the pixels it copied.
#[cfg(test)]
pub(crate) fn upload(
    src: &[u8],
    out: Option<&mut Vec<u8>>,
    saved: &mut Option<[u64; 2]>,
    next: Option<[u64; 2]>,
    width: usize,
) -> usize {
    let scale = |v: usize| v * width / 1280;
    let mut copied = 0;
    let mut out = out;
    let mut copy = |[x, y, w, h]: [usize; 4]| {
        copied += w * h;
        if let Some(out) = &mut out {
            for y in y..y + h {
                let row = (y * width + x) * 4..(y * width + x + w) * 4;
                out[row.clone()].copy_from_slice(&src[row]);
            }
        }
    };
    match (*saved, next) {
        (Some(old), Some(new)) => {
            for (i, panel) in [[36, 34, 510, 652], [570, 34, 674, 652]].iter().enumerate() {
                if old[i] != new[i] {
                    copy(panel.map(scale));
                }
            }
        }
        _ => copy([0, 0, width, scale(720)]),
    }
    *saved = next;
    copied
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redraw_idle_video_only_when_its_view_or_overlay_changes() {
        use artemis_video::{presentation::Rotation, upscaling::UpscalingMode};

        let view = VideoView {
            output: Mode::Handheld,
            scale: ScaleMode::Fit,
            transform: DisplayTransform::default(),
            filters: Filters::default(),
            full_range: false,
        };
        assert!(view.needs_draw(None, false, false));
        assert!(!view.needs_draw(Some(view), false, false));
        assert!(view.needs_draw(Some(view), true, false));
        assert!(view.needs_draw(Some(view), false, true));

        let mut previous = view;
        let mut current = view;
        let mut check = |updated: VideoView| {
            assert!(updated.needs_draw(Some(previous), false, false));
            assert!(!updated.needs_draw(Some(updated), false, false));
            previous = updated;
        };
        current.transform.zoom = 2.;
        check(current);
        current.transform.pan = [0.3, -0.1];
        check(current);
        current.transform.rotation = Rotation::Deg90;
        check(current);
        current.scale = ScaleMode::Fill;
        check(current);
        current.output = Mode::Docked;
        check(current);
        current.filters.mode = UpscalingMode::Fsr1;
        check(current);
        current.filters.rcas = true;
        check(current);
        current.filters.rcas_strength = 0.25;
        check(current);
        current.filters.dithering = true;
        check(current);
        current.filters.dithering_strength = 2.;
        check(current);
        current.full_range = true;
        check(current);
    }

    fn page(selected: usize) -> Page {
        let mut p = Page::rows("Quick actions", ["Keyboard", "Mouse"]);
        p.layout = Layout::Overlay;
        p.selected = selected;
        p
    }
    #[test]
    fn skip_unchanged_layers_and_clear_on_dismissal() {
        let mut layer = Layer::default();
        assert!(!layer.update(Mode::Handheld, None));
        assert!(layer.update(Mode::Handheld, Some(page(0))));
        let frame = layer.draw().unwrap();
        assert_eq!(&frame.rgba()[..4], &[0, 0, 0, 160]);
        assert!(frame.rgba().as_chunks::<4>().0.iter().any(|p| p[3] == 255));
        assert!(!layer.update(Mode::Handheld, Some(page(0))));
        assert!(layer.update(Mode::Handheld, Some(page(1))));
        assert_eq!(layer.page().unwrap().selected, 1);
        assert!(layer.update(Mode::Docked, Some(page(1))));
        assert_eq!(layer.draw().unwrap().mode(), Mode::Docked);
        layer.reset();
        assert!(layer.update(Mode::Docked, Some(page(1))));
        assert!(layer.update(Mode::Docked, None));
        assert!(layer.draw().is_none());
        assert!(!layer.update(Mode::Docked, None));
    }
}
