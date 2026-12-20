//! Install-free hbmenu shortcuts. A compact entry point opens the current
//! client when supported. Older loaders get a standalone copy instead.
use super::{launch_url, App, HostLibrary, Pending, MAX_ARGV, SHORTCUT_PREFIX};
use artemis_update::verify_nro;
use image::{codecs::jpeg::JpegEncoder, imageops, ExtendedColorType, Rgb, RgbImage};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
};

// libnx switch/nro.h and switch/nacp.h.
const ASET: usize = 0x38;
const NACP: usize = 0x4000;
const MAIN_TITLE: &str = "AriaNX-Rust";
const TITLE_PREFIX: &str = "AriaNX-Rust  /  ";
const COPY_TITLE: &str = "AriaNX-Rust (copy)  /  ";
const AUTHOR: &[u8] = b"9SpeedRoll\0";
const CLIENT_ICON: &[u8] = include_bytes!("../../../../../resources/img/moonlight_icon.jpg");
const V1: &[u8; 16] = b"ArtemisShortcut1";
const MAGIC: &[u8; 16] = b"ArtemisShortcut2";
const ID_LEN: usize = 64;
const MAX_FILE: u64 = 256 * 1024 * 1024;

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Invalid AriaNX-Rust shortcut or NRO",
    )
}

struct Layout {
    explicit_copy: bool,
    program: u64,
    nacp: u64,
    romfs: u64,
    romfs_size: u64,
    end: u64,
}

impl Layout {
    fn read(file: &mut File) -> io::Result<Self> {
        if file.metadata()?.len() > MAX_FILE {
            return Err(invalid());
        }
        verify_nro(file)?;
        let mut size = [0u8; 4];
        file.seek(SeekFrom::Start(0x18))?;
        file.read_exact(&mut size)?;
        let program = u64::from(u32::from_le_bytes(size));
        let mut assets = [0u8; ASET];
        file.seek(SeekFrom::Start(program))?;
        file.read_exact(&mut assets)?;
        // verify_nro already bounded and ordered all sections.
        let field = |i| u64::from_le_bytes(assets[i..i + 8].try_into().unwrap());
        if field(32) != NACP as u64 {
            return Err(invalid());
        }
        let nacp = program + field(24);
        // Both clients share an author. Check the title as well so a renamed
        // C++ NRO cannot become a Rust shortcut. This is a namespace check,
        // not a trust decision about the program or its launch record.
        let mut slot = [0; 0x300];
        file.seek(SeekFrom::Start(nacp))?;
        file.read_exact(&mut slot)?;
        let end = slot[..0x200]
            .iter()
            .position(|&v| v == 0)
            .ok_or_else(invalid)?;
        let title = std::str::from_utf8(&slot[..end]).map_err(|_| invalid())?;
        let shortcut_title = title
            .strip_prefix(TITLE_PREFIX)
            .or_else(|| title.strip_prefix(COPY_TITLE));
        if !slot[0x200..].starts_with(AUTHOR)
            || (title != MAIN_TITLE && !shortcut_title.is_some_and(|s| valid_identity(s, "")))
        {
            return Err(invalid());
        }
        let romfs = program + field(40);
        let romfs_size = field(48);
        let end = (nacp + NACP as u64).max(romfs + romfs_size);
        Ok(Self {
            explicit_copy: title.starts_with(COPY_TITLE),
            program,
            nacp,
            romfs,
            romfs_size,
            end,
        })
    }
}

fn open(path: &Path) -> io::Result<(File, Layout)> {
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("nro"))
        || path.components().any(|c| c == Component::ParentDir)
        || !fs::symlink_metadata(path)?.is_file()
    {
        return Err(invalid());
    }
    let mut file = File::open(path)?;
    let layout = Layout::read(&mut file)?;
    Ok((file, layout))
}

fn shortcut_stem(credential: &str, app_id: i32, explicit_copy: bool) -> String {
    // HostLibrary supplies a validated 64-character hex credential ID.
    let suffix = if explicit_copy {
        super::COPY_SUFFIX
    } else {
        ""
    };
    format!("{SHORTCUT_PREFIX}{}-{app_id}{suffix}", &credential[..16])
}

/// Read only on a normal hbmenu startup with argc == 1. The record is as
/// untrusted as argv. Opening a shortcut never authorizes pairing or a new host.
pub fn from_forwarder(source: &Path, hosts: &HostLibrary) -> Option<Pending> {
    let (file, layout) = open(source).ok()?;
    let explicit_copy = layout.explicit_copy;
    let pending = read_record(file, layout, hosts)?;
    // A launcher retains the exported path even if two valid shortcuts
    // trade places on the SD card. Check both components against the record.
    let stem = shortcut_stem(&pending.credential, pending.request.app_id, explicit_copy);
    let directory = source.parent()?.file_name()?.to_str()?;
    let filename = source.file_name()?.to_str()?.strip_suffix(".nro")?;
    (directory == stem && filename == stem).then_some(pending)
}

fn read_record(mut file: File, layout: Layout, hosts: &HostLibrary) -> Option<Pending> {
    let length = file.metadata().ok()?.len().checked_sub(layout.end)?;
    let header = MAGIC.len() + ID_LEN + 4;
    if length <= header as u64 || length > (MAX_ARGV + header) as u64 {
        return None;
    }
    file.seek(SeekFrom::Start(layout.end)).ok()?;
    let mut bytes = vec![0; length as usize];
    file.read_exact(&mut bytes).ok()?;
    let (version, bytes) = bytes.split_at(MAGIC.len());
    let (credential, rest) = bytes.split_at(ID_LEN);
    let (size, payload) = rest.split_at(4);
    if u32::from_le_bytes(size.try_into().ok()?) as usize != payload.len() {
        return None;
    }
    let pending = if version == V1 {
        Pending::from_url(std::str::from_utf8(payload).ok()?, hosts)?
    } else if version == MAGIC {
        // Version two separates display text from the legacy argv encoding
        // (a literal "&#160;" must not silently become a space).
        let (url, title, uuid): (String, String, Option<String>) =
            serde_json::from_slice(payload).ok()?;
        let mut pending = Pending::from_url(&url, hosts)?;
        // The original address can remain valid even if its priority changed.
        // Pending verifies that it still selects one matching saved host.
        if !pending.request.app_name.is_empty()
            || !valid_identity(&title, uuid.as_deref().unwrap_or_default())
        {
            return None;
        }
        pending.request.app_name = title;
        pending.expected_uuid = uuid;
        pending
    } else {
        return None;
    };
    (credential == pending.credential.as_bytes()).then_some(pending)
}

fn valid_identity(title: &str, uuid: &str) -> bool {
    !title.trim().is_empty()
        && title.len() <= MAX_ARGV
        && uuid.len() <= MAX_ARGV
        && !title.chars().chain(uuid.chars()).any(char::is_control)
}

// Match normalizeForwarderIcon (no optional badge on the favorites action).
// The application cache already decoded the image under its resource limits.
fn icon(cover: Option<&[u8]>) -> io::Result<Vec<u8>> {
    let Some(bytes) = cover.filter(|rgba| rgba.len() == 300 * 400 * 4) else {
        return Ok(CLIENT_ICON.to_vec());
    };
    let square = RgbImage::from_fn(300, 300, |x, y| {
        let i = ((y + 50) * 300 + x) as usize * 4;
        Rgb([bytes[i], bytes[i + 1], bytes[i + 2]])
    });
    let resized = imageops::resize(&square, 256, 256, imageops::FilterType::Triangle);
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 93)
        .encode(&resized, 256, 256, ExtendedColorType::Rgb8)
        .map_err(|_| invalid())?;
    Ok(jpeg)
}

fn copy(file: &mut File, offset: u64, len: u64, out: &mut File) -> io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    if io::copy(&mut file.take(len), out)? != len {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) struct ShortcutSource<'a> {
    path: &'a Path,
    relay: Option<&'a [u8]>,
    // An automatic fallback keeps the original shortcut name. Only a user
    // selecting Standalone copy requests the additional, independent slot.
    explicit_copy: bool,
}

impl<'a> ShortcutSource<'a> {
    pub(crate) fn new(path: &'a Path, standalone: bool) -> Self {
        Self {
            path,
            explicit_copy: standalone,
            #[cfg(target_os = "horizon")]
            relay: if !standalone && path == Path::new(super::RUST_NRO) {
                super::relay::template()
            } else {
                None
            },
            #[cfg(not(target_os = "horizon"))]
            relay: None,
        }
    }

    pub(crate) fn create(
        self,
        output_dir: &Path,
        hosts: &HostLibrary,
        index: usize,
        app: &App,
        from_favorite: bool,
        cover: Option<&[u8]>,
    ) -> io::Result<PathBuf> {
        if from_favorite {
            let pending = Pending::favorite(hosts, index, app).ok_or_else(invalid)?;
            write_forwarder(
                self,
                output_dir,
                hosts,
                index,
                app,
                pending.expected_uuid.as_deref(),
                cover,
            )
        } else {
            write_forwarder(self, output_dir, hosts, index, app, Some(&app.uuid), cover)
        }
    }
}

fn metadata(file: &mut File, layout: &Layout, title: &str) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(layout.nacp))?;
    let mut bytes = vec![0; NACP];
    file.read_exact(&mut bytes)?;
    let name = title.as_bytes();
    for slot in bytes[..0x3000].as_chunks_mut::<0x300>().0 {
        slot.fill(0);
        slot[..name.len()].copy_from_slice(name);
        slot[0x200..0x200 + AUTHOR.len()].copy_from_slice(AUTHOR);
    }
    Ok(bytes)
}

/// Publish the NRO last. Track only files we created, including a sidecar that
/// failed to flush. Leave any pre-existing files alone on failure.
fn publish(partial: &Path, path: &Path, jpeg: &[u8], manifest: &[u8]) -> io::Result<()> {
    let mut created = Vec::with_capacity(2);
    let result = (|| {
        for (name, data) in [("icon.jpg", jpeg), ("launch.json", manifest)] {
            let sidecar = path.with_file_name(name);
            let mut out = File::create_new(&sidecar)?;
            created.push(sidecar);
            out.write_all(data)?;
            out.sync_all()?;
        }
        if path.try_exists()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(partial, path)
    })();
    if result.is_err() {
        for file in created {
            let _ = fs::remove_file(file);
        }
    }
    result
}

/// After explicit confirmation, run on a joined worker. Pass the running NRO,
/// an existing hbmenu directory (sdmc:/switch), and optional 300×400 RGBA art.
/// Each host/app and shortcut choice gets an exclusive directory.
/// The title is display metadata only. No remote strings enter a file path.
pub fn create_forwarder(
    source: &Path,
    output_dir: &Path,
    hosts: &HostLibrary,
    index: usize,
    app: &App,
    cover: Option<&[u8]>,
) -> io::Result<PathBuf> {
    ShortcutSource::new(source, false).create(output_dir, hosts, index, app, false, cover)
}

fn write_forwarder(
    source: ShortcutSource<'_>,
    output_dir: &Path,
    hosts: &HostLibrary,
    index: usize,
    app: &App,
    uuid: Option<&str>,
    cover: Option<&[u8]>,
) -> io::Result<PathBuf> {
    let host = hosts.list().get(index).ok_or_else(invalid)?;
    let url = launch_url(host, app.id);
    if !valid_identity(&app.name, &app.uuid)
        || Pending::from_url(&url, hosts).is_none_or(|p| p.host() != index)
    {
        return Err(invalid());
    }
    let payload = serde_json::to_vec(&(url, &app.name, uuid)).map_err(|_| invalid())?;
    if payload.len() > MAX_ARGV {
        return Err(invalid());
    }
    let credential = host.credential_id();
    let (mut file, mut layout) = open(source.path)?;
    if let Some(program) = source.relay {
        artemis_update::verify_rust_nro(&mut file)?;
        // Only the asset-free program linked into this build may be used.
        // Its title, icon and record are supplied below.
        verify_nro(&mut io::Cursor::new(program))?;
        if program[0x18..0x1c] != (program.len() as u32).to_le_bytes() {
            return Err(invalid());
        }
        layout.romfs_size = 0;
    }
    let prefix = if source.explicit_copy {
        COPY_TITLE
    } else {
        TITLE_PREFIX
    };
    let title = format!("{prefix}{}", app.name.trim());
    let title = &title[..title.floor_char_boundary(0x1ff)];
    let nacp = metadata(&mut file, &layout, title)?;
    let jpeg = icon(cover)?;
    let mut assets = [0; ASET];
    assets[..4].copy_from_slice(b"ASET");
    let mut offset = ASET as u64;
    for (i, size) in [
        (8, jpeg.len() as u64),
        (24, NACP as u64),
        (40, layout.romfs_size),
    ] {
        if size == 0 {
            continue;
        }
        assets[i..i + 8].copy_from_slice(&offset.to_le_bytes());
        assets[i + 8..i + 16].copy_from_slice(&size.to_le_bytes());
        offset += size;
    }
    let stem = shortcut_stem(&credential, app.id, source.explicit_copy);
    // Launchers start the updated primary and pass only a record selector.
    // hbmenu can also run a standalone copy with argc == 1. Both routes check
    // the same host credential, name and UUID without parsing launch.json.
    let manifest = serde_json::to_vec_pretty(&serde_json::json!({
        "schema": "arianx-rust.launch.v1",
        "title": title,
        "author": "9SpeedRoll",
        "path": super::RUST_NRO,
        "argv": [super::RUST_NRO, format!("{}{stem}", super::SHORTCUT_ARG)],
        "icon": "icon.jpg"
    }))
    .map_err(|_| invalid())?;
    let directory = output_dir.join(&stem);
    fs::create_dir(&directory)?;
    let path = directory.join(format!("{stem}.nro"));
    // The exclusive new directory serializes all AriaNX-Rust writers. Don't
    // expose partial NROs to hbmenu if the SD card fills or power is lost.
    let partial = directory.join("shortcut.part");
    let mut output = File::create_new(&partial).inspect_err(|_| {
        let _ = fs::remove_dir(&directory);
    })?;
    let write = || -> io::Result<()> {
        if let Some(program) = source.relay {
            output.write_all(program)?;
        } else {
            copy(&mut file, 0, layout.program, &mut output)?;
        }
        output.write_all(&assets)?;
        output.write_all(&jpeg)?;
        output.write_all(&nacp)?;
        copy(&mut file, layout.romfs, layout.romfs_size, &mut output)?;
        output.write_all(MAGIC)?;
        output.write_all(credential.as_bytes())?;
        output.write_all(&(payload.len() as u32).to_le_bytes())?;
        output.write_all(&payload)?;
        output.sync_all()?;
        drop(output);
        let mut staged = File::open(&partial)?;
        let built = Layout::read(&mut staged)?;
        if built.explicit_copy != source.explicit_copy
            || read_record(staged, built, hosts).is_none_or(|p| {
                p.host() != index
                    || p.request.app_id != app.id
                    || p.request.app_name != app.name
                    || p.expected_uuid.as_deref() != uuid
            })
        {
            return Err(invalid());
        }
        publish(&partial, &path, &jpeg, &manifest)
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&partial);
        let _ = fs::remove_dir(directory);
        return Err(error);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_library::Host;
    use std::env;

    struct Scratch(PathBuf);
    impl Scratch {
        fn new(name: &str) -> Self {
            let path =
                env::temp_dir().join(format!("artemis-shortcut-{name}-{}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    fn sample() -> (HostLibrary, App) {
        let mut hosts = HostLibrary::default();
        hosts
            .upsert(Host {
                address: "studio.local".into(),
                ..Host::default()
            })
            .unwrap();
        (
            hosts,
            App {
                id: 42,
                name: "Café / 日本".into(),
                uuid: "test-app".into(),
                server_order: 1,
            },
        )
    }
    // libnx NroHeader, NroAssetHeader, language table and a RomFS sentinel.
    fn fixture(home: &Path) -> PathBuf {
        let mut bytes = vec![0; 0x3000];
        bytes[0x10..0x14].copy_from_slice(b"NRO0");
        bytes[0x18..0x1c].copy_from_slice(&0x3000u32.to_le_bytes());
        for i in 0..3 {
            let start = 0x20 + 8 * i;
            bytes[start..start + 4].copy_from_slice(&(0x1000 * i as u32).to_le_bytes());
            bytes[start + 4..start + 8].copy_from_slice(&0x1000u32.to_le_bytes());
        }
        bytes.extend_from_slice(b"ASET\0\0\0\0");
        for field in [0u64, 0, 0x38, 0x4000, 0x4038, 7] {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
        let mut nacp = vec![0; NACP];
        nacp[..MAIN_TITLE.len()].copy_from_slice(MAIN_TITLE.as_bytes());
        nacp[0x200..0x20a].copy_from_slice(b"9SpeedRoll\0");
        nacp[0x3060..0x3065].copy_from_slice(b"1.0.0");
        bytes.extend_from_slice(&nacp);
        bytes.extend_from_slice(b"romfs!!");
        let path = home.join("AriaNX-Rust.nro");
        fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn shortcut_rejects_a_reused_id_and_name_even_when_the_host_is_idle() {
        let scratch = Scratch::new("identity");
        let (hosts, app) = sample();
        let source = fixture(&scratch.0);
        let path = create_forwarder(&source, &scratch.0, &hosts, 0, &app, None).unwrap();
        let lookup = |info: &artemis_host::ServerInfo, reported: &App| {
            from_forwarder(&path, &hosts).unwrap().launch(
                &hosts,
                0,
                info,
                std::slice::from_ref(reported),
            )
        };
        let mut info =
            artemis_host::parse_server_info(include_str!("../../../host/tests/server.xml"))
                .unwrap();
        let mut reported = app.clone();
        reported.server_order += 1;
        assert!(!lookup(&info, &reported).unwrap().resume);
        reported.uuid = "replacement".into();
        assert!(lookup(&info, &reported).is_none());
        reported.uuid.clear();
        assert!(lookup(&info, &reported).is_none());
        info.current_game = app.id;
        info.current_game_uuid = "replacement".into();
        assert!(lookup(&info, &app).is_none());
        info.current_game_uuid = app.uuid.clone();
        assert!(lookup(&info, &app).unwrap().resume);
    }

    #[test]
    fn record_keeps_literal_title_text_and_a_legacy_host_without_uuids() {
        let scratch = Scratch::new("literal");
        let (hosts, mut app) = sample();
        app.name = r#"Game "A" &#160; + Game B / 日本"#.into();
        app.uuid.clear();
        let source = fixture(&scratch.0);
        let path = create_forwarder(&source, &scratch.0, &hosts, 0, &app, None).unwrap();
        let info = artemis_host::parse_server_info(include_str!("../../../host/tests/server.xml"))
            .unwrap();
        let pending = from_forwarder(&path, &hosts).unwrap();
        assert_eq!(pending.request.app_name, app.name);
        assert_eq!(pending.expected_uuid.as_deref(), Some(""));
        assert!(pending
            .launch(&hosts, 0, &info, std::slice::from_ref(&app))
            .is_some());
        app.uuid = "replacement".into();
        assert!(from_forwarder(&path, &hosts)
            .unwrap()
            .launch(&hosts, 0, &info, &[app])
            .is_none());
    }

    #[test]
    fn saved_favorite_and_its_shortcut_reject_a_replacement_with_a_new_uuid() {
        let scratch = Scratch::new("reused");
        let (mut hosts, mut game) = sample();
        game.uuid.clear();
        let host = hosts.list()[0].clone();
        assert!(hosts.set_favorite(&host, &game, true));
        let mut settings = artemis_settings::Settings::default();
        hosts.write_to(&mut settings).unwrap();
        let hosts = HostLibrary::from_settings(&settings).unwrap();
        let selected = hosts.list()[0].favorites[0].selection();
        let source = fixture(&scratch.0);
        let path = ShortcutSource::new(&source, false)
            .create(&scratch.0, &hosts, 0, &selected, true, None)
            .unwrap();
        let info = artemis_host::parse_server_info(include_str!("../../../host/tests/server.xml"))
            .unwrap();
        let intents = || {
            [
                Pending::favorite(&hosts, 0, &selected).unwrap(),
                from_forwarder(&path, &hosts).unwrap(),
            ]
        };
        for intent in intents() {
            assert!(intent
                .launch(&hosts, 0, &info, std::slice::from_ref(&game))
                .is_some());
        }
        game.uuid = "replacement".into();
        for intent in intents() {
            assert!(intent
                .launch(&hosts, 0, &info, std::slice::from_ref(&game))
                .is_none());
        }
    }

    #[test]
    fn offline_shortcut_preserves_migrated_favorites_without_inventing_an_empty_uuid() {
        let scratch = Scratch::new("migrated");
        let (mut hosts, game) = sample();
        let source = fixture(&scratch.0);
        let mut host = hosts.list()[0].clone();
        let saved: artemis_library::Favorite =
            serde_json::from_value(serde_json::json!({"name": game.name, "id": game.id})).unwrap();
        assert_eq!(
            serde_json::to_value(&saved).unwrap(),
            serde_json::json!({"name": game.name, "id": game.id})
        );
        let selected = saved.selection();
        assert!(selected.uuid.is_empty());
        assert!(ShortcutSource::new(&source, false)
            .create(&scratch.0, &hosts, 0, &selected, true, None)
            .is_err());
        host.favorites.push(saved);
        hosts.upsert(host).unwrap();
        let path = ShortcutSource::new(&source, false)
            .create(&scratch.0, &hosts, 0, &selected, true, None)
            .unwrap();
        let info = artemis_host::parse_server_info(include_str!("../../../host/tests/server.xml"))
            .unwrap();
        assert!(Pending::favorite(&hosts, 0, &selected)
            .unwrap()
            .launch(&hosts, 0, &info, std::slice::from_ref(&game))
            .is_some());
        let link = || from_forwarder(&path, &hosts).unwrap();
        assert!(link().expected_uuid.is_none());
        let launch = link()
            .launch(&hosts, 0, &info, std::slice::from_ref(&game))
            .unwrap();
        assert_eq!(launch.app.uuid, game.uuid);
        let renamed = App {
            name: "Changed".into(),
            ..game
        };
        assert!(link().launch(&hosts, 0, &info, &[renamed]).is_none());
    }

    #[test]
    fn version_one_launch_urls_still_open_and_reject_a_conflicting_running_uuid() {
        let scratch = Scratch::new("legacy");
        let (hosts, app) = sample();
        let stem = format!("AriaNX-Rust-{}-42", &hosts.list()[0].credential_id()[..16]);
        let dir = scratch.0.join(&stem);
        fs::create_dir(&dir).unwrap();
        let source = dir.join(format!("{stem}.nro"));
        fs::rename(fixture(&scratch.0), &source).unwrap();
        let url = super::super::forwarder(&hosts, 0, &app).unwrap().url;
        let mut file = File::options().append(true).open(&source).unwrap();
        file.write_all(b"ArtemisShortcut1").unwrap();
        file.write_all(hosts.list()[0].credential_id().as_bytes())
            .unwrap();
        file.write_all(&(url.len() as u32).to_le_bytes()).unwrap();
        file.write_all(url.as_bytes()).unwrap();
        drop(file);
        let mut info =
            artemis_host::parse_server_info(include_str!("../../../host/tests/server.xml"))
                .unwrap();
        let pending = from_forwarder(&source, &hosts).unwrap();
        assert_eq!(pending.request.app_name, app.name);
        assert!(pending.expected_uuid.is_none());
        assert!(pending
            .launch(&hosts, 0, &info, std::slice::from_ref(&app))
            .is_some());
        info.current_game = app.id;
        info.current_game_uuid = "another".into();
        assert!(from_forwarder(&source, &hosts)
            .unwrap()
            .launch(&hosts, 0, &info, &[app])
            .is_none());
    }

    #[test]
    fn invalid_shortcut_identity_cannot_leave_a_partial_file() {
        let scratch = Scratch::new("invalid");
        let (hosts, mut app) = sample();
        let source = fixture(&scratch.0);
        for uuid in ["a\0b".to_owned(), "c\rd".into(), "x".repeat(MAX_ARGV)] {
            app.uuid = uuid;
            assert!(create_forwarder(&source, &scratch.0, &hosts, 0, &app, None).is_err());
        }
        app.uuid.clear();
        for title in ["", " ", "\n", "Game\0"] {
            app.name = title.into();
            assert!(create_forwarder(&source, &scratch.0, &hosts, 0, &app, None).is_err());
        }
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 1);
    }

    #[test]
    fn writes_a_new_hbmenu_entry_and_keeps_program_and_romfs() {
        let scratch = Scratch::new("layout");
        let (hosts, app) = sample();
        let source = fixture(&scratch.0);
        let before = fs::read(&source).unwrap();
        assert!(from_forwarder(&source, &hosts).is_none());
        let cover = vec![160u8; 300 * 400 * 4];
        let path = create_forwarder(&source, &scratch.0, &hosts, 0, &app, Some(&cover)).unwrap();
        let bytes = fs::read(&path).unwrap();
        let (_, layout) = open(&path).unwrap();
        assert_eq!(&bytes[..0x3000], &before[..0x3000]);
        assert_eq!(
            &bytes[layout.romfs as usize..layout.end as usize],
            b"romfs!!"
        );
        let jpeg = &bytes[0x3038..layout.nacp as usize];
        assert_eq!(fs::read(path.with_file_name("icon.jpg")).unwrap(), jpeg);
        let picture = image::load_from_memory(jpeg).unwrap();
        assert_eq!((picture.width(), picture.height()), (256, 256));
        let nacp = &bytes[layout.nacp as usize..layout.romfs as usize];
        for slot in nacp[..0x3000].as_chunks::<0x300>().0 {
            assert!(slot.starts_with("AriaNX-Rust  /  Café / 日本\0".as_bytes()));
            assert!(slot[0x200..].starts_with(b"9SpeedRoll\0"));
        }
        assert_eq!(&nacp[0x3060..0x3065], b"1.0.0");
        let request = from_forwarder(&path, &hosts).unwrap();
        assert_eq!(request.host(), 0);
        assert_eq!(request.request.app_name, app.name);
        assert_eq!(
            create_forwarder(&source, &scratch.0, &hosts, 0, &app, None)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read(&source).unwrap(), before);
    }

    #[test]
    fn shortcut_record_must_match_its_host_and_app_path() {
        let scratch = Scratch::new("swapped");
        let (mut hosts, app) = sample();
        hosts
            .upsert(Host {
                address: "den.local".into(),
                ..Host::default()
            })
            .unwrap();
        let source = fixture(&scratch.0);
        let shortcut = |host, app| {
            let path = create_forwarder(&source, &scratch.0, &hosts, host, app, None).unwrap();
            let pending = from_forwarder(&path, &hosts).unwrap();
            assert_eq!((pending.host(), pending.request.app_id), (host, app.id));
            path
        };
        let original = shortcut(0, &app);
        let stem = original.file_stem().unwrap().to_str().unwrap();
        let packed = format!("{}\0--aria-shortcut={stem}\0", super::super::RUST_NRO);
        let launch = || Pending::primary(packed.as_bytes(), &hosts, &scratch.0);
        assert_eq!(launch().unwrap().request.app_id, app.id);
        let other_app = App {
            id: app.id + 1,
            ..app.clone()
        };
        for other in [shortcut(1, &app), shortcut(0, &other_app)] {
            fs::copy(&other, &original).unwrap();
            assert!(from_forwarder(&original, &hosts).is_none());
            assert!(launch().is_none());

            // Also reject a matching filename in the wrong folder and vice versa.
            let wrong_dir = original.with_file_name(other.file_name().unwrap());
            let wrong_file = other.with_file_name(original.file_name().unwrap());
            for path in [wrong_dir, wrong_file] {
                fs::copy(&other, &path).unwrap();
                assert!(from_forwarder(&path, &hosts).is_none());
            }
        }
    }

    fn manifest_args(manifest: &serde_json::Value) -> String {
        manifest["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| format!("{}\0", arg.as_str().unwrap()))
            .collect()
    }

    fn exercise_relay(home: &Path, source: &Path, program: &[u8]) {
        use super::super::{relay::handoff, RUST_NRO};
        let (hosts, app) = sample();
        let target = write_forwarder(
            ShortcutSource {
                path: source,
                relay: Some(program),
                explicit_copy: false,
            },
            home,
            &hosts,
            0,
            &app,
            Some(&app.uuid),
            None,
        )
        .unwrap();
        let built = fs::read(&target).unwrap();
        assert!(built.starts_with(program));
        assert!(built.len() < program.len() + 128 * 1024);
        assert!(artemis_update::verify_rust_nro(&mut io::Cursor::new(&built)).is_err());
        let manifest = fs::read(target.with_file_name("launch.json")).unwrap();
        let packed = manifest_args(&serde_json::from_slice(&manifest).unwrap());
        let stem = target.file_stem().unwrap().to_str().unwrap();
        let name = format!("/switch/{stem}/{stem}.nro");
        let mut primary = File::open(source).unwrap();
        for name in [&name, &format!("sdmc:{name}")] {
            assert!(handoff(name, &mut primary, |path, args| {
                assert_eq!(path.to_str().unwrap(), RUST_NRO);
                let argv = args.to_str().unwrap().replace(' ', "\0") + "\0";
                assert_eq!(argv, packed);
                let pending = Pending::primary(argv.as_bytes(), &hosts, home).unwrap();
                assert_eq!(pending.request.app_name, app.name);
                assert_eq!(pending.expected_uuid.as_ref(), Some(&app.uuid));
                true
            }));
        }
        assert!(!handoff(&name, &mut primary, |_, _| false));
        for invalid in [
            RUST_NRO,
            &format!("/switch/{stem}-copy/{stem}-copy.nro"),
            &format!("{name} --appid=1"),
            &name.replace("/switch/", "/switch/../"),
        ] {
            assert!(!handoff(invalid, &mut primary, |_, _| panic!(
                "invalid source"
            )));
        }
        assert!(!handoff(&name, &mut io::Cursor::new(built), |_, _| panic!(
            "recursive target"
        )));
        // The fallback must work after the user discovers their loader drops
        // next-load arguments. Neither entry may overwrite the other.
        let fallback =
            || ShortcutSource::new(source, true).create(home, &hosts, 0, &app, false, None);
        let copy = fallback().unwrap();
        assert_eq!(fallback().unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let copy_stem = format!("{stem}-copy");
        assert_eq!(copy, home.join(&copy_stem).join(format!("{copy_stem}.nro")));
        assert_eq!(
            super::super::switch_executable(&format!("/switch/{copy_stem}/{copy_stem}.nro")),
            Some(format!("sdmc:/switch/{copy_stem}/{copy_stem}.nro").into())
        );
        assert_eq!(
            fs::read(target.with_file_name("launch.json")).unwrap(),
            manifest
        );
        assert!(fs::read(&target).unwrap().starts_with(program));
        let copy_manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(copy.with_file_name("launch.json")).unwrap()).unwrap();
        assert!(copy_manifest["title"].as_str().unwrap().contains("(copy)"));
        let args = manifest_args(&copy_manifest);
        assert_ne!(args, packed);
        assert_eq!(
            Pending::primary(args.as_bytes(), &hosts, home)
                .unwrap()
                .request
                .app_id,
            app.id
        );
        assert_eq!(
            from_forwarder(&copy, &hosts).unwrap().expected_uuid,
            Some(app.uuid)
        );
        assert!(artemis_update::verify_rust_nro(&mut File::open(&copy).unwrap()).is_err());
        let swapped = home.join("swap.tmp");
        fs::rename(&target, &swapped).unwrap();
        fs::rename(&copy, &target).unwrap();
        fs::rename(swapped, &copy).unwrap();
        assert!(Pending::primary(args.as_bytes(), &hosts, home).is_none());
        assert!(Pending::primary(packed.as_bytes(), &hosts, home).is_none());
    }

    #[test]
    fn compact_shortcut_starts_only_the_current_primary_with_a_bound_selector() {
        let scratch = Scratch::new("compact");
        let source = fixture(&scratch.0);
        let mut bytes = fs::read(&source).unwrap();
        bytes.truncate(0x3038 + NACP);
        bytes[0x3028..0x3038].fill(0);
        for i in 1..12 {
            bytes.copy_within(0x3038..0x3338, 0x3038 + 0x300 * i);
        }
        fs::write(&source, &bytes).unwrap();
        exercise_relay(&scratch.0, &source, &bytes[..0x3000]);
    }

    #[test]
    fn rust_shortcuts_preserve_other_clients_and_bind_the_manifest_to_the_copy() {
        let scratch = Scratch::new("side-by-side");
        let (hosts, mut app) = sample();
        let source = fixture(&scratch.0);
        let host = &hosts.list()[0].credential_id()[..16];
        let old = scratch.0.join(format!("Artemis-{host}-42"));
        fs::create_dir(&old).unwrap();
        let old_nro = old.join(format!("Artemis-{host}-42.nro"));
        fs::write(&old_nro, b"original").unwrap();

        let path = create_forwarder(&source, &scratch.0, &hosts, 0, &app, None).unwrap();
        let stem = format!("AriaNX-Rust-{host}-42");
        let target = "sdmc:/switch/AriaNX-Rust/AriaNX-Rust.nro";
        assert_eq!(path, scratch.0.join(&stem).join(format!("{stem}.nro")));
        assert_eq!(fs::read(&old_nro).unwrap(), b"original");
        assert_eq!(fs::read_dir(&old).unwrap().count(), 1);
        assert_eq!(
            fs::read(path.with_file_name("icon.jpg")).unwrap(),
            CLIENT_ICON
        );
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(path.with_file_name("launch.json")).unwrap()).unwrap();
        assert_eq!(
            manifest,
            serde_json::json!({
                "schema": "arianx-rust.launch.v1",
                "title": "AriaNX-Rust  /  Café / 日本",
                "author": "9SpeedRoll",
                "path": target,
                "argv": [target, format!("--aria-shortcut={stem}")],
                "icon": "icon.jpg"
            })
        );
        assert_eq!(
            super::super::switch_executable(manifest["argv"][0].as_str().unwrap()),
            Some(PathBuf::from(target)),
        );
        let packed = manifest_args(&manifest);
        let launch = || Pending::primary(packed.as_bytes(), &hosts, &scratch.0);
        let pending = launch().unwrap();
        assert_eq!(pending.request.app_name, app.name);
        assert_eq!(pending.expected_uuid.as_deref(), Some(app.uuid.as_str()));
        let server =
            artemis_host::parse_server_info(include_str!("../../../host/tests/server.xml"))
                .unwrap();
        let mut stale = app.clone();
        stale.uuid = "replaced".into();
        assert!(pending.launch(&hosts, 0, &server, &[stale]).is_none());
        let copy = fs::read(&path).unwrap();
        app.id += 1;
        let next = create_forwarder(&path, &scratch.0, &hosts, 0, &app, None).unwrap();
        assert_eq!(
            from_forwarder(&next, &hosts).unwrap().request.app_id,
            app.id
        );
        assert_eq!(fs::read(&path).unwrap(), copy);
        fs::remove_file(path).unwrap();
        assert!(launch().is_none());
    }

    #[test]
    fn primary_requires_one_exact_record_selector_and_never_accepts_overrides() {
        let scratch = Scratch::new("primary");
        let (hosts, app) = sample();
        let source = fixture(&scratch.0);
        let record = create_forwarder(&source, &scratch.0, &hosts, 0, &app, None).unwrap();
        let stem = record.file_stem().unwrap().to_str().unwrap();
        let exe = "/switch/AriaNX-Rust/AriaNX-Rust.nro";
        let selector = format!("--aria-shortcut={stem}");
        let packed = format!("{exe}\0{selector}\0");
        let resolve = |packed: &str| Pending::primary(packed.as_bytes(), &hosts, &scratch.0);
        assert_eq!(resolve(&packed).unwrap().request.app_id, app.id);
        // Both legacy handoffs still work when no selector is present.
        let args = "--ip=studio.local\0--appid=42\0";
        let url = "moonlightswitch://launch?ip=studio.local&appid=42\0";
        for legacy in [args, url] {
            assert_eq!(
                resolve(&format!("{exe}\0{legacy}")).unwrap().request.app_id,
                app.id
            );
            assert!(resolve(&format!("{packed}{legacy}")).is_none());
            assert!(resolve(&format!("{exe}\0{legacy}{selector}\0")).is_none());
        }
        for bad in [
            packed.replace(exe, &format!("/switch/{stem}/{stem}.nro")),
            packed.replace(exe, "/switch/Artemis-Switch.nro"),
            packed.replace(stem, &format!("../{stem}")),
            packed.replace(stem, &format!("{stem}/{stem}.nro")),
            packed.replace(stem, &format!("{stem}.")),
            packed.replace(stem, &"a".repeat(MAX_ARGV)),
            format!("{packed}{selector}\0"),
            format!("{packed}\0"),
            format!("{packed}--appname=ignored\0"),
            packed.trim_end_matches('\0').into(),
        ] {
            assert!(resolve(&bad).is_none());
        }
    }

    #[test]
    fn a_renamed_original_is_never_repackaged_as_a_rust_shortcut() {
        let scratch = Scratch::new("other-client");
        let (hosts, app) = sample();
        let source = fixture(&scratch.0);
        let mut bytes = fs::read(&source).unwrap();
        for title in [
            "Artemis-Switch",
            "Artemis  /  Game",
            "AriaNX-Rusty",
            "Aria-Rust",
            "Artemis Rust",
        ] {
            bytes[0x3038..0x3238].fill(0);
            bytes[0x3038..0x3038 + title.len()].copy_from_slice(title.as_bytes());
            fs::write(&source, &bytes).unwrap();
            assert!(create_forwarder(&source, &scratch.0, &hosts, 0, &app, None).is_err());
            assert_eq!(fs::read(&source).unwrap(), bytes);
            assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 1);
        }
    }

    #[test]
    fn publication_failure_removes_own_sidecars_only() {
        let scratch = Scratch::new("sidecar-conflict");
        let partial = scratch.0.join("shortcut.part");
        let target = scratch.0.join("target.nro");
        let icon = scratch.0.join("icon.jpg");
        let manifest = scratch.0.join("launch.json");
        fs::write(&partial, b"staged").unwrap();
        for conflict in [&manifest, &target] {
            fs::write(conflict, b"other").unwrap();
            assert!(publish(&partial, &target, b"icon", b"json").is_err());
            assert_eq!(fs::read(conflict).unwrap(), b"other");
            assert_eq!(fs::read(&partial).unwrap(), b"staged");
            assert!(!icon.exists());
            assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 2);
            fs::remove_file(conflict).unwrap();
        }
        fs::remove_file(&partial).unwrap();
        assert!(publish(&partial, &target, b"icon", b"json").is_err());
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 0);
    }

    #[test]
    fn short_corrupt_or_unbound_launch_records_are_ignored() {
        let scratch = Scratch::new("bounds");
        let (hosts, mut app) = sample();
        app.name = "日本".repeat(150);
        let source = fixture(&scratch.0);
        let path = create_forwarder(&source, &scratch.0, &hosts, 0, &app, None).unwrap();
        assert!(from_forwarder(&path, &HostLibrary::default()).is_none());
        let (_, layout) = open(&path).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        let offset = layout.nacp as usize;
        let name = &bytes[offset..offset + 512];
        assert_eq!(name.last(), Some(&0));
        assert!(std::str::from_utf8(name).is_ok());
        let start = layout.end as usize;
        for len in [
            0,
            16,
            0x3000,
            start,
            start + 16,
            start + 83,
            bytes.len() - 1,
        ] {
            fs::write(&path, &bytes[..len]).unwrap();
            assert!(from_forwarder(&path, &hosts).is_none());
        }
        for index in [start, start + MAGIC.len(), start + MAGIC.len() + ID_LEN] {
            bytes[index] ^= 1;
            fs::write(&path, &bytes).unwrap();
            assert!(from_forwarder(&path, &hosts).is_none());
            bytes[index] ^= 1;
        }
        app.id = 0;
        assert!(create_forwarder(&source, &scratch.0, &hosts, 0, &app, None).is_err());
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 2);
    }

    #[test]
    fn interrupted_or_existing_shortcuts_are_never_replaced() {
        let scratch = Scratch::new("interrupted");
        let (hosts, app) = sample();
        let source = fixture(&scratch.0);
        let stem = format!("AriaNX-Rust-{}-42", &hosts.list()[0].credential_id()[..16]);
        let directory = scratch.0.join(&stem);
        fs::create_dir(&directory).unwrap();
        let partial = directory.join("shortcut.part");
        fs::write(&partial, b"old work").unwrap();
        assert_eq!(
            create_forwarder(&source, &scratch.0, &hosts, 0, &app, None)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(partial).unwrap(), b"old work");
        assert!(!directory.join(format!("{stem}.nro")).exists());
    }

    #[test]
    #[ignore = "Run with ARTEMIS_TEST_NRO pointing to a local Rust Switch build"]
    fn packaged_nro_round_trip() {
        let scratch = Scratch::new("built");
        let source = PathBuf::from(env::var_os("ARTEMIS_TEST_NRO").unwrap());
        let (hosts, app) = sample();
        let before = fs::read(&source).unwrap();
        let relay = fs::read(source.with_file_name("relay.nro")).unwrap();
        assert!((0x3000..=1024 * 1024).contains(&relay.len()));
        assert!(
            before
                .as_chunks::<8>()
                .0
                .iter()
                .enumerate()
                .any(|(i, chunk)| {
                    *chunk == (relay.len() as u64).to_le_bytes()
                        && before[(i + 1) * 8..].starts_with(&relay)
                }),
            "missing embedded launcher program"
        );
        let compact = Scratch::new("built-compact");
        exercise_relay(&compact.0, &source, &relay);
        let target = create_forwarder(&source, &scratch.0, &hosts, 0, &app, None).unwrap();
        let (_, layout) = open(&target).unwrap();
        let bytes = fs::read(&target).unwrap();
        assert!(artemis_update::verify_rust_nro(&mut File::open(&target).unwrap()).is_err());
        let end = layout.program as usize;
        assert_eq!(before[..end], bytes[..end]);
        let pending = from_forwarder(&target, &hosts).unwrap();
        assert_eq!(pending.request.app_id, 42);
        assert_eq!(pending.expected_uuid.as_deref(), Some(app.uuid.as_str()));
        let manifest = fs::read(target.with_file_name("launch.json")).unwrap();
        let packed = manifest_args(&serde_json::from_slice(&manifest).unwrap());
        let via_launcher = Pending::primary(packed.as_bytes(), &hosts, &scratch.0).unwrap();
        assert_eq!(via_launcher.host(), pending.host());
        assert_eq!(via_launcher.request.app_id, pending.request.app_id);
        assert_eq!(via_launcher.expected_uuid, pending.expected_uuid);
        assert_eq!(before, fs::read(&source).unwrap());
    }
}
