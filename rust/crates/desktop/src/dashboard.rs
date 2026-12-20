//! Desktop adapter for the shared client HUD. StreamMenu exposes the
//! display page and live settings, but keeps its Overlay private. This
//! read-only projection never dispatches input or saves benchmark files.
use crate::hud::Hud;
use artemis_display::{Mode, Page as Panel};
use artemis_host::ServerInfo;
use artemis_overlay::{Action, Live, Overlay, Page};
use artemis_playback::telemetry::Metrics;
use artemis_settings::{Profile, Settings};

pub struct Dashboard {
    pub renderer: Hud,
    model: Overlay,
    corner: i32,
}

impl Dashboard {
    pub fn new(settings: &Settings, profile: &Profile, host: &ServerInfo) -> Self {
        let mut model = Overlay::new(settings, profile.clone(), host, Default::default());
        model.back();
        Self {
            renderer: Hud::default(),
            model,
            corner: settings.global.debug_stats_corner,
        }
    }

    pub fn observe(&mut self, now: u64, metrics: &Metrics) {
        self.renderer.observe(now, metrics);
        self.model.benchmark.tick(now, Some(&metrics.snapshot));
    }

    pub fn sync(&mut self, panel: Option<&Panel>, live: &Live, obstructed: bool) {
        let model = &mut self.model;
        model.show(Page::Quick);
        if model.live().debug != live.debug {
            model.select_tab(Page::Performance);
            model.activate(Action::Debug);
        }
        if let Some(page) = panel.filter(|page| page.title == "Performance") {
            model.select_tab(Page::Performance);
            let b = &mut model.benchmark;
            for row in &page.rows {
                match row.label.as_str() {
                    "Stop benchmark" if !b.running() => {
                        b.start(live.profile.fps);
                    }
                    "Start benchmark" if b.running() => {
                        b.stop();
                    }
                    "Reset benchmark" if row.disabled && b.can_reset() => b.reset(),
                    _ => {}
                }
            }
        } else if obstructed {
            model.select_tab(Page::Quick);
        } else {
            model.back();
        }
    }
    pub fn update(&mut self) -> bool {
        self.renderer
            .update(Mode::Handheld, &self.model, self.corner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn benchmark_transitions_and_debug_follow_the_menu_without_covering_typing() {
        let mut settings = Settings::default();
        settings.global.show_performance_tab = true;
        let host=artemis_host::parse_server_info(
            r#"<root status_code="200"><appversion>7.1.0</appversion><PairStatus>1</PairStatus><currentgame>1</currentgame><state>BUSY</state><ServerCodecModeSupport>1</ServerCodecModeSupport></root>"#,
        ).unwrap();
        let mut hud = Dashboard::new(&settings, &settings.stream, &host);
        let mut menu = Overlay::new(
            &settings,
            settings.stream.clone(),
            &host,
            Default::default(),
        );
        menu.select_tab(Page::Performance);
        for action in [Action::StartBenchmark, Action::StopBenchmark, Action::Debug] {
            menu.activate(action);
            let page = Panel::rows(
                "Performance",
                menu.rows().into_iter().map(|r| artemis_display::Row {
                    label: r.title,
                    disabled: !r.enabled,
                    ..Default::default()
                }),
            );
            hud.sync(Some(&page), menu.live(), true);
            assert_eq!(
                hud.model.benchmark.running(),
                action == Action::StartBenchmark
            );
            hud.update();
        }
        menu.back();
        hud.sync(None, menu.live(), false);
        assert!(hud.update());
        assert!(hud.renderer.draw(None).is_some());
        hud.sync(None, menu.live(), true);
        assert!(hud.update());
        assert!(hud.renderer.draw(None).is_none());
    }
}
