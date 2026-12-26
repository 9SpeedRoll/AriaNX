//! Keep the live HUD, keyboard and text panels on a separate SDL texture.
//! Only the menu owns benchmark state, even while it is hidden.
use crate::{hud::Hud, ui::Ui};
use artemis_client::{
    control::{Result, Transport},
    controls::StreamMenu,
};
use artemis_display::{Mode, Page};
use std::time::{Duration, Instant};

pub struct Dashboard {
    pub renderer: Hud,
    corner: i32,
    updated: Instant,
    dirty: bool,
}

impl Dashboard {
    pub fn new(corner: i32) -> Self {
        Self {
            renderer: Hud::default(),
            corner,
            updated: Instant::now(),
            dirty: true,
        }
    }
    pub fn invalidate(&mut self) {
        self.dirty = true;
        self.renderer.reset();
    }

    /// Update the overlay independently of the decoder. The caller presents
    /// the previous SDL video texture if this changed between decoded frames.
    pub fn refresh<T: Transport + Clone + Send + 'static>(
        &mut self,
        ui: &Ui,
        menu: &mut StreamMenu<T>,
        typing: bool,
        input_only: bool,
    ) -> Result<bool> {
        let mode = Mode::Handheld;
        let hidden = typing || (input_only && !menu.visible());
        let changed = !hidden && self.renderer.update(mode, menu.overlay(), self.corner);
        let periodic =
            menu.visible() && !typing && self.updated.elapsed() >= Duration::from_millis(50);
        if !(self.dirty || changed || periodic) {
            return Ok(false);
        }
        if typing {
            // A typing prompt can temporarily cover a performance page.
            ui.overlay(Some(&key_help()), &mut Hud::default())?;
        } else if hidden {
            ui.window.overlay(None)?;
        } else if let Some(grid) = menu.keyboard_frame(mode) {
            ui.window.overlay(Some(grid))?;
        } else {
            let mut page = menu.page();
            if let Some(page) = &mut page {
                page.theme = artemis_display::Theme::AriaDark;
                // Without a controller, name the keys that work.
                if page.layout == artemis_display::Layout::Overlay
                    && !page.mouse_hints
                    && !ui.window.has_pad()
                {
                    page.footer_status = true;
                    page.footer = if page.tabs.is_empty() {
                        "Esc  Back      Enter  Select".into()
                    } else {
                        "Esc  Back      Enter  Select      Tab  Next".into()
                    };
                }
            }
            ui.overlay(page.as_ref(), &mut self.renderer)?;
        }
        self.dirty = false;
        self.updated = Instant::now();
        Ok(true)
    }
}

fn key_help() -> Page {
    let mut page = Page::rows(
        "Text input",
        [
            "Typing sends text directly to the host",
            "F9 or Esc    Finish typing",
        ],
    );
    page.layout = artemis_display::Layout::Overlay;
    page.footer = "F9  Done".into();
    page.theme = artemis_display::Theme::AriaDark;
    page
}
