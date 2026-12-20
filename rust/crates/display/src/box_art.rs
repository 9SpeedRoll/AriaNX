//! Box art for the visible application page. Run load/refresh on the single
//! artwork worker, then send the resulting Art back to the UI with its app ID.
use crate::Art;
use artemis_host::App;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    io,
    path::{Path, PathBuf},
};
use zune_jpeg::{
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
    JpegDecoder,
};

mod disk;
#[cfg(test)]
mod tests;

const WIDTH: usize = 300;
const HEIGHT: usize = 400;
const RAM_ENTRIES: usize = 16;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_EDGE: usize = 2048;
const MAX_PIXELS: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    MissingHost,
    Fetch,
    TooLarge,
    InvalidImage,
    Storage(io::ErrorKind),
}

/// Assign art directly to Row::art. An error can coexist with a usable
/// thumbnail when a refresh fails or SD storage is unavailable.
pub struct Outcome {
    pub art: Option<Art>,
    pub error: Option<Error>,
}

type Key = [u8; 32];

fn key(host: &str, app: &App) -> Option<Key> {
    if host.trim().is_empty() {
        return None;
    }
    let mut hash = Sha256::new();
    hash.update(app.id.to_le_bytes());
    for part in [
        host,
        &app.uuid,
        if app.uuid.is_empty() { &app.name } else { "" },
    ] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    Some(hash.finalize().into())
}

/// One owner per Artemis data directory. All hosts share the same budgets.
pub struct Cache {
    directory: PathBuf,
    memory: VecDeque<(Key, Art)>,
}

impl Cache {
    /// Pass the Artemis data root, e.g. sdmc:/switch/AriaNX-Rust.
    pub fn new(home: impl AsRef<Path>) -> Self {
        Self {
            directory: home.as_ref().join("boxart").join("display-v1"),
            memory: VecDeque::new(),
        }
    }
    /// RAM only. Safe to use while constructing the page.
    pub fn peek(&self, host: &str, app: &App) -> Option<Art> {
        let id = key(host, app)?;
        self.memory
            .iter()
            .find(|(k, _)| *k == id)
            .map(|(_, art)| art.clone())
    }

    /// Favorites may be browsed while disconnected. Read the existing RAM
    /// or SD entry on the artwork worker without starting a network request.
    pub fn cached(&self, host: &str, app: &App) -> Option<Art> {
        self.peek(host, app)
            .or_else(|| disk::read(&self.directory, &key(host, app)?))
    }

    /// A cold miss calls the supplied connected client's box_art method once.
    pub fn load<E>(
        &mut self,
        host: &str,
        app: &App,
        fetch: impl FnOnce(i32) -> Result<Vec<u8>, E>,
    ) -> Outcome {
        self.resolve(host, app, false, fetch)
    }

    /// Always request new data. Keep the last good cover on transport or decode failure.
    pub fn refresh<E>(
        &mut self,
        host: &str,
        app: &App,
        fetch: impl FnOnce(i32) -> Result<Vec<u8>, E>,
    ) -> Outcome {
        self.resolve(host, app, true, fetch)
    }

    fn resolve<E>(
        &mut self,
        host: &str,
        app: &App,
        refresh: bool,
        fetch: impl FnOnce(i32) -> Result<Vec<u8>, E>,
    ) -> Outcome {
        let Some(id) = key(host, app) else {
            return Outcome {
                art: None,
                error: Some(Error::MissingHost),
            };
        };
        let mut art = self
            .memory
            .iter()
            .position(|(k, _)| *k == id)
            .and_then(|pos| self.memory.remove(pos))
            .map(|(_, art)| art)
            .or_else(|| disk::read(&self.directory, &id));
        let mut error = None;
        if refresh || art.is_none() {
            match fetch(app.id)
                .map_err(|_| Error::Fetch)
                .and_then(|bytes| decode(&bytes))
            {
                Ok(cover) => {
                    error = disk::save(&self.directory, &id, &cover)
                        .err()
                        .map(|e| Error::Storage(e.kind()));
                    art = Some(cover);
                }
                Err(e) => error = Some(e),
            }
        }
        if let Some(cover) = &art {
            if self.memory.len() == RAM_ENTRIES {
                self.memory.pop_front();
            }
            self.memory.push_back((id, cover.clone()));
        }
        Outcome { art, error }
    }
}

/// Decode one host response and return a 300×400 cover, never the full source.
pub fn decode(bytes: &[u8]) -> Result<Art, Error> {
    if bytes.len() > MAX_BYTES {
        return Err(Error::TooLarge);
    }
    let image = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Art::decode_png(bytes, MAX_EDGE as u32, MAX_EDGE as u32, MAX_PIXELS as u32)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) && bytes.ends_with(&[0xff, 0xd9]) {
        jpeg(bytes)
    } else {
        None
    }
    .ok_or(Error::InvalidImage)?;
    Ok(cover(&image))
}

pub(crate) fn jpeg(bytes: &[u8]) -> Option<Art> {
    let options = DecoderOptions::new_safe()
        .set_use_unsafe(false)
        .set_strict_mode(true)
        .set_max_width(MAX_EDGE)
        .set_max_height(MAX_EDGE)
        .jpeg_set_max_scans(32)
        .jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    let (w, h) = (usize::from(info.width), usize::from(info.height));
    if w == 0
        || h == 0
        || w * h > MAX_PIXELS
        || !matches!(info.components, 1 | 3)
        || decoder.output_buffer_size()? != w * h * 4
    {
        return None;
    }
    Art::rgba(w, h, decoder.decode().ok()?)
}

// BoxArtManager scales to cover 300x400. Crop the overflow in source space
// to keep even extreme aspect ratios within a fixed allocation.
fn cover(image: &Art) -> Art {
    if image.w == WIDTH && image.h == HEIGHT {
        return image.clone();
    }
    let w = image.w.min(image.h * WIDTH / HEIGHT).max(1);
    let h = image.h.min(image.w * HEIGHT / WIDTH).max(1);
    let mut out = Vec::with_capacity(WIDTH * HEIGHT * 4);
    for y in 0..HEIGHT {
        let sy = (image.h - h) / 2 + y * h / HEIGHT;
        for x in 0..WIDTH {
            let sx = (image.w - w) / 2 + x * w / WIDTH;
            let i = (sy * image.w + sx) * 4;
            out.extend_from_slice(&image.pixels[i..i + 4]);
        }
    }
    Art::rgba(WIDTH, HEIGHT, out).unwrap()
}
