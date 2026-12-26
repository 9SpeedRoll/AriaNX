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

#[derive(Default)]
pub(crate) struct Layer {
    renderer: Option<Renderer>,
    frame: Option<Frame>,
    current: Option<Page>,
    mode: Mode,
    dashboard_height: Option<usize>,
}

fn same(a: &Page, b: &Page, ignore_readings: bool) -> bool {
    a.layout == Layout::Overlay
        && b.layout == Layout::Overlay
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
        self.dashboard_height = None;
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
        if self.dashboard_height.is_some() {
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
                self.dashboard_height = None;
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
    pub fn dashboard(&mut self, height: usize) -> Option<&mut Frame> {
        if self.dashboard_height != Some(height) {
            self.draw()?;
            self.dashboard_height = Some(height);
        }
        self.frame.as_mut()
    }

    pub fn draw(&mut self) -> Option<&mut Frame> {
        self.dashboard_height = None;
        let page = self.current.as_ref()?;
        if self.frame.as_ref().is_none_or(|f| f.mode() != self.mode) {
            self.frame = Some(Frame::new(self.mode));
        }
        let frame = self.frame.as_mut()?;
        if !page.mouse_hints {
            for px in frame.rgba_mut().as_chunks_mut::<4>().0 {
                px.copy_from_slice(&[0, 0, 0, 160]);
            }
        }
        self.renderer
            .get_or_insert_with(Renderer::default)
            .draw(frame, page);
        Some(frame)
    }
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
