use super::*;
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
};

const PNG: &[u8] = include_bytes!("../../../../../resources/img/moonlight_96.png");
const JPEG: &[u8] = include_bytes!("../../../../../resources/img/moonlight_icon.jpg");

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "artemis-art-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn cache(&self) -> Cache {
        Cache::new(&self.0)
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn app() -> App {
    artemis_host::parse_app_list(r#"<root status_code="200"><App><ID>42</ID><AppTitle>Stream</AppTitle><UUID>abc</UUID></App></root>"#).unwrap().remove(0)
}
fn png(id: i32) -> Result<Vec<u8>, ()> {
    assert_eq!(id, 42);
    Ok(PNG.to_vec())
}
fn offline(_: i32) -> Result<Vec<u8>, ()> {
    Err(())
}
fn no_fetch(_: i32) -> Result<Vec<u8>, ()> {
    panic!("unexpected network access")
}

#[test]
fn decodes_original_assets_and_crops_overflow() {
    for bytes in [PNG, JPEG] {
        let art = decode(bytes).unwrap();
        assert_eq!((art.w, art.h, art.pixels.len()), (300, 400, 480000));
        assert!(art.pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
    }
    let mut wide = vec![0; 5 * 4 * 4];
    for row in wide.as_chunks_mut::<20>().0 {
        row[4..16].fill(255)
    }
    let result = cover(&Art::rgba(5, 4, wide).unwrap());
    assert!(result.pixels.iter().all(|&p| p == 255));
}

#[test]
fn rejects_bad_headers_truncation_and_expansion() {
    for bytes in [
        b"<root/>".as_slice(),
        &PNG[..PNG.len() - 8],
        &JPEG[..JPEG.len() - 2],
        &[0xff, 0xd8, 0xff, 0xd9],
    ] {
        assert_eq!(decode(bytes).err(), Some(Error::InvalidImage));
    }
    assert_eq!(decode(&vec![0; MAX_BYTES + 1]).err(), Some(Error::TooLarge));
    for (width, height) in [(2049, 1), (2048, 1025)] {
        let mut bytes = vec![];
        let mut writer = png::Encoder::new(&mut bytes, width, height)
            .write_header()
            .unwrap();
        writer
            .write_image_data(&vec![0; (width * height) as usize])
            .unwrap();
        writer.finish().unwrap();
        assert_eq!(decode(&bytes).err(), Some(Error::InvalidImage));
    }
}

#[test]
fn cache_is_scoped_to_host_and_app_and_survives_restart() {
    let home = Home::new();
    let mut cache = home.cache();
    let mut app = app();
    let host = "../../pc:1";
    assert_eq!(
        cache.load("", &app, no_fetch).error,
        Some(Error::MissingHost)
    );
    let first = cache.load(host, &app, png);
    assert_eq!(first.error, None);
    let pixels = first.art.unwrap().pixels;
    assert!(cache.peek(host, &app).is_some());
    assert!(cache.load(host, &app, no_fetch).art.is_some());
    app.name = "Renamed".into();
    assert!(home.cache().load(host, &app, no_fetch).art.unwrap().pixels == pixels);
    assert!(cache.load("another pc", &app, offline).art.is_none());
    app.uuid = "another app".into();
    assert!(cache.load(host, &app, offline).art.is_none());
    app.uuid.clear();
    assert!(cache.load(host, &app, png).art.is_some());
    app.name = "new app".into();
    assert!(cache.load(host, &app, offline).art.is_none());
    assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
}

#[test]
fn legacy_art_works_offline_until_a_filtered_cover_is_available() {
    let home = Home::new();
    let mut cache = home.cache();
    let app = app();
    let old = decode(PNG).unwrap();
    disk::save(&cache.directory, &legacy_key("pc", &app).unwrap(), &old).unwrap();
    assert_eq!(cache.cached("pc", &app).unwrap().pixels, old.pixels);
    assert_eq!(
        cache.load("pc", &app, offline).art.unwrap().pixels,
        old.pixels
    );
    let fresh = cache
        .load("pc", &app, |_| Ok::<_, ()>(JPEG.to_vec()))
        .art
        .unwrap();
    assert_ne!(fresh.pixels, old.pixels);
    assert_eq!(
        home.cache().load("pc", &app, no_fetch).art.unwrap().pixels,
        fresh.pixels
    );
}

#[test]
fn refresh_retains_last_good_art_and_recovers_bad_files() {
    let home = Home::new();
    let app = app();
    let mut cache = home.cache();
    let file = disk::path(&cache.directory, &key("pc", &app).unwrap());
    let old = cache.load("pc", &app, png).art.unwrap();
    let stale = home.cache().refresh("pc", &app, offline);
    assert_eq!(stale.error, Some(Error::Fetch));
    assert!(stale.art.unwrap().pixels == old.pixels);
    let invalid = cache.refresh("pc", &app, |_| Ok::<_, ()>(vec![]));
    assert_eq!(invalid.error, Some(Error::InvalidImage));
    assert!(invalid.art.unwrap().pixels == old.pixels);
    let fresh = cache.refresh("pc", &app, |_| Ok::<_, ()>(JPEG.to_vec()));
    assert_eq!(fresh.error, None);
    let new = fresh.art.unwrap();
    assert!(new.pixels != old.pixels);
    fs::rename(&file, file.with_extension("bak")).unwrap();
    assert!(home.cache().load("pc", &app, no_fetch).art.unwrap().pixels == new.pixels);
    fs::write(file.with_extension("bak"), b"corrupt").unwrap();
    fs::write(&file, vec![0; 600000]).unwrap();
    let fallback = home.cache().load("pc", &app, offline);
    assert!(fallback.art.is_none());
    assert_eq!(fallback.error, Some(Error::Fetch));
    assert_eq!(home.cache().load("pc", &app, png).error, None);
    assert!(home.cache().load("pc", &app, no_fetch).art.unwrap().pixels == old.pixels);
}

#[test]
fn missing_storage_keeps_working_memory_cache_bounded() {
    let home = Home::new();
    fs::write(home.0.join("boxart"), b"not a directory").unwrap();
    let mut cache = home.cache();
    let app = app();
    for n in 0..=RAM_ENTRIES {
        let result = cache.load(&n.to_string(), &app, png);
        assert!(matches!(result.error, Some(Error::Storage(_))));
        assert!(result.art.is_some());
    }
    assert_eq!(cache.memory.len(), RAM_ENTRIES);
    assert!(cache.peek("0", &app).is_none());
    assert!(cache.load("1", &app, no_fetch).art.is_some());
}

#[test]
fn bucket_eviction_only_removes_our_cache_entries() {
    let home = Home::new();
    let cache = home.cache();
    let art = decode(PNG).unwrap();
    let path = disk::path(&cache.directory, &[0; 32]);
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    let other = dir.join("42.png");
    fs::write(&other, b"legacy").unwrap();
    for i in 0..12 {
        disk::save(&cache.directory, &[i; 32], &art).unwrap();
    }
    assert_eq!(fs::read_dir(dir).unwrap().count(), 9);
    assert_eq!(fs::read(other).unwrap(), b"legacy");
    assert!(disk::read(&cache.directory, &[11; 32]).is_some());
}
