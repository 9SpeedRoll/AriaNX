use std::{io::Read, path::Path};

#[derive(Default)]
pub struct VirtualOptions {
    pub virtual_pad: bool,
    pub local_pinch: bool,
}

impl VirtualOptions {
    pub fn load(home: &Path) -> Self {
        crate::open_saved(&home.join("virtual_controls.ini"))
            .ok()
            .flatten()
            .and_then(Self::read)
            .unwrap_or_default()
    }

    pub fn read(file: impl Read) -> Option<Self> {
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
