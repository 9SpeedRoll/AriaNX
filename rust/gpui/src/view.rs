#[path = "prompt.rs"]
pub(crate) mod prompt;
use crate::Section;
#[path = "address.rs"]
pub(crate) mod address;
use super::{Input, Snapshot, Update};
use crate::icons::{Icons, icon};
use artemis_display::{Action, Layout};
use artemis_host_ui::keys::*;
use gpui::{
    App, Bounds, Context, FocusHandle, KeyDownEvent, RenderImage, ScrollHandle, Window,
    WindowBounds, WindowOptions, div, img, prelude::*, px, rgb, size,
};
use image::{Frame, RgbaImage};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, mpsc},
};

use crate::theme::*;

pub fn open(
    initial: Snapshot,
    send: mpsc::Sender<Input>,
    updates: async_channel::Receiver<Update>,
    smoke: bool,
) -> artemis_client::control::Result<()> {
    let success = Rc::new(Cell::new(false));
    let opened = success.clone();
    let started = success.clone();
    gpui_platform::application()
        .with_assets(Icons)
        .run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1120.), px(720.)), cx);
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            let result = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(800.), px(540.))),
                    show: !smoke,
                    focus: !smoke,
                    ..Default::default()
                },
                move |window, cx| {
                    window.set_window_title("Aria");
                    cx.new(|cx: &mut Context<Browser>| {
                        let focus = cx.focus_handle();
                        focus.focus(window, cx);

                        cx.spawn_in(window, async move |this, cx| {
                            while let Ok(update) = updates.recv().await {
                                if cx
                                    .update(|window, cx| {
                                        this.update(cx, |view, cx| {
                                            match update {
                                                Update::Web(url) => cx.open_url(&url),
                                                Update::Stream(next, activate) => {
                                                    if activate {
                                                        window.activate_window();
                                                    }
                                                    view.replace(*next, window);
                                                }
                                                Update::Prompt(form) => view.prompt = Some(form),
                                                Update::Address(form) => view.address = Some(form),
                                                Update::Page(next) => {
                                                    if view.snapshot.section == Section::Player {
                                                        window.activate_window();
                                                    }
                                                    view.replace(*next, window);
                                                }
                                            }
                                            cx.notify();
                                        })
                                        .ok();
                                        // Hidden windows receive no desktop repaint callbacks.
                                        if smoke {
                                            window.refresh();
                                            window.draw(cx).clear(cx);
                                        }
                                    })
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            let _ = cx.update(|_, cx| cx.quit());
                        })
                        .detach();
                        let mut browser = Browser {
                            address: None,
                            scene: gpui::Image::from_bytes(
                                gpui::ImageFormat::Svg,
                                include_bytes!("lake.svg").to_vec(),
                            )
                            .to_image_data(cx.svg_renderer())
                            .expect("embedded lake illustration"),
                            smoke: smoke.then_some(opened),
                            smoke_step: 0,
                            focus,
                            prompt: None,
                            send,
                            snapshot: initial,
                            rows: ScrollHandle::new(),
                            tabs: ScrollHandle::new(),
                            covers: Vec::new(),
                            qr: None,
                        };
                        browser.images(window, None);
                        browser
                    })
                },
            );
            if let Err(e) = result {
                eprintln!("Cannot open Aria window: {e}");
                cx.quit();
            } else if !smoke {
                started.set(true);
                cx.activate(true);
            }
        });
    if !success.get() {
        return Err("GPUI window did not start".into());
    }
    Ok(())
}

fn key(k: &str, shift: bool) -> Option<u64> {
    Some(match k {
        "up" => UP,
        "down" => DOWN,
        "left" => LEFT,
        "right" => RIGHT,
        "enter" | "space" | "a" => A,
        "escape" | "b" => B,
        "x" => X,
        "y" => Y,
        "l" => L,
        "r" => R,
        "tab" if shift => L,
        "tab" => R,
        "pageup" => ZL,
        "pagedown" => ZR,
        "-" => MINUS,
        _ => return None,
    })
}

struct Browser {
    address: Option<address::Address>,
    scene: Arc<RenderImage>,
    smoke: Option<Rc<Cell<bool>>>,
    smoke_step: u64,
    focus: FocusHandle,
    prompt: Option<prompt::Prompt>,
    send: mpsc::Sender<Input>,
    snapshot: Snapshot,
    rows: ScrollHandle,
    tabs: ScrollHandle,
    covers: Vec<Option<Arc<RenderImage>>>,
    qr: Option<Arc<RenderImage>>,
}

fn image(pixels: RgbaImage) -> Arc<RenderImage> {
    Arc::new(RenderImage::new(vec![Frame::new(pixels)]))
}

impl Browser {
    fn images(&mut self, window: &mut Window, previous: Option<&Snapshot>) {
        let page = &self.snapshot.page;
        let mut cached = std::mem::take(&mut self.covers);
        self.covers = page
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let art = row.art.as_ref()?;
                if let Some(old) = previous
                    .and_then(|s| s.page.rows.get(index))
                    .and_then(|r| r.art.as_ref())
                    && std::ptr::eq(old.pixels(), art.pixels())
                    && old.dimensions() == art.dimensions()
                {
                    return cached[index].take();
                }
                let (w, h) = art.dimensions();
                let mut bytes = art.pixels().to_vec();
                for pixel in bytes.chunks_exact_mut(4) {
                    pixel.swap(0, 2)
                }
                Some(image(RgbaImage::from_raw(w as u32, h as u32, bytes)?))
            })
            .collect();
        for old in cached.into_iter().flatten().chain(self.qr.take()) {
            let _ = window.drop_image(old);
        }
        self.qr = page.qr_code().map(|qr| {
            let side = (qr.size() + 8) as u32 * 5;
            image(RgbaImage::from_fn(side, side, |x, y| {
                let dark = qr.get_module((x / 5) as i32 - 4, (y / 5) as i32 - 4);
                let c = if dark { 0 } else { 255 };
                image::Rgba([c, c, c, 255])
            }))
        });
    }

    fn replace(&mut self, next: Snapshot, window: &mut Window) {
        let page = &next.page;
        let old = &self.snapshot.page;
        if page.selected != old.selected || page.tab != old.tab || page.title != old.title {
            let line = page
                .row_lines()
                .position(|r| r.contains(&page.selected))
                .unwrap_or(0);
            self.rows.scroll_to_item(line);
        }
        if old.tab_focus != page.tab_focus || old.tab != page.tab {
            self.tabs.scroll_to_item(page.tab_focus.unwrap_or(page.tab));
        }
        let previous = std::mem::replace(&mut self.snapshot, next);
        self.images(window, Some(&previous));
    }

    fn input(&self, gesture: Action) {
        if self.prompt.is_none() && self.address.is_none() {
            let _ = self.send.send(Input {
                revision: self.snapshot.revision,
                gesture,
            });
        }
    }

    fn sidebar(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = &self.snapshot.page;
        let settings = self.snapshot.settings.as_ref();
        let mut nav = div()
            .id("tabs")
            .flex()
            .flex_col()
            .gap_1()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.tabs)
            .px_3()
            .pb_4();
        for (i, label) in p.tabs.iter().enumerate() {
            let section = if i == 0 {
                Some(if settings.is_some() {
                    "LIBRARY"
                } else {
                    match self.snapshot.section {
                        Section::Settings => "SETTINGS",
                        Section::Profiles => "STREAM PROFILE",
                        Section::About => "ABOUT",
                        Section::Player => "STREAM",
                        Section::Browser => "HOST",
                    }
                })
            } else if settings.is_some_and(|r| i == r.start) {
                Some("SETTINGS")
            } else {
                None
            };
            let glyph = if self.snapshot.section == Section::Settings {
                match i {
                    0 => "play",
                    1 => "pad",
                    _ if i + 1 == p.tabs.len() => "code",
                    _ => "network",
                }
            } else if let Some(r) = settings {
                if i == r.start - 1 {
                    "add"
                } else if i == r.start {
                    "play"
                } else if i == r.start + 1 {
                    "pad"
                } else if i == r.end - 1 {
                    "code"
                } else if i == r.end {
                    "info"
                } else if r.contains(&i) {
                    "network"
                } else if i == 0 && self.snapshot.favorites {
                    "star"
                } else {
                    "pc"
                }
            } else {
                "next"
            };
            let active = p.tab == i;
            let focus = p.tab_focus == Some(i);
            let color = if active || focus { ACCENT } else { SECONDARY };
            nav = nav.child(
                div()
                    .flex_none()
                    .when_some(section, |d, text| {
                        d.child(
                            div()
                                .px_3()
                                .pb_3()
                                .pt(if i == 0 { px(4.) } else { px(24.) })
                                .aria_heading(11.)
                                .text_color(rgb(MUTED))
                                .child(text),
                        )
                    })
                    .child(
                        div()
                            .id(("tab", i))
                            .flex()
                            .items_center()
                            .gap_3()
                            .aria_control()
                            .px_3()
                            .py_2()
                            .aria_focus(focus, if active { SELECTED } else { RAIL })
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(if active { PRESSED } else { HOVER })))
                            .active(|s| s.bg(rgb(PRESSED)))
                            .child(icon(glyph, 19., color))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(if compact { 14. } else { 15. }))
                                    .text_color(rgb(color))
                                    .when(active, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                                    .child(label.clone()),
                            )
                            .on_click(cx.listener(move |s, _, _, _| s.input(Action::Tab(i)))),
                    ),
            );
        }
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(if compact { 204. } else { 224. }))
            .bg(rgb(RAIL))
            .border_r_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_6()
                    .h(px(if compact { 78. } else { 96. }))
                    .flex_none()
                    .child(icon("logo", 32., ACCENT))
                    .child(div().aria_heading(24.).child("Aria")),
            )
            .child(nav)
    }

    fn welcome(&self, compact: bool) -> impl IntoElement + use<> {
        let title = if self.snapshot.add_controls == 3 {
            "Connect your PC"
        } else {
            "Add another PC"
        };
        div()
            .relative()
            .flex_none()
            .h(px(if compact { 162. } else { 222. }))
            .w_full()
            .overflow_hidden()
            .rounded(px(10.))
            .bg(rgb(0x191c32))
            .child(
                img(self.scene.clone())
                    .rounded(px(10.))
                    .absolute()
                    .size_full()
                    .object_fit(gpui::ObjectFit::Fill),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap_3()
                    .px(px(if compact { 22. } else { 36. }))
                    .child(
                        div()
                            .aria_heading(if compact { 27. } else { 36. })
                            .child(title),
                    )
                    .child(
                        div()
                            .text_color(rgb(SECONDARY))
                            .text_size(px(if compact { 14. } else { 16. }))
                            .child("Stream games and apps from a PC")
                            .child(div().child("running Apollo, Vibepollo or Sunshine.")),
                    ),
            )
    }

    fn connection_row(
        &self,
        i: usize,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = &self.snapshot.page;
        let selected = p.tab_focus.is_none() && p.selected == i;
        let row = &p.rows[i];
        let (glyph, title, description) = match i {
            0 => (
                "pc",
                "Enter address",
                "Type or paste an IP address or hostname.",
            ),
            1 => (
                "scan",
                "Find nearby PCs",
                "Search your local network for hosts.",
            ),
            _ => (
                "import",
                "Import settings",
                "Bring over saved hosts and preferences.",
            ),
        };
        let detail = if row.detail.is_empty() {
            description
        } else {
            &row.detail
        };
        let heading = if matches!(
            row.label.as_str(),
            "Add addresses" | "Add host" | "Discover" | "Import settings"
        ) {
            title
        } else {
            &row.label
        };
        div()
            .id(("row", i))
            .flex()
            .flex_none()
            .items_center()
            .gap_4()
            .aria_control()
            .px(px(if compact { 14. } else { 20. }))
            .py_2()
            .min_h(px(if compact { 72. } else { 84. }))
            .aria_focus(selected, BG)
            .cursor_pointer()
            .hover(|s| s.bg(rgb(if selected { SELECTED } else { HOVER })))
            .active(|s| s.bg(rgb(PRESSED)))
            .child(icon(glyph, 22., if selected { ACCENT } else { SECONDARY }))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .flex_col()
                    .gap_1()
                    .min_w_0()
                    .child(
                        div()
                            .aria_heading(if compact { 15. } else { 16. })
                            .child(heading.to_string()),
                    )
                    .child(
                        div()
                            .aria_caption()
                            .text_size(px(if compact { 13. } else { 14. }))
                            .child(detail.to_string()),
                    ),
            )
            .when(selected && !compact, |d| d.child(key_hint("Enter")))
            .child(icon(
                if selected { "arrow" } else { "next" },
                18.,
                if selected { ACCENT } else { MUTED },
            ))
            .on_click(cx.listener(move |s, _, _, _| s.input(Action::Activate(i))))
    }

    fn button(
        &self,
        id: (&'static str, usize),
        label: String,
        gesture: Action,
        active: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .aria_control()
            .flex_none()
            .px_3()
            .py_2()
            .cursor_pointer()
            .bg(rgb(if active { SELECTED } else { PANEL }))
            .text_color(rgb(if active { ACCENT } else { TEXT }))
            .hover(|s| s.bg(rgb(HOVER)))
            .active(|s| s.bg(rgb(PRESSED)))
            .child(label)
            .on_click(cx.listener(move |s, _, _, _| s.input(gesture)))
    }

    fn stream_keyboard(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut grid = div().flex().flex_col().gap_1().w_full().flex_none();
        for (row, keys) in self.snapshot.keys.iter().enumerate() {
            let mut line = div().flex().gap_1();
            for (col, &label) in keys.iter().enumerate() {
                let index = row * 256 + col;
                line = line.child(
                    div()
                        .id(("cap", index))
                        .min_w_0()
                        .flex_1()
                        .h(px(TARGET))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(rgb(PANEL))
                        .hover(|s| s.bg(rgb(HOVER)))
                        .active(|s| s.bg(rgb(PRESSED)))
                        .child(div().min_w_0().truncate().text_size(px(13.)).child(label))
                        .on_click(cx.listener(move |s, _, _, _| s.input(Action::Activate(index)))),
                );
            }
            grid = grid.child(line);
        }
        grid
    }

    fn setting_row(&self, i: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = &self.snapshot.page;
        let row = &p.rows[i];
        let selected = p.selected == i && !row.disabled;
        let mut line = div()
            .id(("setting", i))
            .flex_none()
            .flex()
            .items_center()
            .gap_3()
            .aria_control()
            .min_h(px(58.))
            .px_4()
            .py_2()
            .aria_focus(selected, BG)
            .when(!row.disabled, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(rgb(HOVER)))
                    .active(|s| s.bg(rgb(PRESSED)))
                    .on_click(cx.listener(move |s, _, _, _| s.input(Action::Activate(i))))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(15.))
                    .text_color(rgb(if row.disabled { MUTED } else { TEXT }))
                    .child(row.label.clone()),
            );
        if let Some(percent) = row.percent.filter(|_| !row.disabled) {
            let step = |delta: i8, cx: &mut Context<Self>| {
                div()
                    .id((if delta < 0 { "less" } else { "more" }, i))
                    .size(px(TARGET))
                    .flex_none()
                    .rounded_md()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(PANEL))
                    .hover(|s| s.bg(rgb(PRESSED)))
                    .aria_heading(19.)
                    .child(if delta < 0 { "−" } else { "+" })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        cx.stop_propagation();
                        s.input(Action::Adjust(i, delta));
                    }))
            };
            line = line
                .child(step(-1, cx))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1()
                        .w(px(118.))
                        .child(
                            div()
                                .text_color(rgb(ACCENT))
                                .text_size(px(14.))
                                .child(row.detail.clone()),
                        )
                        .child(
                            div().w_full().h(px(3.)).rounded_full().bg(rgb(LINE)).child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .bg(rgb(ACCENT))
                                    .w(gpui::relative(f32::from(percent) / 100.)),
                            ),
                        ),
                )
                .child(step(1, cx));
        } else {
            line = line
                .when(!row.detail.is_empty(), |d| {
                    d.child(
                        div()
                            .max_w(gpui::relative(0.52))
                            .text_size(px(14.))
                            .text_color(rgb(if row.disabled { MUTED } else { ACCENT }))
                            .child(row.detail.clone()),
                    )
                })
                .when(!row.disabled, |d| d.child(icon("next", 16., MUTED)));
        }
        line
    }

    fn tile(&self, i: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = &self.snapshot.page;
        let row = &p.rows[i];
        let selected = p.tab_focus.is_none() && i == p.selected;
        let grid = p.layout == Layout::Grid && !row.hide_star;
        div()
            .id(("row", i))
            .min_h(px(60.))
            .justify_center()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .rounded_lg()
            .aria_focus(selected, PANEL)
            .when(!row.disabled, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(rgb(HOVER)))
                    .active(|s| s.bg(rgb(SELECTED)))
                    .on_click(cx.listener(move |s, _, _, _| s.input(Action::Activate(i))))
            })
            .when(grid, |d| {
                d.child(
                    div()
                        .h(px(134.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .bg(rgb(BG))
                        .overflow_hidden()
                        .child(match &self.covers[i] {
                            Some(cover) => img(cover.clone())
                                .size_full()
                                .object_fit(gpui::ObjectFit::Contain)
                                .into_any_element(),
                            None => div()
                                .text_3xl()
                                .text_color(rgb(MUTED))
                                .child(row.label.chars().next().unwrap_or('·').to_string())
                                .into_any_element(),
                        }),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().child(row.label.clone()))
                    .when(row.running, |d| {
                        d.child(div().text_xs().text_color(rgb(ACCENT)).child("Live"))
                    })
                    .when(grid && !row.disabled, |d| {
                        d.child(
                            div()
                                .id(("star", i))
                                .size(px(TARGET))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_md()
                                .hover(|s| s.bg(rgb(LINE)))
                                .active(|s| s.bg(rgb(SELECTED)))
                                .text_color(rgb(ACCENT))
                                .child(if row.favorite { "★" } else { "☆" })
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    cx.stop_propagation();
                                    s.input(Action::Favorite(i));
                                })),
                        )
                    }),
            )
            .when(!row.detail.is_empty(), |d| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .truncate()
                        .child(row.detail.clone()),
                )
            })
    }
}

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.snapshot.page;
        // Drive the real UI channels in a hidden window with a temporary library.
        // One action per revision prevents an OS redraw from submitting twice.
        if let Some(opened) = &self.smoke
            && self.smoke_step == self.snapshot.revision
        {
            eprintln!("Aria UI check step {} · {}", self.smoke_step, p.title);
            let section = self.snapshot.section;
            let tabs = self.snapshot.settings.as_ref();
            let action = match (self.smoke_step, section) {
                (0, Section::Browser) => tabs.map(|r| Action::Tab(r.start)),
                (1, Section::Settings) if p.save_touch && !p.rows.is_empty() => {
                    Some(Action::Tab(1))
                }
                (2, Section::Settings) if p.tab == 1 => Some(Action::Back),
                (3, Section::Browser) => tabs.map(|r| Action::Tab(r.end)),
                (4, Section::About) => Some(Action::Back),
                (5, Section::Browser) => {
                    opened.set(true);
                    None
                }
                _ => None,
            };
            self.smoke_step += 1;
            if let Some(action) = action {
                self.input(action)
            } else {
                if !opened.get() {
                    eprintln!("Aria navigation check failed at step {}", self.smoke_step);
                }
                cx.defer(|cx| cx.quit());
            }
        }
        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .font_family("Segoe UI")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, _, cx| {
                if s.prompt.is_some() {
                    s.prompt_key(e, cx);
                    return;
                }
                if s.address.is_some() {
                    s.address_key(e, cx);
                    return;
                }
                let k = &e.keystroke;
                if s.snapshot.section == Section::Player && k.key == "f10" {
                    s.input(Action::Buttons(A));
                    return;
                }
                if k.modifiers.control
                    && (k.key == "s" || k.key == "enter")
                    && s.snapshot.page.save_touch
                {
                    s.input(Action::Buttons(PLUS));
                    return;
                }
                if k.modifiers.control || k.modifiers.alt || k.modifiers.platform {
                    return;
                }
                if let Some(key) = key(&k.key, k.modifiers.shift)
                    && (!e.is_held || matches!(key, UP | DOWN | LEFT | RIGHT))
                {
                    s.input(Action::Buttons(key));
                }
            }));
        if let Some(form) = &self.prompt {
            return root.child(self.prompt_form(form, cx));
        }
        if let Some(form) = &self.address {
            return root.child(self.address_form(form, cx));
        }
        if p.confirmation.is_some() || p.pairing.is_some() {
            let mut dialog = div()
                .flex()
                .flex_col()
                .gap_4()
                .w(px(480.))
                .p_6()
                .aria_surface();
            if let Some(pair) = &p.pairing {
                dialog = dialog
                    .child(pair.host.clone())
                    .child(pair.instruction.clone())
                    .child(
                        div()
                            .text_3xl()
                            .text_color(rgb(ACCENT))
                            .child(pair.pin.clone()),
                    )
                    .child(self.button(("cancel", 0), pair.cancel.clone(), Action::Back, true, cx));
            } else if let Some(confirm) = &p.confirmation {
                dialog = dialog.child(confirm.message.clone()).child(
                    div()
                        .flex()
                        .gap_3()
                        .child(self.button(
                            ("cancel", 0),
                            confirm.cancel.clone(),
                            Action::Back,
                            false,
                            cx,
                        ))
                        .child(self.button(
                            ("confirm", 0),
                            confirm.accept.clone(),
                            Action::Confirm,
                            true,
                            cx,
                        )),
                );
            }
            return root.child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(dialog),
            );
        }

        let compact =
            window.viewport_size().width < px(980.) || window.viewport_size().height < px(660.);
        let landing = self.snapshot.add_controls > 0;
        let title = if matches!(self.snapshot.section, Section::Settings | Section::Profiles)
            && !p.tabs.is_empty()
        {
            p.tabs
                .get(p.tab)
                .cloned()
                .unwrap_or_else(|| "Settings".into())
        } else if p.title == "AriaNX-Rust" {
            p.tabs.get(p.tab).cloned().unwrap_or_else(|| "Hosts".into())
        } else {
            p.title.trim_start_matches("AriaNX-Rust  /  ").to_owned()
        };
        let content = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .px(px(if compact { 20. } else { 36. }))
            .py(px(if compact { 18. } else { 30. }))
            .gap(px(if compact { 12. } else { 18. }))
            .when(landing, |d| d.child(self.welcome(compact)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .aria_heading(if landing { 12. } else { 26. })
                            .when(landing, |d| d.text_color(rgb(MUTED)))
                            .child(if landing {
                                "CONNECTION OPTIONS".to_owned()
                            } else {
                                title
                            }),
                    )
                    .when(self.snapshot.section == Section::Player, |d| {
                        d.child(self.button(
                            ("end-session", 0),
                            "Disconnect".into(),
                            Action::Buttons(artemis_desktop::DISCONNECT),
                            false,
                            cx,
                        ))
                    })
                    .when(p.save_touch, |d| {
                        d.child(self.button(
                            ("save", 0),
                            "Save".into(),
                            Action::Buttons(PLUS),
                            true,
                            cx,
                        ))
                    })
                    .when(!landing || p.footer_status, |d| {
                        d.child(self.button(("back", 0), "Back".into(), Action::Back, false, cx))
                    }),
            )
            .child(
                div()
                    .id("rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.rows)
                    .flex()
                    .flex_col()
                    .gap(px(
                        if landing || self.snapshot.section != Section::Browser {
                            4.
                        } else if compact {
                            9.
                        } else {
                            14.
                        },
                    ))
                    .when(!self.snapshot.keys.is_empty(), |d| {
                        d.child(self.stream_keyboard(cx))
                    })
                    .children(
                        p.row_lines()
                            .filter(|_| self.snapshot.keys.is_empty())
                            .map(|line| {
                                let i = line.start;
                                if self.snapshot.section != Section::Browser {
                                    self.setting_row(i, cx).into_any_element()
                                } else if i < self.snapshot.add_controls {
                                    self.connection_row(i, compact, cx).into_any_element()
                                } else {
                                    div()
                                        .flex()
                                        .flex_none()
                                        .gap_2()
                                        .children(line.map(|i| self.tile(i, cx)))
                                        .into_any_element()
                                }
                            }),
                    )
                    .when(p.rows.is_empty(), |d| {
                        d.child(
                            div()
                                .p_4()
                                .text_color(rgb(MUTED))
                                .child("No items to display."),
                        )
                    })
                    .when_some(self.qr.clone(), |d, qr| d.child(img(qr).size(px(240.)))),
            )
            .when(landing && !p.footer_status && !compact, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .flex_none()
                        .border_t_1()
                        .border_color(rgb(LINE))
                        .pt_3()
                        .aria_caption()
                        .child(key_hint("↑"))
                        .child(key_hint("↓"))
                        .child("Select")
                        .child(div().w_3())
                        .child(key_hint("Tab"))
                        .child("Switch sections")
                        .child(div().flex_1())
                        .child(format!("Aria  v{}", env!("CARGO_PKG_VERSION"))),
                )
            })
            .when(p.save_touch && !compact, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .aria_caption()
                        .child(key_hint("Ctrl + S"))
                        .child("Save")
                        .child(key_hint("Esc"))
                        .child("Back"),
                )
            })
            .when(p.footer_status, |d| {
                d.child(
                    div().text_sm().text_color(rgb(MUTED)).child(
                        p.footer
                            .split_once("       ")
                            .map_or(p.footer.as_str(), |(_, text)| text)
                            .to_owned(),
                    ),
                )
            });
        root.flex_row()
            .when(!p.tabs.is_empty(), |d| d.child(self.sidebar(compact, cx)))
            .child(content)
    }
}
