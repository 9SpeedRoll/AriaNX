//! Keep the CPU overlay and the deko3d texture in sync. A menu navigation
//! event changes a few rows, but uploading a docked frame costs over 8 MB.
use artemis_display::{Frame, Layout, Mode, Page, Renderer};

#[derive(Default)]
pub(crate) struct Layer {
    renderer: Option<Renderer>,
    frame: Option<Frame>,
    current: Option<Page>,
    mode: Mode,
}

fn same(a: &Page, b: &Page) -> bool {
    a.layout == Layout::Overlay
        && b.layout == Layout::Overlay
        && a.confirmation.is_none()
        && b.confirmation.is_none()
        && a.title == b.title
        && a.selected == b.selected
        && a.footer == b.footer
        && a.tabs == b.tabs
        && a.tab == b.tab
        && a.rows.len() == b.rows.len()
        && a.rows.iter().zip(&b.rows).all(|(a, b)| {
            a.art.is_none()
                && b.art.is_none()
                && a.label == b.label
                && a.detail == b.detail
                && a.percent == b.percent
                && a.disabled == b.disabled
                && a.running == b.running
                && a.favorite == b.favorite
                && a.hide_star == b.hide_star
        })
}

impl Layer {
    pub fn reset(&mut self) {
        self.current = None;
    }

    /// Returns true if a previous overlay must be cleared or a new one drawn.
    pub fn update(&mut self, mode: Mode, next: Option<Page>) -> bool {
        if self.mode == mode
            && match (&self.current, &next) {
                (Some(a), Some(b)) => same(a, b),
                (None, None) => true,
                _ => false,
            }
        {
            return false;
        }
        self.mode = mode;
        self.current = next;
        true
    }

    pub fn page(&self) -> Option<&Page> {
        self.current.as_ref()
    }

    pub fn draw(&mut self) -> Option<&mut Frame> {
        let page = self.current.as_ref()?;
        if self.frame.as_ref().is_none_or(|f| f.mode() != self.mode) {
            self.frame = Some(Frame::new(self.mode));
        }
        let frame = self.frame.as_mut()?;
        for px in frame.rgba_mut().as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[0, 0, 0, 160]);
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
