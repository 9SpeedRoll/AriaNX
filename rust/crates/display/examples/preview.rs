//! Run offline with cargo run -p artemis-display --features box-art --example preview -- <output-dir>
use artemis_display::{
    Art, Confirmation, Frame, Layout, LinkPhase, LinkView, Mode, Page, Pairing, Renderer, Row,
    Theme,
};
use std::{fs, io::BufWriter, path::PathBuf};

// Synthetic 3:4 box art makes host and slot mix-ups visible without a server.
fn cover(i: usize) -> Art {
    let mut pixels = Vec::with_capacity(300 * 400 * 4);
    for y in 0..400 {
        for x in 0..300 {
            let phase = i as f32 * 0.63;
            let band = ((x as f32 * 0.017 + phase).sin() * 38. + y as f32) / 400.;
            let glow = (1. - (band - 0.5).abs() * 2.).max(0.);
            let sun = (x - 90 - (i % 3) as i32 * 54).pow(2) + (y - 145_i32).pow(2) < 55 * 55;
            let rgb = if band > 0.66 {
                [25, 29, 57]
            } else if sun {
                [255, 239, 185]
            } else {
                [
                    (70. + 64. * phase.cos() + 120. * glow) as u8,
                    (80. + 54. * phase.sin() + 80. * glow) as u8,
                    (135. + 65. * phase.sin()) as u8,
                ]
            };
            pixels.extend_from_slice(&rgb);
            pixels.push(255);
        }
    }
    Art::rgba(300, 400, pixels).unwrap()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .unwrap_or_else(|| "preview".into()),
    );
    fs::create_dir_all(&dir)?;
    let mut page = Page::rows(
        "AriaNX  /  Living room",
        [
            "Desktop",
            "Steam",
            "リビング",
            "Café",
            "Games",
            "Media",
            "Écran",
            "Studio",
            "TV",
            "Music",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, label)| Row {
            art: (i != 8).then(|| cover(i)),
            favorite: i == 1,
            running: i == 0,
            ..Row::new(label)
        }),
    );
    let mut favorites = Page::rows("Favorites", page.rows.iter().take(7).cloned());
    for (i, row) in favorites.rows.iter_mut().enumerate() {
        row.detail = if i < 4 { "Living room" } else { "Studio" }.into();
        row.favorite = true;
        row.running = false;
    }
    favorites.favorites([4, 3]);
    favorites.tabs = vec!["Favorites".into(), "Saved hosts".into(), "Unstar".into()];
    favorites.footer = "B  Back     A  Launch     Y  Unstar".into();
    favorites.selected = 5;
    page.rows.insert(0, Row::new("Profile  720p  /  60 fps"));
    page.applications(false);
    page.tabs = [
        "Applications",
        "Host settings",
        "Refresh",
        "Search",
        "Manage profiles",
        "Quit running app",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    page.footer =
        "B  Back       ZL / ZR  Tabs       X  Favorite       Y  Refresh       A  Select".into();
    page.selected = 1;
    let mut renderer = Renderer::default();
    for mode in [Mode::Handheld, Mode::Docked] {
        let (_, height) = mode.dimensions();
        let save = |name: &str, f: &Frame| -> Result<(), Box<dyn std::error::Error>> {
            let file = fs::File::create(dir.join(format!("{name}-{height}.png")))?;
            f.write_png(BufWriter::new(file))?;
            Ok(())
        };
        let mut frame = Frame::new(mode);
        #[cfg(feature = "stream-startup")]
        for (name, theme, connected) in [
            ("connecting", Theme::AriaDark, false),
            ("waiting", Theme::BorealisGrey, true),
        ] {
            let mut start = artemis_display::StreamStart::new(theme, "Desktop", "Studio", None);
            start.draw(&mut renderer, &mut frame, 200, connected, false);
            save(name, &frame)?;
        }
        for (name, phase, instruction) in [
            (
                "aria-ready",
                LinkPhase::Ready,
                "Keep Aria Link open while you stream.\nPair only if your PC asks for a PIN.",
            ),
            (
                "aria-cable",
                LinkPhase::Cable,
                "Connect directly to your PC and open Aria Link.\nWe recommend a USB 3 data cable.",
            ),
            (
                "aria-wait",
                LinkPhase::Waiting,
                "Open Aria Link on Windows and check that\nyour streaming host is running.",
            ),
            (
                "aria-error",
                LinkPhase::Failed,
                "USB error 0000828C at line 230.\nUnplug the cable, then stop USB and retry.",
            ),
        ] {
            let mut link = LinkView {
                phase, instruction: instruction.into(), port: 48589,
                details: (phase == LinkPhase::Failed).then(|| "AriaNX Bulk Probe    1209:0002    WinUSB    State 4\nReceived 0    Sent 0    Invalid 0\nHost port 0    Socket error 0    Active 10s".into()),
                swap_ab: false, swap_xy: false,
            }.page();
            renderer.draw(&mut frame, &link);
            save(name, &frame)?;
            if phase == LinkPhase::Ready {
                link.theme = Theme::AriaLight;
                renderer.draw(&mut frame, &link);
                save("aria-light", &frame)?;
                link.theme = Theme::BorealisGrey;
                renderer.draw(&mut frame, &link);
                save("aria-grey", &frame)?;
            }
        }
        for (name, theme) in [("dark", Theme::AriaDark), ("light", Theme::AriaLight)] {
            let mut settings = Page::rows(
                "Settings",
                [
                    "Language",
                    "Theme",
                    "Audio backend",
                    "Play audio on host",
                    "Audio configuration",
                ],
            );
            settings.tabs = [
                "Video",
                "Controls & Input",
                "Performance",
                "General",
                "Mesh Network",
            ]
            .map(String::from)
            .to_vec();
            settings.tab = 3;
            settings.selected = 1;
            settings.theme = theme;
            settings.rows[0].detail = "System".into();
            settings.rows[1].detail = if theme == Theme::AriaDark {
                "Aria Dark"
            } else {
                "Aria Light"
            }
            .into();
            settings.rows[2].detail = "Auto".into();
            settings.rows[3].detail = "Off".into();
            settings.rows[4].detail = "Stereo".into();
            renderer.draw(&mut frame, &settings);
            save(&format!("theme-{name}"), &frame)?;
        }
        renderer.draw(&mut frame, &page);
        save("apps", &frame)?;
        renderer.draw(&mut frame, &favorites);
        save("favorites", &frame)?;
        let mut menu = Page::text(
            "Quick Actions",
            "Keyboard\nMouse\nMove window left\nMove window right\n> Volume\nTouch screen\nMore",
        );
        menu.rows[4].percent = Some(65);
        menu.layout = Layout::Overlay;
        renderer.draw(&mut frame, &menu);
        save("overlay", &frame)?;

        let mut host = Page::text(
            "AriaNX  /  Living room",
            "Stream profile\n> Web configuration\nホスト設定\nParamètres\nEinstellungen\nНастройки",
        );
        host.tabs = page.tabs.clone();
        host.tab = 1;
        host.rows[0].detail = "720p  /  60 fps".into();
        host.set_qr(Some("https://example.invalid:47990/"));
        renderer.draw(&mut frame, &host);
        save("host", &frame)?;
        host.confirmation = Some(Confirmation {
            message: "Disconnect from Living room?".into(),
            accept: "A  Disconnect".into(),
            cancel: "B  Cancel".into(),
        });
        renderer.draw(&mut frame, &host);
        save("dialog", &frame)?;

        let mut hosts = Page::rows("AriaNX", ["Living room", "Studio", "Add host"]);
        hosts.tabs = vec!["Favorites".into(), "Saved hosts".into(), "Settings".into()];
        hosts.tab = 1;
        hosts.tab_focus = Some(2);
        renderer.draw(&mut frame, &hosts);
        save("sidebar", &frame)?;
        hosts.tab_focus = None;
        for (name, instruction, pin, back) in [
            ("pairing", "Enter this PIN on the host.", "0472", 'B'),
            ("verifying", "Verifying host certificate...", "", 'A'),
        ] {
            hosts.pairing = Some(Pairing {
                host: "Living room".into(),
                instruction: instruction.into(),
                pin: pin.into(),
                cancel: "Cancel".into(),
                back,
            });
            renderer.draw(&mut frame, &hosts);
            save(name, &frame)?;
        }
    }
    Ok(())
}
