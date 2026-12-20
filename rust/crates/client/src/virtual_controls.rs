//! Optional handheld controls. The Switch legacy touch toggle selects the
//! pointer mode. It never opts existing users into consuming their gestures.
//!
//! Place `virtual_controls.ini` beside settings.json to opt in independently:
//! ```ini
//! virtual_pad=true
//! local_pinch=true
//! ```
//! Two free fingers then control local zoom and pan instead of host gestures.
//! No settings/profile files are modified. Each stream reads the file once.
use crate::{layer::Layer, playing_input::PlayingInput};
use artemis_display::{Frame, Mode, Page};
use artemis_input::TouchProfile;
use artemis_pad::Backend;
use artemis_settings::{open_saved, PointerMode};
use std::{io::Read, path::Path};

mod draw;
#[cfg(test)]
mod tests;

#[derive(Default)]
struct Options {
    virtual_pad: bool,
    local_pinch: bool,
}

impl Options {
    fn read(file: impl Read) -> Option<Self> {
        let mut text = String::new();
        if file.take(1025).read_to_string(&mut text).ok()? > 1024 {
            return None;
        }
        let mut pad = None;
        let mut pinch = None;
        for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
            if line.is_empty() || line.starts_with(['#', ';']) {
                continue;
            }
            let (key, value) = line.split_once('=')?;
            let option = match key.trim() {
                "virtual_pad" => &mut pad,
                "local_pinch" => &mut pinch,
                _ => return None,
            };
            if option.replace(value.trim().parse().ok()?).is_some() {
                return None;
            }
        }
        Some(Self {
            virtual_pad: pad.unwrap_or_default(),
            local_pinch: pinch.unwrap_or_default(),
        })
    }
}

/// One per PlayingInput. The gameplay layer is static and shares the renderer
/// texture with the menu. Nothing is allocated for the default configuration.
#[derive(Default)]
pub(crate) struct VirtualControls {
    options: Options,
    pad: Option<Frame>,
    dirty: bool,
}

impl VirtualControls {
    pub fn load(home: &Path, input_only: bool) -> Self {
        if input_only {
            return Self::default();
        }
        let options = open_saved(&home.join("virtual_controls.ini"))
            .ok()
            .flatten()
            .and_then(Options::read)
            .unwrap_or_default();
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
        input.pinch = touch && self.options.local_pinch;
        Ok(())
    }

    /// Call instead of Layer::reset when the video renderer is recreated.
    pub fn reset(&mut self, layer: &mut Layer) {
        layer.reset();
        self.dirty = self.pad.is_some();
    }

    /// None keeps the current texture. Some(None) clears it. A visible menu
    /// always replaces the pad, including while the on-screen keyboard is open.
    pub fn update<'a>(
        &'a mut self,
        layer: &'a mut Layer,
        output: Mode,
        page: Option<Page>,
    ) -> Option<Option<&'a [u8]>> {
        let changed = layer.update(output, page);
        if layer.page().is_some() {
            return changed.then(|| layer.draw().map(Frame::rgba));
        }
        if !changed && !self.dirty {
            return None;
        }
        self.dirty = false;
        Some(
            self.pad
                .as_ref()
                .filter(|f| f.mode() == output)
                .map(Frame::rgba),
        )
    }
}
