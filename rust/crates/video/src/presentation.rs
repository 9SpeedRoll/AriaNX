//! Source crops and output viewports in pixels. Coordinates use a top-left origin.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    pub width: i32,
    pub height: i32,
}

impl Size {
    pub const fn new(width: i32, height: i32) -> Self {
        Self { width, height }
    }

    pub fn valid(self) -> bool {
        self.width > 0 && self.height > 0
    }

    fn rect(self) -> Rect {
        Rect {
            width: self.width as f32,
            height: self.height as f32,
            ..Rect::default()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScaleMode {
    Fit,
    #[default]
    Fill,
    Stretch,
}

impl ScaleMode {
    pub fn next(self) -> Self {
        match self {
            Self::Fit => Self::Fill,
            Self::Fill => Self::Stretch,
            Self::Stretch => Self::Fit,
        }
    }

    pub fn uses_filtered_full_screen_path(self) -> bool {
        matches!(self, Self::Fill | Self::Stretch)
    }

    /// Unclipped output. Fill may extend outside the viewport. For a renderer
    /// that samples a cropped texture use PresentationPlan instead.
    pub fn destination_rect(self, source: Size, screen: Size) -> Rect {
        if !source.valid() || !screen.valid() {
            return Rect::default();
        }
        let src = source.rect();
        let dst = screen.rect();
        let sx = dst.width / src.width;
        let sy = dst.height / src.height;
        let scale = match self {
            Self::Fit => sx.min(sy),
            Self::Fill => sx.max(sy),
            Self::Stretch => return dst,
        };
        let width = src.width * scale;
        let height = src.height * scale;
        Rect {
            x: (dst.width - width) * 0.5,
            y: (dst.height - height) * 0.5,
            width,
            height,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rotation {
    #[default]
    Deg0 = 0,
    Deg90 = 90,
    Deg180 = 180,
    Deg270 = 270,
}

impl Rotation {
    pub fn next(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg90,
            Self::Deg90 => Self::Deg180,
            Self::Deg180 => Self::Deg270,
            Self::Deg270 => Self::Deg0,
        }
    }

    pub fn swaps_dimensions(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }

    pub fn local_to_stream(self, [x, y]: [f32; 2]) -> [f32; 2] {
        match self {
            Self::Deg0 => [x, y],
            Self::Deg90 => [y, 1.0 - x],
            Self::Deg180 => [1.0 - x, 1.0 - y],
            Self::Deg270 => [1.0 - y, x],
        }
    }

    pub fn stream_to_local(self, point: [f32; 2]) -> [f32; 2] {
        match self {
            Self::Deg90 => Self::Deg270.local_to_stream(point),
            Self::Deg270 => Self::Deg90.local_to_stream(point),
            _ => self.local_to_stream(point),
        }
    }

    pub fn local_vector_to_stream(self, [x, y]: [f32; 2]) -> [f32; 2] {
        match self {
            Self::Deg0 => [x, y],
            Self::Deg90 => [y, -x],
            Self::Deg180 => [-x, -y],
            Self::Deg270 => [-y, x],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayTransform {
    pub rotation: Rotation,
    pub zoom: f32,
    pub pan: [f32; 2],
}

impl Default for DisplayTransform {
    fn default() -> Self {
        Self {
            rotation: Rotation::Deg0,
            zoom: 1.0,
            pan: [0.0; 2],
        }
    }
}

impl DisplayTransform {
    pub fn normalized(self) -> Self {
        let zoom = if self.zoom.is_nan() {
            1.0
        } else {
            self.zoom.clamp(1.0, 4.0)
        };
        let limit = 1.0 - zoom.recip();
        let pan = self.pan.map(|p| {
            if p.is_nan() {
                0.0
            } else {
                p.clamp(-limit, limit)
            }
        });
        Self { zoom, pan, ..self }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PresentationPlan {
    pub screen: Size,
    pub rotation: Rotation,
    pub logical_source: Size,
    pub source: Rect,
    pub destination: Rect,
    pub post_process: Option<Size>,
    pub clear_letterbox_to_black: bool,
}

impl PresentationPlan {
    /// Invalid dimensions yield an empty plan. Crop in rotated coordinates
    /// before zooming so pan cannot expose pixels beyond a Fill crop.
    pub fn new(
        frame: Size,
        screen: Size,
        mode: ScaleMode,
        transform: DisplayTransform,
        post: bool,
    ) -> Self {
        if !frame.valid() || !screen.valid() {
            return Self::default();
        }
        let DisplayTransform {
            rotation,
            zoom,
            pan,
        } = transform.normalized();
        let logical_source = if rotation.swaps_dimensions() {
            Size::new(frame.height, frame.width)
        } else {
            frame
        };
        let mut source = logical_source.rect();
        let viewport = screen.rect();
        let destination = if mode == ScaleMode::Fit {
            mode.destination_rect(logical_source, screen)
        } else {
            viewport
        };

        if mode == ScaleMode::Fill {
            let aspect = source.width / source.height;
            let target = viewport.width / viewport.height;
            if aspect > target {
                let visible = source.height * target;
                source.x = (source.width - visible) * 0.5;
                source.width = visible;
            } else if aspect < target {
                let visible = source.width / target;
                source.y = (source.height - visible) * 0.5;
                source.height = visible;
            }
        }
        if zoom > 1.0 {
            let crop = |origin: f32, extent: f32, offset: f32| {
                let size = extent / zoom;
                let center = origin + (extent - size) * 0.5;
                let start = center + offset * extent * 0.5;
                (
                    start.clamp(origin, (origin + extent - size).max(origin)),
                    size,
                )
            };
            (source.x, source.width) = crop(source.x, source.width, pan[0]);
            (source.y, source.height) = crop(source.y, source.height, pan[1]);
        }
        let post_process = post.then(|| {
            Size::new(
                (destination.width.round() as i32).max(1),
                (destination.height.round() as i32).max(1),
            )
        });
        let clear_letterbox_to_black = destination.x > 0.0
            || destination.y > 0.0
            || destination.width < viewport.width
            || destination.height < viewport.height;
        Self {
            screen,
            rotation,
            logical_source,
            source,
            destination,
            post_process,
            clear_letterbox_to_black,
        }
    }

    /// Direct presentation scissor [left, top, width, height]. Round outward
    /// so a fractional Fit edge still covers the last destination pixel.
    pub fn scissor(self) -> Option<[u32; 4]> {
        let d = self.destination;
        if !self.screen.valid() || d.width <= 0.0 || d.height <= 0.0 {
            return None;
        }
        let axis = |start: f32, extent: f32, limit: i32| {
            let left = start.clamp(0.0, limit as f32).floor() as u32;
            let right = (start + extent).min(limit as f32).ceil() as u32;
            (left, right.saturating_sub(left).max(1))
        };
        let (left, width) = axis(d.x, d.width, self.screen.width);
        let (top, height) = axis(d.y, d.height, self.screen.height);
        Some([left, top, width, height])
    }

    /// Shader convention: origin + texture coordinate / scale, then rotate.
    pub fn uv_data(self) -> [f32; 4] {
        let s = self.source;
        let frame = self.logical_source.rect();
        if !self.logical_source.valid() || s.width <= 0.0 || s.height <= 0.0 {
            return [0.0, 0.0, 1.0, 1.0];
        }
        [
            s.x / frame.width,
            s.y / frame.height,
            frame.width / s.width,
            frame.height / s.height,
        ]
    }

    /// Map normalized screen input to native stream coordinates, excluding bars.
    pub fn local_to_stream(self, [x, y]: [f32; 2]) -> Option<[f32; 2]> {
        let d = self.destination;
        let px = x * self.screen.width as f32;
        let py = y * self.screen.height as f32;
        if !self.screen.valid()
            || !self.logical_source.valid()
            || d.width <= 0.0
            || d.height <= 0.0
            || !(d.x..=d.x + d.width).contains(&px)
            || !(d.y..=d.y + d.height).contains(&py)
        {
            return None;
        }
        let s = self.source;
        let logical = [
            (s.x + (px - d.x) / d.width * s.width) / self.logical_source.width as f32,
            (s.y + (py - d.y) / d.height * s.height) / self.logical_source.height as f32,
        ];
        Some(
            self.rotation
                .local_to_stream(logical)
                .map(|v| v.clamp(0.0, 1.0)),
        )
    }
}
