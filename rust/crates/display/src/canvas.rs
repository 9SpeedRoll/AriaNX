use crate::{layout::Rect, Mode};
use std::{io::Cursor, sync::Arc};

pub(crate) type Color = [u8; 4];
pub(crate) const BLACK: Color = [0, 0, 0, 255];
pub(crate) const WHITE: Color = [255; 4];

/// Straight-alpha RGBA8, shared cheaply between page rebuilds.
#[derive(Clone)]
pub struct Art {
    pub(crate) pixels: Arc<[u8]>,
    pub(crate) w: usize,
    pub(crate) h: usize,
}

impl Art {
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }
    pub fn rgba(w: usize, h: usize, pixels: Vec<u8>) -> Option<Self> {
        if !(1..=2048).contains(&w) || !(1..=2048).contains(&h) || pixels.len() != w * h * 4 {
            return None;
        }
        Some(Self {
            w,
            h,
            pixels: pixels.into(),
        })
    }
    pub fn png(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > 8 * 1024 * 1024 {
            return None;
        }
        Self::decode_png(bytes, 2048, 2048, 2048 * 2048)
    }

    pub(crate) fn decode_png(
        bytes: &[u8],
        max_w: u32,
        max_h: u32,
        max_pixels: u32,
    ) -> Option<Self> {
        let mut decoder = png::Decoder::new_with_limits(
            Cursor::new(bytes),
            png::Limits {
                bytes: 8 * 1024 * 1024,
            },
        );
        decoder.set_ignore_text_chunk(true);
        decoder.set_ignore_iccp_chunk(true);
        decoder.set_transformations(
            png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
        );
        let (w, h) = decoder.read_header_info().ok()?.size();
        if w > max_w || h > max_h || w.checked_mul(h)? > max_pixels {
            return None;
        }
        let mut reader = decoder.read_info().ok()?;
        if reader.info().animation_control.is_some() {
            return None;
        }
        let mut pixels = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut pixels).ok()?;
        reader.finish().ok()?;
        let pixels = match info.color_type {
            png::ColorType::Rgba => pixels,
            png::ColorType::GrayscaleAlpha => pixels
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[0], p[0], p[1]])
                .collect(),
            _ => return None,
        };
        Self::rgba(w as usize, h as usize, pixels)
    }
}

/// Row-major RGBA8 with no padding.
pub struct Frame {
    pub(crate) mode: Mode,
    pub(crate) pixels: Vec<u8>,
}
impl Frame {
    pub fn new(mode: Mode) -> Self {
        let (w, h) = mode.dimensions();
        let mut frame = Self {
            mode,
            pixels: vec![0; w * h * 4],
        };
        frame.fill_px(Rect(0, 0, w, h), BLACK);
        frame
    }
    pub fn mode(&self) -> Mode {
        self.mode
    }
    pub fn rgba(&self) -> &[u8] {
        &self.pixels
    }
    pub fn rgba_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }
    pub(crate) fn physical(&self, Rect(x, y, w, h): Rect) -> Rect {
        let s = |v| self.mode.scale(v);
        Rect(s(x), s(y), s(x + w) - s(x), s(y + h) - s(y))
    }
    pub(crate) fn fill(&mut self, r: Rect, color: Color) {
        self.fill_px(self.physical(r), color);
    }
    pub(crate) fn fill_px(&mut self, Rect(x, y, w, h): Rect, color: Color) {
        let (width, height) = self.mode.dimensions();
        debug_assert!(x + w <= width && y + h <= height);
        for row in self.pixels.chunks_exact_mut(width * 4).skip(y).take(h) {
            row[x * 4..(x + w) * 4].as_chunks_mut::<4>().0.fill(color);
        }
    }
    pub(crate) fn shade(&mut self, r: Rect, color: Color) {
        let Rect(x, y, w, h) = self.physical(r);
        for j in y..y + h {
            for i in x..x + w {
                self.blend(i, j, color)
            }
        }
    }
    pub(crate) fn dim(&mut self) {
        for px in self.pixels.as_chunks_mut::<4>().0 {
            for c in &mut px[..3] {
                *c = (*c as u16 * 95 / 255) as u8
            }
        }
    }
    pub(crate) fn blend(&mut self, x: usize, y: usize, c: Color) {
        let start = (y * self.mode.dimensions().0 + x) * 4;
        let dst = &mut self.pixels[start..start + 4];
        let a = c[3] as u16;
        for n in 0..3 {
            dst[n] = ((c[n] as u16 * a + dst[n] as u16 * (255 - a) + 127) / 255) as u8
        }
        dst[3] = 255;
    }
    pub(crate) fn image(&mut self, r: Rect, art: &Art) {
        let Rect(x, y, w, h) = self.physical(r);
        let dw = w.min(h * art.w / art.h).max(1);
        let dh = h.min(w * art.h / art.w).max(1);
        for j in 0..dh {
            for i in 0..dw {
                let start = ((j * art.h / dh) * art.w + i * art.w / dw) * 4;
                self.blend(
                    x + (w - dw) / 2 + i,
                    y + (h - dh) / 2 + j,
                    art.pixels[start..start + 4].try_into().unwrap(),
                )
            }
        }
    }
}
