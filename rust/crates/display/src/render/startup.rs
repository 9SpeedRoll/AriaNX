//! A short-lived menu surface, never a video frame or a progress estimate.
use super::*;

pub struct StreamStart {
    header: Page,
    app: String,
    connecting: String,
    waiting: String,
    last: Option<(u64, bool)>,
}

impl StreamStart {
    pub fn new(theme: Theme, app: &str, host: &str, test: Option<&str>) -> Self {
        let mut header = Page::rows("Starting stream", std::iter::empty::<Row>());
        if let Some(test) = test {
            header.title.push_str("  ·  ");
            header.title.push_str(test);
        }
        header.theme = theme;
        // Startup reads physical controls, independent of menu button swaps.
        header.footer = "B  Cancel       L+R+Minus+Plus  Disconnect".into();
        let host = host.trim();
        Self {
            header,
            app: app.trim().chars().take(64).collect(),
            connecting: format!("Connecting to {host:.64}"),
            waiting: format!("Waiting for video from {host:.64}"),
            last: None,
        }
    }

    /// At most one animation frame per tick. Skip missed ticks, and draw
    /// status changes or a dock transition immediately.
    pub fn draw(
        &mut self,
        renderer: &mut Renderer,
        f: &mut Frame,
        ms: u64,
        connected: bool,
        resized: bool,
    ) -> bool {
        let tick = ms / 100;
        if !resized && self.last == Some((tick, connected)) {
            return false;
        }
        let full = resized || self.last.is_none_or(|(_, old)| old != connected);
        self.last = Some((tick, connected));
        let p = Palette::for_theme(self.header.theme);
        if full {
            renderer.palette = p;
            renderer.draw_header(f, &self.header, 0);
            renderer
                .text
                .centered(f, Rect(96, 375, 1088, 64), &self.app, 42, p.text);
            let status = if connected {
                &self.waiting
            } else {
                &self.connecting
            };
            renderer
                .text
                .centered(f, Rect(96, 445, 1088, 44), status, 24, p.muted);
        }
        // The same in-memory frame survives each libnx upload. Repaint only
        // the mark and its orbit between changes of status.
        f.fill(Rect(560, 202, 160, 160), p.surface);
        link::mark(f, Rect(604, 249, 72, 72), p.accent);
        let head = (tick % 12) as usize;
        for i in 0..12 {
            let angle = (i as f32) * std::f32::consts::TAU / 12.;
            let x = (640. + 66. * angle.sin()).round() as usize;
            let y = (282. - 66. * angle.cos()).round() as usize;
            let mut color = p.accent;
            color[3] = 255 - 20 * ((head + 12 - i) % 12) as u8;
            f.rounded(Rect(x - 6, y - 6, 12, 12), 6, color);
        }
        true
    }
}

#[test]
fn animation_matches_a_clean_draw_at_both_sizes() {
    let mut renderer = Renderer::default();
    for (mode, theme) in [
        (crate::Mode::Handheld, Theme::AriaDark),
        (crate::Mode::Docked, Theme::BorealisGrey),
    ] {
        let mut f = Frame::new(mode);
        let mut start = StreamStart::new(theme, "Desktop", "Studio", Some("Full sweep"));
        assert!(start.draw(&mut renderer, &mut f, 0, false, false));
        let initial = f.rgba().to_vec();
        assert!(start.draw(&mut renderer, &mut f, 100, false, false));
        assert!(f.rgba() != initial);
        let mut fresh = Frame::new(mode);
        assert!(start.draw(&mut renderer, &mut fresh, 100, false, true));
        assert!(f.rgba() == fresh.rgba());
        assert!(start.draw(&mut renderer, &mut f, 101, true, false));
        assert!(f.rgba() != fresh.rgba());
    }
}
