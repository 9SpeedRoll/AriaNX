//! About and attribution pages from about_tab.cpp, the bundled translations,
//! and the fork's README. Only fixed project URLs may open an external applet.
use artemis_display::{Action, Page, Row};
use artemis_host_ui::keys::{B, PLUS};
use artemis_locale::Catalog;
use artemis_update::APP_AUTHOR;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Back,
    Web(&'static str),
    CheckUpdates,
}

// Keep XITRIX first. These are attribution links, never update sources.
const LINKS: [(&str, &str); 9] = [
    (
        "XITRIX / Moonlight-Switch",
        "https://github.com/XITRIX/Moonlight-Switch",
    ),
    (
        "ClassicOldSong / Apollo",
        "https://github.com/ClassicOldSong/Apollo",
    ),
    (
        "Artemis Classic / Moonlight Noir",
        "https://github.com/ClassicOldSong/moonlight-android",
    ),
    ("Moonlight", "https://github.com/moonlight-stream"),
    (
        "derflacco / Artemide",
        "https://github.com/derflacco/moonlight-android",
    ),
    ("Nonary / Vibepollo", "https://github.com/Nonary/Vibepollo"),
    ("9SpeedRoll / AriaNX", "https://github.com/9SpeedRoll/AriaNX"),
    ("about/link_patreon", "https://www.patreon.com/xitrix"),
    (
        "about/link_gbatemp",
        "https://gbatemp.net/threads/moonlight-switch-nvidia-game-stream-client.591408/",
    ),
];

// Older language files still identify this fork as the upstream app and do
// not have an updater label. Keep credits separate from the actual publisher.
fn labels(code: &str) -> (&'static str, &'static str) {
    match code {
        "de" => ("Nach Updates suchen", "PC-Spiele auf die Switch streamen"),
        "es" => (
            "Buscar actualizaciones",
            "Transmite juegos del PC a la Switch",
        ),
        "fr" => (
            "Rechercher des mises à jour",
            "Diffusez les jeux du PC sur la Switch",
        ),
        "it" => (
            "Cerca aggiornamenti",
            "Trasmetti i giochi dal PC alla Switch",
        ),
        "ja" => ("更新を確認", "PC ゲームを Switch にストリーミング"),
        "ko" => ("업데이트 확인", "PC 게임을 Switch로 스트리밍"),
        "pt-BR" => (
            "Verificar atualizações",
            "Transmita jogos do PC para o Switch",
        ),
        "ru" => ("Проверить обновления", "Трансляция игр с ПК на Switch"),
        "zh-Hans" => ("检查更新", "将电脑游戏串流到 Switch"),
        "zh-Hant" => ("檢查更新", "將電腦遊戲串流到 Switch"),
        _ => ("Check for updates", "Stream games from your PC to Switch"),
    }
}

pub struct About {
    title: String,
    tabs: Vec<String>,
    rows: [Vec<Row>; 3],
    close: String,
    tab: usize,
    selected: [usize; 3],
}

fn text(label: impl Into<String>) -> Row {
    Row {
        label: label.into(),
        disabled: true,
        ..Default::default()
    }
}

impl About {
    pub fn new(catalog: &Catalog, version: &str) -> Self {
        Self::branded(catalog, version, "AriaNX-Rust", labels(catalog.code()).1)
    }

    pub fn aria(catalog: &Catalog, version: &str) -> Self {
        Self::branded(
            catalog,
            version,
            "Aria",
            "Stream games and apps from your PC",
        )
    }

    fn branded(catalog: &Catalog, version: &str, name: &str, summary: &str) -> Self {
        let (updates, _) = labels(catalog.code());
        let title = format!(
            "{name} v{}   /   {APP_AUTHOR}",
            version.trim_start_matches('v')
        );
        let mut tabs =
            ["about/links", "about/title", "about/thanks"].map(|key| catalog.get(key).to_owned());
        let close = match catalog.code() {
            "de" => "Schließen",
            "it" => "Chiudi",
            "pt-BR" => "Fechar",
            "ja" => "閉じる",
            _ => catalog.get("common/close"),
        }
        .to_owned();
        // The Japanese About section ships in English in the legacy catalog.
        if catalog.code() == "ja" {
            tabs = ["リンク", "このアプリについて", "謝辞"].map(str::to_owned);
        }
        let links = LINKS
            .iter()
            .map(|(key, _)| Row::new(catalog.get(key)))
            .collect();
        let about = vec![
            Row::new(updates),
            text(summary),
            text(format!("{name}  ·  {APP_AUTHOR}")),
            text("Apollo  ·  Sunshine  ·  Vibepollo"),
            text(format!("{name}  ·  GPL-3.0")),
        ];
        let mut credits = [
            ("XITRIX", "Moonlight-Switch"),
            ("9SpeedRoll Team", name),
            ("antoinebou12", "Artemis Switch"),
            ("Rock88", "Moonlight-NX"),
            ("Natinusala", "Borealis"),
            ("Moonlight Team", "Moonlight-Common-C"),
            ("Cameron Gutman", "libnx"),
            ("ClassicOldSong", "Apollo / Artemis Classic"),
            ("derflacco", "Artemide / FSR"),
            ("Nonary", "Vibepollo"),
        ]
        .map(|(name, project)| Row {
            detail: project.into(),
            ..text(name)
        })
        .to_vec();
        credits.push(text(catalog.get("about/thanks_community")));
        credits.extend(
            catalog
                .get("about/thanks_community_body")
                .lines()
                .map(|s| text(s.trim_start_matches('\u{e016}').trim())),
        );
        Self {
            title,
            tabs: tabs.into(),
            rows: [links, about, credits],
            close,
            tab: 0,
            selected: [0; 3],
        }
    }

    pub fn display(&self) -> Page {
        let mut page = Page::rows(&self.title, self.rows[self.tab].iter().cloned());
        page.tabs = self.tabs.clone();
        page.tab = self.tab;
        page.selected = self.selected[self.tab];
        page.footer = format!("B  {}", self.close);
        if self.tab == 0 {
            let url = LINKS[page.selected].1;
            page.set_qr(Some(url));
            page.footer.push_str("       ");
            page.footer.push_str(url);
        }
        page
    }

    /// The host application runs web and update effects. Keep the selected
    /// project's QR visible if its browser applet cannot be opened.
    pub fn input(&mut self, action: Action) -> Option<Effect> {
        match action {
            Action::Back => return Some(Effect::Back),
            Action::Buttons(keys) if keys & (B | PLUS) != 0 => return Some(Effect::Back),
            Action::Buttons(keys) => {
                let action = self.display().buttons(keys)?;
                if !matches!(action, Action::Buttons(_)) {
                    return self.input(action);
                }
            }
            Action::Tab(i) if i < self.tabs.len() => self.tab = i,
            Action::Focus(i) | Action::Activate(i) => {
                let row = self.rows[self.tab].get(i)?;
                self.selected[self.tab] = i;
                if matches!(action, Action::Activate(_)) && !row.disabled {
                    return match self.tab {
                        0 => Some(Effect::Web(LINKS.get(i)?.1)),
                        1 if i == 0 => Some(Effect::CheckUpdates),
                        _ => None,
                    };
                }
            }
            _ => (),
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_display::{Frame, Mode, Renderer};
    use artemis_host_ui::keys::{A, R};
    use artemis_locale::APP_LOCALES;

    #[test]
    fn aria_uses_desktop_branding_and_keeps_upstream_attribution() {
        let mut ui = About::aria(&Catalog::new("en-US", "").unwrap(), "v1.0");
        let page = ui.display();
        assert!(page.title.starts_with("Aria v1.0 "));
        assert!(page.rows[0].label.starts_with("XITRIX"));
        ui.input(Action::Tab(1));
        assert!(ui.display().rows[2].label.starts_with("Aria  "));
    }
    #[test]
    fn bundled_languages_keep_the_fork_publisher_and_upstream_credits() {
        for (locale, _) in APP_LOCALES {
            let catalog = Catalog::new(locale, "en-US").unwrap();
            let mut ui = About::new(&catalog, "v1.2.3");
            let page = ui.display();
            assert!(page.title.contains("AriaNX-Rust v1.2.3"));
            assert!(page.title.contains("9SpeedRoll"));
            assert!(page.rows[0].label.starts_with("XITRIX"));
            assert!(page.rows.iter().all(|r| !r.label.starts_with("about/")));
            assert_eq!(
                ui.input(Action::Buttons(A)),
                Some(Effect::Web("https://github.com/XITRIX/Moonlight-Switch"))
            );
            ui.input(Action::Buttons(R));
            assert_eq!(ui.display().tab, 1);
            assert_eq!(ui.input(Action::Activate(0)), Some(Effect::CheckUpdates));
            assert_eq!(ui.input(Action::Activate(2)), None);
            ui.input(Action::Tab(2));
            let credits = ui.display();
            assert_eq!(credits.rows[0].label, "XITRIX");
            assert_eq!(credits.rows[1].label, "9SpeedRoll Team");
            assert_eq!(credits.rows[1].detail, "AriaNX-Rust");
            assert!(credits.rows.iter().any(|r| r.detail.contains("Vibepollo")));
            assert!(credits.rows.iter().any(|r| r.label.contains("#110")));
            assert_eq!(ui.input(Action::Back), Some(Effect::Back));
        }
    }
    #[test]
    fn links_and_touch_are_bounded_and_qr_survives_browser_failure() {
        let mut ui = About::new(&Catalog::new("fr", "").unwrap(), "2.0.0");
        let mut renderer = Renderer::default();
        let mut frame = Frame::new(Mode::Handheld);
        let page = ui.display();
        assert_eq!(page.tabs[1], "À propos");
        assert!(page.footer.contains("Fermer"));
        for (i, (_, url)) in LINKS.iter().enumerate() {
            assert_eq!(ui.input(Action::Activate(i)), Some(Effect::Web(url)));
            assert!(ui.display().footer.ends_with(url));
        }
        assert_eq!(ui.input(Action::Tab(usize::MAX)), None);
        assert_eq!(ui.input(Action::Activate(usize::MAX)), None);
        assert_eq!(ui.input(Action::Focus(4)), None);
        let page = ui.display();
        assert!(page.footer.ends_with("derflacco/moonlight-android"));
        renderer.draw(&mut frame, &page);
        let quiet_zone = (184 * 1280 + 860) * 4;
        assert_eq!(&frame.rgba()[quiet_zone..quiet_zone + 4], &[255; 4]);
        let action = page.hit_test(634, 446).unwrap();
        assert_eq!(
            ui.input(action),
            Some(Effect::Web(
                "https://github.com/derflacco/moonlight-android"
            ))
        );
    }
}
