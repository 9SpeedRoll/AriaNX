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
    pub fn dimensions(&self) -> (usize, usize) {
        (self.w, self.h)
    }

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
    // Physical source scanlines and translation for partially visible rows.
    clip: std::ops::Range<usize>,
    shift: usize,
}
impl Frame {
    pub fn new(mode: Mode) -> Self {
        let (w, h) = mode.dimensions();
        let mut frame = Self {
            mode,
            pixels: vec![0; w * h * 4],
            clip: 0..h,
            shift: 0,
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
    /// Replace a rectangle in logical 1280 x 720 coordinates, clipping to the canvas.
    pub fn fill_rect(&mut self, [x, y, w, h]: [usize; 4], color: [u8; 4]) {
        if x < 1280 && y < 720 {
            self.fill(Rect(x, y, w.min(1280 - x), h.min(720 - y)), color);
        }
    }
    pub(crate) fn physical(&self, Rect(x, y, w, h): Rect) -> Rect {
        let s = |v| self.mode.scale(v);
        Rect(s(x), s(y), s(x + w) - s(x), s(y + h) - s(y))
    }
    pub(crate) fn fill(&mut self, r: Rect, color: Color) {
        self.fill_px(self.physical(r), color);
    }
    pub(crate) fn scroll(&mut self, top: usize, bottom: usize, offset: usize) {
        self.shift = self.mode.scale(offset);
        self.clip = self.mode.scale(top) + self.shift..self.mode.scale(bottom) + self.shift;
    }
    pub(crate) fn fill_px(&mut self, Rect(x, y, w, h): Rect, color: Color) {
        let width = self.mode.dimensions().0;
        let start = y.max(self.clip.start);
        let end = (y + h).min(self.clip.end);
        for row in self
            .pixels
            .chunks_exact_mut(width * 4)
            .skip(start - self.shift)
            .take(end.saturating_sub(start))
        {
            row[x * 4..(x + w) * 4].as_chunks_mut::<4>().0.fill(color);
        }
    }
    /// Keep large opaque spans on the bulk fill path. Compute coverage once
    /// per corner pixel at native resolution and mirror it to all four corners.
    pub(crate) fn rounded(&mut self, r: Rect, radius: usize, color: Color) {
        let Rect(x, y, w, h) = self.physical(r);
        let rad = self.mode.scale(radius).min(w / 2).min(h / 2);
        for band in [
            Rect(x, y + rad, w, h - 2 * rad),
            Rect(x + rad, y, w - 2 * rad, rad),
            Rect(x + rad, y + h - rad, w - 2 * rad, rad),
        ] {
            if color[3] == 255 {
                self.fill_px(band, color);
            } else {
                self.shade_px(band, color);
            }
        }
        for j in 0..rad {
            let dy = (rad - j) as f32 - 0.5;
            for i in 0..rad {
                let dx = (rad - i) as f32 - 0.5;
                let coverage = (rad as f32 + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0., 1.);
                if coverage == 0. {
                    continue;
                }
                let mut ink = color;
                ink[3] = (coverage * color[3] as f32).round() as u8;
                for px in [x + i, x + w - 1 - i] {
                    self.blend(px, y + j, ink);
                    self.blend(px, y + h - 1 - j, ink);
                }
            }
        }
    }
    pub(crate) fn shade(&mut self, r: Rect, color: Color) {
        self.shade_px(self.physical(r), color);
    }
    fn shade_px(&mut self, Rect(x, y, w, h): Rect, color: Color) {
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
    /// Composite a cached RGBA layer in physical pixels. Skip stale frames
    /// from an earlier dock state.
    pub fn blend_layer(&mut self, top: &Frame) {
        if self.mode != top.mode {
            return;
        }
        let width = self.mode.dimensions().0;
        for (i, &pixel) in top.rgba().as_chunks::<4>().0.iter().enumerate() {
            if pixel[3] != 0 {
                self.blend(i % width, i / width, pixel);
            }
        }
    }

    pub(crate) fn blend(&mut self, x: usize, y: usize, c: Color) {
        if !self.clip.contains(&y) {
            return;
        }
        let y = y - self.shift;
        let start = (y * self.mode.dimensions().0 + x) * 4;
        let dst = &mut self.pixels[start..start + 4];
        // An overlay can have transparent pixels. Preserve straight alpha so
        // antialiased text edges composite correctly over the video.
        if dst[3] == 0 || c[3] == 255 {
            dst.copy_from_slice(&c);
            return;
        }
        if dst[3] != 255 {
            let src = u32::from(c[3]) * 255;
            let back = u32::from(dst[3]) * (255 - u32::from(c[3]));
            let alpha = src + back;
            for i in 0..3 {
                dst[i] =
                    ((u32::from(c[i]) * src + u32::from(dst[i]) * back + alpha / 2) / alpha) as u8;
            }
            dst[3] = ((alpha + 127) / 255) as u8;
            return;
        }
        let a = c[3] as u16;
        for n in 0..3 {
            dst[n] = ((c[n] as u16 * a + dst[n] as u16 * (255 - a) + 127) / 255) as u8
        }
        dst[3] = 255;
    }
    /// Center-crop a cover in physical pixels. Apply the same corner mask to
    /// the caption shade so it never extends outside the artwork.
    pub(crate) fn cover(&mut self, r: Rect, art: &Art, radius: usize, caption: usize) {
        let Rect(x, y, w, h) = self.physical(r);
        if w == 0 || h == 0 {
            return;
        }
        let rad = self.mode.scale(radius).min(w / 2).min(h / 2);
        let shade = h.saturating_sub(self.mode.scale(caption));
        let dw = w.max((h * art.w).div_ceil(art.h));
        let dh = h.max((w * art.h).div_ceil(art.w));
        for j in self.clip.start.saturating_sub(y)..h.min(self.clip.end.saturating_sub(y)) {
            let sy = (2 * j + 1 + dh - h) * art.h / (2 * dh);
            let edge_y = j.min(h - 1 - j);
            for i in 0..w {
                let sx = (2 * i + 1 + dw - w) * art.w / (2 * dw);
                let start = 4 * (sy * art.w + sx);
                let mut ink: Color = art.pixels[start..start + 4].try_into().unwrap();
                if j >= shade {
                    for channel in &mut ink[..3] {
                        *channel = (u16::from(*channel) * 95 / 255) as u8;
                    }
                    ink[3] = 160 + (u16::from(ink[3]) * 95 / 255) as u8;
                }
                let edge_x = i.min(w - 1 - i);
                if edge_x < rad && edge_y < rad {
                    let dx = (rad - edge_x) as f32 - 0.5;
                    let dy = (rad - edge_y) as f32 - 0.5;
                    let mask = (rad as f32 + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0., 1.);
                    ink[3] = (mask * f32::from(ink[3])).round() as u8;
                }
                self.blend(x + i, y + j, ink);
            }
        }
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

#[cfg(test)]
mod alpha_tests {
    use super::*;

    #[test]
    fn covers_fill_both_axes_and_clip_the_caption_at_each_corner() {
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut f = Frame::new(mode);
            for (w, h) in [(8, 2), (2, 8)] {
                let mut pixels = vec![255; w * h * 4];
                for i in 0..w * h {
                    if (if w > h { i % w } else { i / w }) < 2 {
                        pixels[i * 4] = 0;
                    }
                }
                let art = Art::rgba(w, h, pixels).unwrap();
                let rect = Rect(10, 10, 100, 100);
                f.fill(rect, BLACK);
                f.cover(rect, &art, 12, 20);
                let Rect(x, y, w, h) = f.physical(rect);
                let pixel = |i: usize, j: usize| {
                    let start = 4 * ((y + j) * mode.dimensions().0 + x + i);
                    &f.rgba()[start..start + 4]
                };
                for i in [0, w - 1] {
                    assert_eq!(pixel(i, 0), BLACK);
                    assert_eq!(pixel(i, h - 1), BLACK);
                    assert_eq!(pixel(i, h / 2), WHITE);
                }
                assert_eq!(pixel(w / 2, 0), WHITE);
                assert_eq!(pixel(w / 2, h - 1), [95, 95, 95, 255]);
            }
        }
    }

    #[test]
    fn combined_layers_blend_fractional_opacity_and_ignore_other_modes() {
        let mut base = Frame::new(Mode::Handheld);
        base.rgba_mut()[..4].copy_from_slice(&[0, 0, 255, 128]);
        let mut top = Frame::new(Mode::Handheld);
        top.rgba_mut()[..4].copy_from_slice(&[255, 0, 0, 128]);
        base.blend_layer(&top);
        assert_eq!(base.rgba()[..4], [170, 0, 85, 192]);
        base.blend_layer(&Frame::new(Mode::Docked));
        assert_eq!(base.rgba()[..4], [170, 0, 85, 192]);
    }

    #[test]
    fn transparent_target_preserves_straight_alpha_and_logical_bounds() {
        let mut f = Frame::new(Mode::Docked);
        f.fill_rect([1279, 719, usize::MAX, usize::MAX], [0; 4]);
        let last = f.rgba().len() - 4;
        assert_eq!(&f.rgba()[last..], &[0; 4]);
        f.blend(1919, 1079, [0, 255, 0, 128]);
        assert_eq!(&f.rgba()[last..], &[0, 255, 0, 128]);
        f.blend(1919, 1079, [255, 0, 0, 128]);
        assert_eq!(&f.rgba()[last..], &[170, 85, 0, 192]);
    }
}
