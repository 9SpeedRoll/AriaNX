//! Run offline with cargo run --example preview --release -- <output-dir>
use artemis_display::{Art, Confirmation, Frame, Layout, Mode, Page, Renderer, Row};
use std::{fs, io::BufWriter, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .unwrap_or_else(|| "preview".into()),
    );
    fs::create_dir_all(&dir)?;
    let art = Art::png(include_bytes!(
        "../../../../resources/img/moonlight_store_logo.png"
    ))
    .unwrap();
    let mut page = Page::rows(
        "Artemis  /  Living room",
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
        ]
        .into_iter()
        .enumerate()
        .map(|(i, label)| Row {
            art: (i % 2 == 0).then(|| art.clone()),
            favorite: i == 1,
            running: i == 0,
            ..Row::new(label)
        }),
    );
    page.layout = Layout::Grid;
    page.tabs = vec!["Applications".into(), "Host settings".into()];
    page.footer =
        "B  Back       L / R  Tabs       X  Favorite       Y  Refresh       A  Select".into();
    page.selected = 1;
    let mut renderer = Renderer::default();
    for mode in [Mode::Handheld, Mode::Docked] {
        let (width, height) = mode.dimensions();
        let save = |name: &str, f: &Frame| -> Result<(), Box<dyn std::error::Error>> {
            let file = fs::File::create(dir.join(format!("{name}-{height}.png")))?;
            let mut encoder = png::Encoder::new(BufWriter::new(file), width as u32, height as u32);
            encoder.set_color(png::ColorType::Rgba);
            encoder.write_header()?.write_image_data(f.rgba())?;
            Ok(())
        };
        let mut frame = Frame::new(mode);
        renderer.draw(&mut frame, &page);
        save("apps", &frame)?;
        let mut menu = Page::text(
            "Quick Actions",
            "Keyboard\nMouse\nMove window left\nMove window right\n> Volume\nTouch screen\nMore",
        );
        menu.rows[4].percent = Some(65);
        menu.layout = Layout::Overlay;
        renderer.draw(&mut frame, &menu);
        save("overlay", &frame)?;

        let mut host = Page::text(
            "Artemis  /  Living room",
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
    }
    Ok(())
}
