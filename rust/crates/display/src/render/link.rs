//! The direct cable is only the first step. Do not offer Connect until
//! the companion has advertised an actual streaming host.
use super::*;
use crate::Action;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkPhase {
    Cable,
    Waiting,
    Ready,
    Stopped,
    Failed,
}

pub struct LinkView {
    pub phase: LinkPhase,
    pub instruction: String,
    pub port: u16,
    pub details: Option<String>,
    pub swap_ab: bool,
    pub swap_xy: bool,
}

const PRIMARY: Rect = Rect(864, 548, 324, 76);
const INFO: Rect = Rect(92, 548, 272, 76);
const STOP: Rect = Rect(602, 548, 230, 76);

#[test]
fn status_and_port_are_inert_and_a_pending_stop_tap_cannot_connect() {
    let mut page = LinkView {
        phase: LinkPhase::Waiting,
        instruction: String::new(),
        port: 0,
        details: None,
        swap_ab: false,
        swap_xy: true,
    }
    .page();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.hit_test(252, 582), Some(Action::Buttons(8)));
    assert_eq!(page.hit_test(1020, 446), None);
    assert_eq!(page.hit_test(710, 582), None);
    let mut touch = crate::Touch::default();
    let tap = Some((912, 582));
    assert_eq!(touch.sample(&mut page, tap), None);
    page.link.as_mut().unwrap().phase = LinkPhase::Ready;
    assert_eq!(touch.sample(&mut page, None), None);
    assert_eq!(page.hit_test(710, 582), Some(Action::Back));
    assert_eq!(touch.sample(&mut page, tap), None);
    assert_eq!(touch.sample(&mut page, None), Some(Action::Activate(0)));
}

impl LinkView {
    pub fn page(self) -> Page {
        let ready = self.phase == LinkPhase::Ready;
        let mut page = Page::rows(
            "Aria Link",
            [if ready { "Connect to PC" } else { "Stop USB" }],
        );
        let (accept, back) = if self.swap_ab { ("B", "A") } else { ("A", "B") };
        let info = if self.swap_xy { "Y" } else { "X" };
        page.footer = format!(
            "{info} Details    {back} Stop USB    {accept} {}",
            page.rows[0].label
        );
        page.link = Some(self);
        page
    }

    pub(crate) fn hit(&self, x: usize, y: usize) -> Option<Action> {
        if PRIMARY.contains(x, y) {
            Some(Action::Activate(0))
        } else if INFO.contains(x, y) {
            Some(Action::Buttons(if self.swap_xy { 8 } else { 4 }))
        } else {
            (self.phase == LinkPhase::Ready && STOP.contains(x, y)).then_some(Action::Back)
        }
    }

    pub fn heading(&self) -> &'static str {
        match self.phase {
            LinkPhase::Cable => "Connect your Switch",
            LinkPhase::Waiting => "Waiting for your PC",
            LinkPhase::Ready => "USB link ready",
            LinkPhase::Stopped => "USB disconnected",
            LinkPhase::Failed => "USB connection failed",
        }
    }
}

// The three strokes of the desktop Aria mark (usb-companion/src/icons.rs) in its
// 32-unit view box. Compute edge coverage at the actual framebuffer size.
pub(super) fn mark(f: &mut Frame, bounds: Rect, mut ink: Color) {
    let Rect(x, y, w, h) = f.physical(bounds);
    for j in 0..h {
        let v = (j as f32 + 0.5) * 32. / h as f32;
        for (top, end, left, right) in [
            (2., 28., 15. - v * 0.5, 19. - (v - 2.) * 12. / 26.),
            (
                6.15,
                28.,
                18.98 + (v - 6.15) * 0.55 - ((v - 6.15) * 1.01).min(6.),
                18.98 + (v - 6.15) * 0.55,
            ),
            (
                20.75,
                26.75,
                12.244 - (v - 20.75) * 0.462,
                19.082 + (v - 20.75) * 0.55,
            ),
        ] {
            if !(top..end).contains(&v) {
                continue;
            }
            let (l, r) = (left * w as f32 / 32., right * w as f32 / 32.);
            for i in l.floor() as usize..r.ceil() as usize {
                let u = i as f32;
                ink[3] = ((r.min(u + 1.) - l.max(u)) * 255.).round() as u8;
                f.blend(x + i, y + j, ink);
            }
        }
    }
}

fn devices(f: &mut Frame, p: Palette, phase: LinkPhase) {
    let active = phase == LinkPhase::Ready;
    let cable = if active { p.accent } else { p.muted };
    // PC and stand.
    f.rounded(Rect(974, 155, 212, 128), 13, cable);
    f.rounded(Rect(980, 161, 200, 116), 8, p.surface);
    f.fill(Rect(1076, 282, 8, 22), cable);
    f.rounded(Rect(1040, 301, 80, 6), 3, cable);
    mark(f, Rect(1055, 195, 50, 50), cable);
    // Handheld silhouette, sticks and buttons.
    f.rounded(Rect(710, 209, 180, 82), 24, p.accent);
    f.fill(Rect(739, 209, 122, 82), p.surface);
    f.rounded(Rect(744, 213, 112, 74), 4, p.accent);
    f.rounded(Rect(748, 217, 104, 66), 2, p.surface);
    for (x, y) in [(725, 234), (875, 265)] {
        f.rounded(Rect(x - 7, y - 7, 14, 14), 7, p.surface);
        let mid = 499 - y;
        for (cx, cy) in [(x, mid - 7), (x, mid + 7), (x - 7, mid), (x + 7, mid)] {
            f.rounded(Rect(cx - 2, cy - 2, 4, 4), 2, p.surface);
        }
    }
    // A broken line appears only before the USB configuration completes.
    if matches!(phase, LinkPhase::Ready | LinkPhase::Waiting) {
        f.fill(Rect(890, 248, 84, 4), cable);
    } else {
        for x in (897..969).step_by(15) {
            f.rounded(Rect(x, 248, 8, 4), 2, cable);
        }
    }
    f.rounded(Rect(888, 244, 14, 12), 3, cable);
    f.rounded(Rect(962, 244, 14, 12), 3, cable);
}

impl Renderer {
    pub(super) fn draw_link(&mut self, f: &mut Frame, page: &Page, link: &LinkView) {
        let p = self.palette;
        let ready = link.phase == LinkPhase::Ready;
        let configured = ready || link.phase == LinkPhase::Waiting;
        let on_accent = match page.theme {
            Theme::BorealisGrey | Theme::AriaLight => WHITE,
            _ => p.surface,
        };
        let panel = p.button;
        f.fill(Rect(0, 0, 1280, 720), p.surface);
        mark(f, Rect(92, 36, 52, 52), p.accent);
        self.text
            .draw(f, Rect(160, 30, 600, 60), &page.title, 30, p.text);
        self.text
            .centered(f, Rect(1028, 30, 160, 60), "Direct USB", 22, p.muted);
        f.fill(Rect(92, 112, 1096, 2), p.separator);
        self.text
            .draw(f, Rect(92, 161, 600, 70), link.heading(), 44, p.text);
        for (i, line) in link.instruction.lines().take(2).enumerate() {
            let size = self.text.fit(f, 591, line, &[24, 22, 20, 18]);
            self.text
                .draw(f, Rect(92, 242 + i * 36, 591, 36), line, size, p.muted);
        }
        devices(f, p, link.phase);
        f.rounded(Rect(92, 364, 1096, 132), 20, panel);
        if let Some(details) = &link.details {
            for (i, line) in details.lines().take(3).enumerate() {
                self.text
                    .draw(f, Rect(124, 376 + 36 * i, 1032, 36), line, 21, p.text);
            }
        } else {
            let port = format!("Port {}", link.port);
            let usb = if configured {
                "Connected"
            } else if link.phase == LinkPhase::Cable {
                "Waiting"
            } else {
                "Offline"
            };
            let desktop = if ready {
                "Connected"
            } else if configured {
                "Waiting"
            } else {
                "Offline"
            };
            let host = if ready { &port } else { "Unavailable" };
            for (i, (title, value, ok)) in [
                ("USB cable", usb, configured),
                ("Aria Link on PC", desktop, ready),
                ("Streaming host", host, ready),
            ]
            .into_iter()
            .enumerate()
            {
                let x = 130 + i * 364;
                if i > 0 {
                    f.fill(Rect(x - 36, 390, 2, 80), p.surface);
                }
                self.text.draw(f, Rect(x, 383, 300, 38), title, 21, p.muted);
                self.text.draw(
                    f,
                    Rect(x, 422, 300, 50),
                    value,
                    29,
                    if ok { p.accent } else { p.text },
                );
            }
        }
        let (accept, back) = if link.swap_ab {
            ("\u{e0e1}", "\u{e0e0}")
        } else {
            ("\u{e0e0}", "\u{e0e1}")
        };
        let info = if link.swap_xy { "\u{e0e3}" } else { "\u{e0e2}" };
        let caption = if link.details.is_some() {
            "Hide details"
        } else {
            "Details"
        };
        f.rounded(INFO, 15, panel);
        self.text
            .centered(f, INFO, &format!("{info}   {caption}"), 24, p.text);
        if ready {
            self.text
                .centered(f, STOP, &format!("{back}   Stop USB"), 23, p.text);
        }
        f.rounded(PRIMARY, 15, p.accent);
        self.text.centered(
            f,
            PRIMARY,
            &format!("{accept}   {}", page.rows[0].label),
            24,
            on_accent,
        );
    }
}
