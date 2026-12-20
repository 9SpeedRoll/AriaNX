//! Shared Aria styles. Keep interactive geometry stable as focus moves.
//! All sizes are logical pixels. Windows applies the display scale.
use gpui::{Div, FontWeight, Styled, div, prelude::*, px, rgb};

pub const BG: u32 = 0x15161b;
pub const RAIL: u32 = 0x1c1d23;
pub const PANEL: u32 = 0x212229;
pub const LINE: u32 = 0x33353e;
pub const TEXT: u32 = 0xf3f2f7;
pub const SECONDARY: u32 = 0xced0da;
pub const MUTED: u32 = 0xa6a9ba;
pub const ACCENT: u32 = 0xc2b5ff;
pub const SELECTED: u32 = 0x353047;
pub const HOVER: u32 = 0x2b2d37;
pub const PRESSED: u32 = 0x48405c;
pub const KEY_HOVER: u32 = 0x424450;
pub const PRIMARY_HOVER: u32 = 0xd4cbff;
pub const TARGET: f32 = 48.;

pub trait AriaStyle: Styled {
    fn aria_heading(self, size: f32) -> Self {
        self.text_size(px(size)).font_weight(FontWeight::SEMIBOLD)
    }

    fn aria_caption(self) -> Self {
        self.text_size(px(13.)).text_color(rgb(MUTED))
    }

    fn aria_surface(self) -> Self {
        self.rounded(px(10.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
    }

    fn aria_control(self) -> Self {
        self.min_h(px(TARGET)).min_w(px(TARGET)).rounded(px(7.))
    }

    fn aria_focus(self, focused: bool, surface: u32) -> Self {
        self.border_1()
            .border_color(rgb(if focused { ACCENT } else { surface }))
            .bg(rgb(if focused { SELECTED } else { surface }))
    }
}
impl<T: Styled> AriaStyle for T {}

pub fn key_hint(key: &'static str) -> Div {
    div()
        .flex_none()
        .px_2()
        .py(px(2.))
        .rounded(px(4.))
        .border_1()
        .border_color(rgb(LINE))
        .bg(rgb(PANEL))
        .text_size(px(12.))
        .text_color(rgb(SECONDARY))
        .child(key)
}
