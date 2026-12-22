//! Checked software packing for Deko3D R8 luma and RG8 chroma uploads.
#![forbid(unsafe_code)]

use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Yuv420p,
    Yuvj420p,
    Nv12,
    Yuv420p10le,
    P010le,
}

impl PixelFormat {
    /// Significant bits per component, independent of storage alignment.
    pub const fn bit_depth(self) -> u8 {
        match self {
            Self::Yuv420p10le | Self::P010le => 10,
            _ => 8,
        }
    }

    fn planar(self) -> bool {
        matches!(self, Self::Yuv420p | Self::Yuvj420p | Self::Yuv420p10le)
    }

    fn shift(self) -> u8 {
        match self {
            Self::Yuv420p10le => 2,
            Self::P010le => 8,
            _ => 0,
        }
    }
}

/// Transfer characteristics reported by the decoder, separate from the
/// YUV matrix and range. NV12 packing does not perform HDR tone mapping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Transfer {
    #[default]
    Other,
    Bt709,
    Pq,
    Hlg,
}

impl Transfer {
    pub const fn is_hdr(self) -> bool {
        matches!(self, Self::Pq | Self::Hlg)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorSpace {
    #[default]
    Bt601,
    Bt709,
    Bt2020,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Color {
    pub space: ColorSpace,
    pub full_range: bool,
}

impl Color {
    /// NVTEGRA sometimes labels limited luma as JPEG. Negotiated full wins.
    pub fn effective(space: ColorSpace, jpeg: bool, nvtegra: bool, force_full: bool) -> Self {
        Self {
            space,
            full_range: force_full || (jpeg && !nvtegra),
        }
    }

    /// Deko3D color matrix in column-major order, operating on normalized YUV.
    pub fn transform(self) -> ColorTransform {
        use ColorSpace::*;
        let (gu, bu, rv, gv) = match (self.space, self.full_range) {
            (Bt601, false) => (-0.3917, 2.0172, 1.5960, -0.8129),
            (Bt601, true) => (-0.3441, 1.7720, 1.4020, -0.7141),
            (Bt709, false) => (-0.2132, 2.1124, 1.7927, -0.5329),
            (Bt709, true) => (-0.1873, 1.8556, 1.5748, -0.4681),
            (Bt2020, false) => (-0.1874, 2.1418, 1.6781, -0.6505),
            (Bt2020, true) => (-0.1646, 1.8814, 1.4746, -0.5714),
        };
        let luma = if self.full_range { 1.0 } else { 1.1644 };
        ColorTransform {
            matrix: [[luma; 3], [0.0, gu, bu], [rv, gv, 0.0]],
            offset: [
                if self.full_range { 0.0 } else { 16.0 / 255.0 },
                128.0 / 255.0,
                128.0 / 255.0,
            ],
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ColorTransform {
    pub matrix: [[f32; 3]; 3],
    pub offset: [f32; 3],
}

impl ColorTransform {
    pub fn rgba(&self, y: u8, u: u8, v: u8) -> [u8; 4] {
        let y = y as f32 / 255.0 - self.offset[0];
        let u = u as f32 / 255.0 - self.offset[1];
        let v = v as f32 / 255.0 - self.offset[2];
        let [a, b, c] = self.matrix;
        let channel =
            |i: usize| ((a[i] * y + b[i] * u + c[i] * v).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        [channel(0), channel(1), channel(2), 255]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    InvalidSize,
    InvalidAlignment,
    InvalidPlane(usize),
    OutputTooSmall,
    Allocation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub width: usize,
    pub height: usize,
    pub chroma_width: usize,
    pub chroma_height: usize,
    pub luma_bytes: usize,
    pub chroma_offset: usize,
    pub chroma_bytes: usize,
    pub total_bytes: usize,
}

impl Layout {
    pub fn new(width: usize, height: usize, alignment: usize) -> Result<Self, FrameError> {
        use FrameError::*;
        if width == 0 || height == 0 {
            return Err(InvalidSize);
        }
        if !alignment.is_power_of_two() {
            return Err(InvalidAlignment);
        }
        let align = |n: usize| {
            n.checked_add(alignment - 1)
                .map(|v| v & !(alignment - 1))
                .ok_or(InvalidSize)
        };
        let chroma_width = width.div_ceil(2);
        let chroma_height = height.div_ceil(2);
        let luma_bytes = width.checked_mul(height).ok_or(InvalidSize)?;
        let chroma_bytes = chroma_width
            .checked_mul(chroma_height)
            .and_then(|n| n.checked_mul(2))
            .ok_or(InvalidSize)?;
        let chroma_offset = align(luma_bytes)?;
        let total_bytes = align(chroma_offset.checked_add(chroma_bytes).ok_or(InvalidSize)?)?;
        if total_bytes > isize::MAX as usize {
            return Err(InvalidSize);
        }
        Ok(Self {
            width,
            height,
            chroma_width,
            chroma_height,
            luma_bytes,
            chroma_offset,
            chroma_bytes,
            total_bytes,
        })
    }

    pub(crate) fn planes(self, format: PixelFormat) -> [(usize, usize); 3] {
        let bytes = if format.shift() == 0 { 1 } else { 2 };
        let uv = (self.chroma_width * bytes, self.chroma_height);
        let y = (self.width * bytes, self.height);
        if format.planar() {
            [y, uv, uv]
        } else {
            [y, (uv.0 * 2, uv.1), (0, 0)]
        }
    }
}

/// For negative stride, data starts at the lowest address and the first
/// visible row is the last row in memory. Omit the third plane for NV12/P010.
#[derive(Clone, Copy, Debug, Default)]
pub struct Plane<'a> {
    pub data: &'a [u8],
    pub stride: i32,
}

pub struct SoftwareFrame<'a> {
    pub width: usize,
    pub height: usize,
    pub format: PixelFormat,
    pub color: Color,
    pub planes: [Plane<'a>; 3],
}

impl SoftwareFrame<'_> {
    fn validated_layout(&self, alignment: usize) -> Result<Layout, FrameError> {
        let layout = Layout::new(self.width, self.height, alignment)?;
        let dims = layout.planes(self.format);
        for (i, (bytes, rows)) in dims.into_iter().enumerate() {
            if rows == 0 {
                continue;
            }
            let p = self.planes[i];
            let stride = p.stride.unsigned_abs() as usize;
            if stride < bytes || p.data.len() < bytes || rows - 1 > (p.data.len() - bytes) / stride
            {
                return Err(FrameError::InvalidPlane(i));
            }
        }
        Ok(layout)
    }

    /// Validate every source plane before modifying caller-owned staging memory.
    pub fn pack_into(&self, dst: &mut [u8], alignment: usize) -> Result<Layout, FrameError> {
        let layout = self.validated_layout(alignment)?;
        self.pack(layout, dst)?;
        Ok(layout)
    }

    fn pack(&self, layout: Layout, dst: &mut [u8]) -> Result<(), FrameError> {
        let dims = layout.planes(self.format);
        pack_rows(layout, self.format, dst, |i, y| {
            let p = self.planes[i];
            let (bytes, rows) = dims[i];
            let line = if p.stride < 0 { rows - 1 - y } else { y };
            let offset = line * p.stride.unsigned_abs() as usize;
            &p.data[offset..offset + bytes]
        })
    }

    pub fn to_nv12(&self) -> Result<Nv12Frame, FrameError> {
        let layout = self.validated_layout(256)?;
        let mut frame = Nv12Frame::new(self.width, self.height, self.color)?;
        self.pack(layout, &mut frame.data)?;
        Ok(frame)
    }
}

fn component(row: &[u8], x: usize, shift: u8) -> u8 {
    if shift == 0 {
        row[x]
    } else {
        (u16::from_le_bytes([row[2 * x], row[2 * x + 1]]) >> shift) as u8
    }
}

fn copy_row(dst: &mut [u8], src: &[u8], shift: u8) {
    if shift == 0 {
        dst.copy_from_slice(src);
    } else {
        for (i, d) in dst.iter_mut().enumerate() {
            *d = component(src, i, shift);
        }
    }
}

/// Only request visible row bytes. FFmpeg padding may be uninitialized.
pub(crate) fn pack_rows<'a>(
    l: Layout,
    format: PixelFormat,
    dst: &mut [u8],
    row: impl Fn(usize, usize) -> &'a [u8],
) -> Result<(), FrameError> {
    if dst.len() < l.total_bytes {
        return Err(FrameError::OutputTooSmall);
    }
    let shift = format.shift();
    for (y, out) in dst[..l.luma_bytes].chunks_exact_mut(l.width).enumerate() {
        copy_row(out, row(0, y), shift);
    }
    let uv = &mut dst[l.chroma_offset..l.chroma_offset + l.chroma_bytes];
    for (y, out) in uv.chunks_exact_mut(2 * l.chroma_width).enumerate() {
        if format.planar() {
            let (u, v) = (row(1, y), row(2, y));
            for (x, pair) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                pair[0] = component(u, x, shift);
                pair[1] = component(v, x, shift);
            }
        } else {
            copy_row(out, row(1, y), shift);
        }
    }
    Ok(())
}

/// Owned CPU frame. Plane offsets are aligned within the byte slice. The
/// caller supplies the base-address alignment for actual GPU allocations.
#[derive(Debug)]
pub struct Nv12Frame {
    layout: Layout,
    pub color: Color,
    pub(crate) data: Vec<u8>,
}

impl Nv12Frame {
    pub(crate) fn new(width: usize, height: usize, color: Color) -> Result<Self, FrameError> {
        let layout = Layout::new(width, height, 256)?;
        let mut data = Vec::new();
        data.try_reserve_exact(layout.total_bytes)
            .map_err(|_| FrameError::Allocation)?;
        data.resize(layout.total_bytes, 0);
        Ok(Self {
            layout,
            color,
            data,
        })
    }
    /// Only recycle an identical layout so no previous pixels become padding.
    #[cfg(any(feature = "ffmpeg", test))]
    pub(crate) fn recycled(
        previous: Option<Self>,
        width: usize,
        height: usize,
        color: Color,
    ) -> Result<Self, FrameError> {
        if let Some(mut frame) = previous {
            if (frame.layout.width, frame.layout.height) == (width, height) {
                frame.color = color;
                return Ok(frame);
            }
        }
        Self::new(width, height, color)
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }
    pub fn bytes(&self) -> &[u8] {
        &self.data
    }
    pub fn luma(&self) -> &[u8] {
        &self.data[..self.layout.luma_bytes]
    }
    pub fn chroma(&self) -> &[u8] {
        let l = self.layout;
        &self.data[l.chroma_offset..l.chroma_offset + l.chroma_bytes]
    }

    /// CPU fallback at native resolution, with nearest-neighbor chroma sampling.
    pub fn write_rgba(&self, out: &mut [u8]) -> Result<(), FrameError> {
        let l = self.layout;
        if out.len() / 4 < l.luma_bytes {
            return Err(FrameError::OutputTooSmall);
        }
        let transform = self.color.transform();
        let uv = self.chroma();
        for (idx, (&y, rgba)) in self
            .luma()
            .iter()
            .zip(out.as_chunks_mut::<4>().0)
            .enumerate()
        {
            let pair = ((idx / l.width / 2) * l.chroma_width + (idx % l.width) / 2) * 2;
            rgba.copy_from_slice(&transform.rgba(y, uv[pair], uv[pair + 1]));
        }
        Ok(())
    }
}

#[cfg(test)]
mod recycling {
    use super::*;

    #[test]
    fn reuse_updates_color_and_rebuilds_for_new_geometry() {
        let old = Nv12Frame::new(1280, 720, Color::default()).unwrap();
        let ptr = old.data.as_ptr();
        let color = Color {
            full_range: true,
            ..Color::default()
        };
        let same = Nv12Frame::recycled(Some(old), 1280, 720, color).unwrap();
        assert_eq!(same.data.as_ptr(), ptr);
        assert_eq!(same.color, color);
        let changed = Nv12Frame::recycled(Some(same), 720, 1280, color).unwrap();
        assert_eq!(changed.layout(), Layout::new(720, 1280, 256).unwrap());
        assert!(Nv12Frame::recycled(Some(changed), 0, 720, color).is_err());
    }
}
