#![cfg_attr(windows, windows_subsystem = "windows")]

mod bulk;
mod icons;
mod link;
mod live;
#[allow(dead_code)]
mod theme;

use gpui::{
    App, Bounds, Context, Div, FocusHandle, KeyDownEvent, Window, WindowBounds, WindowOptions, div,
    prelude::*, px, rgb, size,
};
use icons::{Icons, icon};
use link::State;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use theme::*;

struct LinkView {
    state: State,
    port: u16,
    legacy: bool,
    focus: FocusHandle,
    selected: Option<usize>,
    history: live::History,
    commands: mpsc::SyncSender<()>,
    requested: Arc<AtomicBool>,
}

fn worker(
    port: Option<u16>,
    legacy: bool,
    commands: mpsc::Receiver<()>,
    requested: Arc<AtomicBool>,
    updates: async_channel::Sender<(State, u16, Option<bulk::Traffic>)>,
) {
    let default_port = port.unwrap_or(bulk::DEFAULT_PORT);
    let mut last = (State::Checking, default_port, None);
    let mut enabled = true;
    let mut usb = bulk::Bulk::default();
    let mut connecting = false;
    loop {
        let state = if !enabled {
            usb = bulk::Bulk::default();
            State::Paused
        } else if default_port == 0 {
            State::InvalidPort
        } else if legacy {
            link::discover(default_port)
        } else {
            usb.poll(port)
        };
        let delay = match state {
            _ if usb.running() => Duration::from_millis(250),
            State::Ready => Duration::from_secs(10),
            State::NoHost => Duration::from_secs(5),
            _ => Duration::from_secs(2),
        };
        // A missing device usually exits on the first poll. Keep the
        // useful cable instructions visible between automatic retries.
        let waiting = !legacy && state == State::Waiting;
        let debounce = waiting && !connecting && last.0 != State::Checking;
        connecting = waiting;
        let sample = if state == State::Ready {
            usb.traffic()
        } else {
            None
        };
        let update = (state, usb.port().unwrap_or(default_port), sample);
        if !debounce && update != last {
            if updates.force_send(update.clone()).is_err() {
                break;
            }
            last = update;
        }
        if !enabled {
            if commands.recv().is_err() {
                break;
            }
        } else {
            match commands.recv_timeout(delay) {
                Ok(()) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => break,
            }
        }
        // A single queued wakeup always applies the latest requested mode.
        enabled = requested.load(Ordering::Acquire);
        usb.recheck();
        last.0 = State::Checking;
    }
}

fn row(glyph: &'static str, label: &'static str, value: String, complete: bool) -> Div {
    let ink = if complete { ACCENT } else { MUTED };
    div()
        .flex()
        .items_center()
        .gap_3()
        .h(px(54.))
        .px_4()
        .child(icon(glyph, 20., ink))
        .child(div().aria_text().flex_1().child(label))
        .child(div().aria_type(SUB).text_color(rgb(SECONDARY)).child(value))
        .child(
            div()
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(rgb(if complete { SELECTED } else { LINE }))
                .when(complete, |d| d.child(icon("confirm", 15., ACCENT))),
        )
}

impl LinkView {
    fn activate(&mut self, index: usize, cx: &mut Context<Self>) {
        let enabled = index == 0 || self.state == State::Paused;
        // Keep current readings visible throughout a manual host recheck.
        if !enabled || !self.history.active() {
            self.history.push(None);
            self.state = if enabled {
                State::Checking
            } else {
                State::Paused
            };
        }
        self.requested.store(enabled, Ordering::Release);
        if let Err(mpsc::TrySendError::Disconnected(_)) = self.commands.try_send(()) {
            self.history.push(None);
            self.state = State::SocketError;
        }
        cx.notify();
    }

    fn action(
        &self,
        index: usize,
        glyph: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let primary = index == 0;
        let ink = if primary { BG } else { TEXT };
        div()
            .id(("action", index))
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .aria_control()
            .px_4()
            .aria_text()
            .cursor_pointer()
            .border_2()
            .border_color(rgb(if self.selected == Some(index) {
                if primary { TEXT } else { ACCENT }
            } else if primary {
                ACCENT
            } else {
                LINE
            }))
            .bg(rgb(if primary { ACCENT } else { PANEL }))
            .text_color(rgb(ink))
            .hover(move |d| d.bg(rgb(if primary { PRIMARY_HOVER } else { HOVER })))
            .active(move |d| d.bg(rgb(if primary { PRIMARY_HOVER } else { PRESSED })))
            .child(icon(glyph, 18., ink))
            .child(label)
            .on_click(cx.listener(move |s, _, _, cx| {
                s.selected = None;
                s.activate(index, cx)
            }))
    }
}

impl Render for LinkView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact =
            window.viewport_size().height < px(660.) || window.viewport_size().width < px(980.);
        let connected = if self.legacy {
            matches!(
                self.state,
                State::Waiting | State::Ready | State::SocketError | State::NoHost
            )
        } else {
            self.state == State::Ready
        };
        let host = if self.legacy {
            connected && self.state != State::NoHost
        } else {
            !matches!(
                self.state,
                State::Checking | State::NoHost | State::InvalidPort | State::Paused
            )
        };
        let ready = self.state == State::Ready;
        let live = ready && !self.legacy && self.history.active();
        let paused = self.state == State::Paused;
        let (title, help) = self.state.message(self.legacy);
        let badge = if live {
            "Direct USB"
        } else if paused {
            "Paused"
        } else if ready {
            if self.legacy {
                "Discovered"
            } else {
                "Connected"
            }
        } else {
            "Auto discovery"
        };
        let margin = if compact { 24. } else { 40. };
        let mut actions = div().flex().items_center().gap_3();
        if !paused {
            actions = actions.child(self.action(1, "disconnect", "Pause", cx));
        }
        actions = actions.child(if paused {
            self.action(0, "connect", "Resume", cx)
        } else {
            self.action(0, "check", "Check now", cx)
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family(FONT)
            .aria_type(BODY)
            .text_color(rgb(TEXT))
            .bg(rgb(BG))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(
                |s, e: &KeyDownEvent, _, cx| match e.keystroke.key.as_str() {
                    "tab" | "left" | "right" => {
                        s.selected = Some(if s.state == State::Paused || s.selected != Some(0) {
                            0
                        } else {
                            1
                        });
                        cx.notify();
                    }
                    "enter" | "space" if !e.is_held => s.activate(s.selected.unwrap_or(0), cx),
                    "escape" => {
                        s.selected = None;
                        cx.notify();
                    }
                    _ => {}
                },
            ))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(if compact { 60. } else { 72. }))
                    .items_center()
                    .gap_3()
                    .px(px(margin))
                    .bg(rgb(RAIL))
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(icon("logo", 30., ACCENT))
                    .child(div().flex_1().aria_heading(SECTION).child("Aria Link"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_1()
                            .rounded_full()
                            .bg(rgb(if paused { PANEL } else { SELECTED }))
                            .text_color(rgb(if paused { MUTED } else { ACCENT }))
                            .aria_type(SUB)
                            .child(icon(
                                if live {
                                    "link"
                                } else if paused {
                                    "disconnect"
                                } else {
                                    "scan"
                                },
                                16.,
                                if paused { MUTED } else { ACCENT },
                            ))
                            .child(badge),
                    ),
            )
            .child(
                div().id("body").flex_1().overflow_y_scroll().child(
                    div()
                        .w_full()
                        .min_h_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .p(px(margin))
                        .child(
                            div()
                                .w_full()
                                .max_w(px(FORM_WIDTH))
                                .flex()
                                .flex_col()
                                .gap(px(if compact { 16. } else { 24. }))
                                .when(live, |body| body.child(self.history.panel(compact)))
                                .when(!live, |body| {
                                    body.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .aria_heading(if compact {
                                                        TITLE
                                                    } else {
                                                        HERO
                                                    })
                                                    .child(title),
                                            )
                                            .child(div().text_color(rgb(SECONDARY)).child(help)),
                                    )
                                    .child(
                                        div()
                                            .rounded(px(GROUP_RADIUS))
                                            .py_1()
                                            .bg(rgb(PANEL))
                                            .child(row(
                                                if self.legacy { "network" } else { "link" },
                                                if self.legacy {
                                                    "USB network"
                                                } else {
                                                    "Direct USB"
                                                },
                                                if connected && self.legacy {
                                                    format!("{}/30", link::PC)
                                                } else if connected {
                                                    "Connected".into()
                                                } else if self.state == State::Driver {
                                                    "WinUSB required".into()
                                                } else if self.state == State::Waiting {
                                                    "Connecting".into()
                                                } else if paused {
                                                    "Paused".into()
                                                } else {
                                                    "No link".into()
                                                },
                                                connected,
                                            ))
                                            .child(div().mx_4().h(px(1.)).bg(rgb(LINE)))
                                            .child(row(
                                                "pc",
                                                "Streaming host",
                                                if host {
                                                    format!("Ready on port {}", self.port)
                                                } else if self.state == State::NoHost {
                                                    format!("No reply on port {}", self.port)
                                                } else if self.legacy {
                                                    "Awaiting USB".into()
                                                } else {
                                                    "Pending".into()
                                                },
                                                host,
                                            ))
                                            .child(div().mx_4().h(px(1.)).bg(rgb(LINE)))
                                            .child(row(
                                                "pad",
                                                "Nintendo Switch",
                                                if ready && self.legacy {
                                                    link::SWITCH.to_string()
                                                } else if ready {
                                                    "Ready".into()
                                                } else if host {
                                                    "Awaiting confirmation".into()
                                                } else {
                                                    "Pending".into()
                                                },
                                                ready,
                                            )),
                                    )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_4()
                                        .child(div().aria_caption().flex_1().child(
                                            if self.legacy {
                                                "Discovery only. No pairing or sign-in."
                                            } else if live {
                                                "USB rates include link framing."
                                            } else {
                                                "Keep Aria Link open while streaming."
                                            },
                                        ))
                                        .child(actions),
                                ),
                        ),
                ),
            )
    }
}

#[cfg(windows)]
fn check_window_icon(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::GCLP_HICON;
    #[cfg(target_pointer_width = "64")]
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClassLongPtrW;
    #[cfg(target_pointer_width = "32")]
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClassLongW as GetClassLongPtrW;

    let handle = HasWindowHandle::window_handle(window).expect("GPUI window handle");
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        panic!("Expected a native Windows window");
    };
    // SAFETY: The live GPUI window owns this HWND. Only read its class icon.
    let icon = unsafe { GetClassLongPtrW(win32.hwnd.get() as _, GCLP_HICON) };
    assert_ne!(icon, 0, "GPUI could not load the embedded Aria Link icon");
}

fn main() {
    let smoke = std::env::args().any(|arg| arg == "--smoke");
    let legacy = std::env::args().any(|arg| arg == "--ncm");
    let port = std::env::args()
        .find_map(|a| a.strip_prefix("--port=").map(str::to_owned))
        .map(|p| p.parse::<u16>().unwrap_or(0));
    let (send, commands) = mpsc::sync_channel(1);
    let requested = Arc::new(AtomicBool::new(true));
    let (updates, receive) = async_channel::bounded(1);
    if !smoke {
        let requested = requested.clone();
        thread::Builder::new()
            .name("USB discovery".into())
            .spawn(move || worker(port, legacy, commands, requested, updates))
            .expect("Cannot start discovery");
    }
    gpui_platform::application()
        .with_assets(Icons)
        .run(move |cx: &mut App| {
            cx.text_system()
                .add_fonts(fonts())
                .expect("Cannot load Figtree");
            let bounds = Bounds::centered(None, size(px(820.), px(560.)), cx);
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(640.), px(480.))),
                    show: !smoke,
                    focus: !smoke,
                    ..Default::default()
                },
                move |window, cx| {
                    window.set_window_title("Aria Link");
                    #[cfg(windows)]
                    if smoke {
                        check_window_icon(window);
                    }
                    cx.new(|cx: &mut Context<LinkView>| {
                        let focus = cx.focus_handle();
                        focus.focus(window, cx);
                        cx.spawn_in(window, async move |this, cx| {
                            if smoke {
                                for (w, h) in
                                    [(820., 560.), (1120., 720.), (1800., 1000.), (640., 480.)]
                                {
                                    for state in [
                                        State::Checking,
                                        State::NoCable,
                                        State::AdapterError,
                                        State::WrongDevice,
                                        State::Driver,
                                        State::HelperError,
                                        State::InvalidPort,
                                        State::NoHost,
                                        State::Waiting,
                                        State::SocketError,
                                        State::Ready,
                                        State::Ready,
                                        State::Paused,
                                    ] {
                                        cx.update(|window, cx| {
                                            window.resize(size(px(w), px(h)));
                                            this.update(cx, |v, cx| {
                                                if state == State::Ready && v.state == State::Ready
                                                {
                                                    v.history = live::History::smoke();
                                                } else {
                                                    v.history.push(None);
                                                }
                                                v.state = state;
                                                cx.notify();
                                            })
                                            .unwrap();
                                            window.refresh();
                                            window.draw(cx).clear(cx);
                                        })
                                        .unwrap();
                                    }
                                }
                                let _ = cx.update(|_, cx| cx.quit());
                                return;
                            }
                            while let Ok((next, actual_port, sample)) = receive.recv().await {
                                if cx
                                    .update(|_, cx| {
                                        let _ = this.update(cx, |view, cx| {
                                            if view.state == State::Paused && next != State::Paused
                                            {
                                                return;
                                            }
                                            if view.state != State::Paused && next == State::Paused
                                            {
                                                return;
                                            }
                                            view.state = next;
                                            view.port = actual_port;
                                            view.history.push(sample);
                                            cx.notify();
                                        });
                                    })
                                    .is_err()
                                {
                                    return;
                                }
                            }
                        })
                        .detach();
                        LinkView {
                            state: State::Checking,
                            port: port.unwrap_or(bulk::DEFAULT_PORT),
                            legacy,
                            focus,
                            selected: None,
                            history: live::History::default(),
                            commands: send,
                            requested,
                        }
                    })
                },
            )
            .expect("Cannot open Aria Link");
            if !smoke {
                cx.activate(true);
            }
        });
}
