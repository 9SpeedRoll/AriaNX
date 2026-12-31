//! Optional handheld controls. General and Quick Actions share the pinch setting.
//! The virtual pad still uses virtual_pad=true in virtual_controls.ini.
use crate::{layer::Layer, playing_input::PlayingInput};
use artemis_display::{Frame, Mode, Page};
use artemis_input::TouchProfile;
use artemis_pad::Backend;
use artemis_settings::{PointerMode, VirtualOptions as Options};
use std::path::Path;

mod draw;
#[cfg(test)]
mod tests;

/// One per PlayingInput. The gameplay layer is static and shares the renderer
/// texture with the menu. Nothing is allocated for the default configuration.
#[derive(Default)]
pub(crate) struct VirtualControls {
    options: Options,
    pad: Option<Frame>,
    combined: Option<Frame>,
    dirty: bool,
}

impl VirtualControls {
    pub fn load(home: &Path, input_only: bool) -> Self {
        if input_only {
            return Self::default();
        }
        let options = Options::load(home);
        Self {
            options,
            ..Self::default()
        }
    }

    /// Call before the initial controller count and each sample. Use the
    /// effective live pointer mode, including the overlay's touch toggle.
    pub fn sync<B: Backend>(
        &mut self,
        input: &mut PlayingInput<B>,
        output: Mode,
        pointer: PointerMode,
        pinch_to_zoom: bool,
    ) -> Result<(), &'static str> {
        let touch = output == Mode::Handheld && pointer != PointerMode::Disabled;
        let enabled = touch && self.options.virtual_pad;
        // Reinstalling an unchanged layout would release all held buttons.
        if self.pad.is_some() != enabled {
            let profile = enabled.then(TouchProfile::default);
            let frame = profile.as_ref().map(draw::render);
            input.set_virtual_pad(profile)?;
            self.pad = frame;
            self.dirty = true;
        }
        input.pinch = touch && pointer == PointerMode::Multitouch && pinch_to_zoom;
        Ok(())
    }

    /// Call instead of Layer::reset when the video renderer is recreated.
    pub fn reset(&mut self, layer: &mut Layer) {
        layer.reset();
        self.dirty = self.pad.is_some();
    }

    pub fn refresh(&mut self, layer: &mut Layer, output: Mode, page: Option<Page>) -> bool {
        let changed = layer.update(output, page);
        if layer.page().is_some() {
            return changed;
        }
        std::mem::take(&mut self.dirty) || changed
    }

    #[cfg(target_os = "horizon")]
    pub fn has_pad(&self) -> bool {
        self.pad.is_some()
    }

    /// A menu or keyboard replaces the pad. When only debug text is active
    /// composite over the static controls without modifying either cache.
    pub fn compose<'a>(
        &'a mut self,
        mode: Mode,
        menu_visible: bool,
        overlay: Option<&'a Frame>,
    ) -> Option<&'a [u8]> {
        let Some(pad) = self
            .pad
            .as_ref()
            .filter(|f| f.mode() == mode && !menu_visible)
        else {
            return overlay.map(Frame::rgba);
        };
        let Some(top) = overlay.filter(|f| f.mode() == mode) else {
            return Some(pad.rgba());
        };
        let out = self.combined.get_or_insert_with(|| Frame::new(mode));
        out.rgba_mut().copy_from_slice(pad.rgba());
        out.blend_layer(top);
        Some(out.rgba())
    }

    #[cfg(test)]
    fn update<'a>(
        &'a mut self,
        layer: &'a mut Layer,
        output: Mode,
        page: Option<Page>,
    ) -> Option<Option<&'a [u8]>> {
        self.refresh(layer, output, page)
            .then(|| self.compose(output, layer.page().is_some(), layer.draw().map(|f| &*f)))
    }
}
