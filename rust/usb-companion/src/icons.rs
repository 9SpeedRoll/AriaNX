//! Lucide outlines by role, plus Aria's own mark. Views use the role names, so
//! a role keeps one symbol everywhere. Icons come from Lucide 1.95.0.
use gpui::{AssetSource, SharedString, Styled, px, rgb, svg};
use std::borrow::Cow;

pub struct Icons;

macro_rules! lucide {
    ($file:literal) => {
        &include_bytes!(concat!("lucide/", $file, ".svg"))[..]
    };
}

impl AssetSource for Icons {
    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }

    fn load(&self, name: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let bytes = match name {
            "pc" => lucide!("monitor"),
            "pad" => lucide!("gamepad-2"),
            "scan" => lucide!("radar"),
            "disconnect" => lucide!("unplug"),
            "confirm" => lucide!("check"),
            "connect" => lucide!("play"),
            "check" => lucide!("refresh-cw"),
            "link" => lucide!("link"),
            "network" => lucide!("network"),
            "logo" => &br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><path d="M1 28 13 4q1-2 3-2h3L7 28ZM16.25 12.08 18.98 6.15 31 28h-6ZM12.244 20.75h6.838L22.38 26.75H9.475Z"/></svg>"#[..],
            _ => return Ok(None),
        };
        Ok(Some(Cow::Borrowed(bytes)))
    }
}

pub fn icon(name: &'static str, size: f32, color: u32) -> impl gpui::IntoElement {
    svg()
        .path(name)
        .size(px(size))
        .flex_none()
        .text_color(rgb(color))
}
