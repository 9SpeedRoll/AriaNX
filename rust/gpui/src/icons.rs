//! Monochrome outlines for the desktop sidebar and action rows.
use gpui::{AssetSource, SharedString, Styled, px, rgb, svg};
use std::borrow::Cow;

pub struct Icons;

impl AssetSource for Icons {
    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }

    fn load(&self, name: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let path = match name {
            "add" => "M12 4v16M4 12h16",
            "pc" => "M4 4h16q2 0 2 2v10q0 2-2 2H4q-2 0-2-2V6q0-2 2-2ZM12 18v3m-5 0h10",
            "play" => "M4 4h16q2 0 2 2v12q0 2-2 2H4q-2 0-2-2V6q0-2 2-2Zm6 4v8l6-4z",
            "pad" => "M8 6h8q4 0 5 6l1 6q-1 4-6-2H8q-5 6-6 2l1-6q1-6 5-6ZM6 11h4M8 9v4m7-1h.3m2.1-2h.3",
            "code" => "M7 6l-6 6 6 6m10-12 6 6-6 6M14 3l-4 18",
            "info" => "M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0ZM12 11v6m0-10v.35",
            "arrow" => "M4 12h16m-7-7 7 7-7 7",
            "back" => "M20 12H4m7-7-7 7 7 7",
            "scan" => "M19 6a9 9 0 1 0 2 8m-5-5a5 5 0 1 0 1 5M12 12l9-9M13.1 12a1.1 1.1 0 1 1-2.2 0 1.1 1.1 0 1 1 2.2 0Z",
            "import" => "M12 2v13m-5-5 5 5 5-5M3 15v4q0 2 2 2h14q2 0 2-2v-4",
            "next" => "M9 5l7 7-7 7",
            "star" => "M12 2l3 6 7 1-5 5 1 7-6-3-6 3 1-7-5-5 7-1z",
            "network" => "M4 17l6-9m4 0 6 9M7 19h10M15 5a3 3 0 1 1-6 0 3 3 0 1 1 6 0ZM7 19a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0ZM22 19a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0Z",
            "logo" => return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><path d="M1 28 13 4q1-2 3-2h3L7 28ZM20 8l11 20h-7l-7.2-13.5ZM14 20h4l3 6H11Z"/></svg>"#))),
            _ => return Ok(None),
        };
        Ok(Some(Cow::Owned(format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="none" stroke="black" stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round" d="{path}"/></svg>"#).into_bytes())))
    }
}

pub fn icon(name: &'static str, size: f32, color: u32) -> impl gpui::IntoElement {
    svg()
        .path(name)
        .size(px(size))
        .flex_none()
        .text_color(rgb(color))
}
