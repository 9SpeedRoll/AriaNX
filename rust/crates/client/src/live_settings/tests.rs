use super::*;
use artemis_library::Host;
use artemis_settings::Profile;
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Home(PathBuf);
impl Home {
    fn open() -> (Self, Library) {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "artemis-live-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let home = Self(path);
        let mut library = home.reload();
        library.settings.stream.keyboard_type = 2;
        library.settings.stream.keyboard_fingers = -1;
        library.settings.stream.bitrate_kbps = 17890;
        library.settings.stream.remember_zoom_pan = true;
        library.settings.zoom_pan = ZoomPan {
            zoom: 2.,
            pan_x: 0.25,
            pan_y: 0.1,
        };
        library
            .remember(Host {
                address: "pc.local".into(),
                mac: "12-34-56-78-90-AB".into(),
                ..Default::default()
            })
            .unwrap();
        (home, library)
    }
    fn reload(&self) -> Library {
        Library::open(&self.0).unwrap()
    }
    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| e.path().is_file())
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    fs::read(e.path()).unwrap(),
                )
            })
            .collect()
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn pinch_is_global_even_with_a_named_profile() {
    let (home, mut library) = Home::open();
    for on in [true, false] {
        if !on {
            bind(&mut library, true);
        }
        let mut pending = LiveSettings::new(&library, 0).unwrap();
        let mut current = live(&library);
        current.pinch_to_zoom = on;
        pending.record([Action::PinchToZoom].into_iter(), &current);
        pending.save(&mut library).unwrap();
        assert_eq!(home.reload().settings.global.pinch_to_zoom, on);
    }
}

#[test]
fn keyboard_locale_follows_global_and_named_profile_boundaries() {
    let (home, mut library) = Home::open();
    let mut pending = LiveSettings::new(&library, 0).unwrap();
    let mut current = live(&library);
    current.profile.keyboard_locale = 4;
    pending.record([Action::KeyboardLocale].into_iter(), &current);
    pending.save(&mut library).unwrap();
    assert_eq!(home.reload().settings.stream.keyboard_locale, 4);

    bind(&mut library, true);
    let mut pending = LiveSettings::new(&library, 0).unwrap();
    let mut current = live(&library);
    current.profile.keyboard_locale = 7;
    pending.record([Action::KeyboardLocale].into_iter(), &current);
    pending.save(&mut library).unwrap();
    assert_eq!(home.reload().settings.stream.keyboard_locale, 4);
}

fn bind(l: &mut Library, keyboard_override: bool) -> String {
    let p = Profile {
        keyboard_type_override: keyboard_override,
        keyboard_type: 1,
        volume: 32,
        hidden: true,
        mapping_layout_title: "unavailable".into(),
        ..Default::default()
    };
    let id = l.profiles.create("Named", Some(&p));
    l.select_profile(0, Some(&id)).unwrap();
    id
}

fn live(l: &Library) -> Live {
    let key = l.hosts.list()[0].profile_key("");
    Live {
        profile: l.settings.effective_profile(&l.profiles, key),
        zoom: l.settings.zoom_pan,
        rotation: Default::default(),
        guide_buttons: vec![],
        mouse_buttons: vec![],
        pinch_to_zoom: l.settings.global.pinch_to_zoom,
        guide_system: 0,
        mouse_hold: 0,
        fps_position: 0,
        show_fps: l.settings.show_fps,
        detailed_stats: l.settings.detailed_stats,
        display_clock: None,
        logs: false,
        debug: false,
        hints: false,
    }
}

#[test]
fn rcas_off_survives_global_reload_but_named_sessions_use_the_saved_profile() {
    let (home, mut library) = Home::open();
    assert!(!live(&library).profile.rcas);
    for enabled in [true, false] {
        let mut current = live(&library);
        current.profile.rcas = enabled;
        let mut session = LiveSettings::new(&library, 0).unwrap();
        session.record([Action::Rcas].into_iter(), &current);
        session.save(&mut library).unwrap();
        library = home.reload();
        assert_eq!(live(&library).profile.rcas, enabled);
    }

    let sharp = Profile {
        rcas: true,
        ..Profile::default()
    };
    let id = library.profiles.create("Sharp", Some(&sharp));
    library.select_profile(0, Some(&id)).unwrap();
    let mut current = live(&library);
    assert!(current.profile.rcas);
    current.profile.rcas = false;
    let mut session = LiveSettings::new(&library, 0).unwrap();
    session.record([Action::Rcas].into_iter(), &current);
    session.save(&mut library).unwrap();
    let reloaded = home.reload();
    assert!(!reloaded.settings.stream.rcas);
    assert_eq!(live(&reloaded).profile.id, id);
    assert!(live(&reloaded).profile.rcas);
}

#[test]
fn advanced_pointer_edits_save_the_active_mode_without_changing_stick_buttons_or_named_profiles() {
    use PointerMode::*;
    for (action, mode) in [
        (Action::TrackpadGaming, GamingTrackpad),
        (Action::SwapDirectButtons, AbsoluteSwapped),
    ] {
        let (home, mut library) = Home::open();
        let mut current = live(&library);
        current.profile.pointer_mode = mode;
        current.profile.swap_mouse_keys = true; // unrelated live value
        let mut pending = LiveSettings::new(&library, 0).unwrap();
        pending.record([action].into_iter(), &current);
        pending.save(&mut library).unwrap();
        let saved = home.reload().settings.stream;
        assert_eq!(saved.pointer_mode, mode);
        assert!(!saved.swap_mouse_keys);

        bind(&mut library, true);
        let before = home.files();
        let mut pending = LiveSettings::new(&library, 0).unwrap();
        let mut current = live(&library);
        current.profile.pointer_mode = mode;
        pending.record([action].into_iter(), &current);
        pending.save(&mut library).unwrap();
        assert_eq!(before, home.files());
    }
}

#[test]
fn unbound_writes_only_changed_fields_across_drains() {
    let (home, mut l) = Home::open();
    let mut session = LiveSettings::new(&l, 0).unwrap();
    let mut v = live(&l);
    v.profile.volume_amplification = true;
    v.profile.volume = 382;
    v.profile.mouse_speed_multiplier = 81;
    v.profile.mouse_wheel_percent = 35;
    v.profile.bitrate_kbps = 1;
    v.profile.keyboard_fingers = 4;
    v.logs = true;
    v.guide_buttons = vec![7, 9];
    session.record(
        [
            Action::Amplification,
            Action::Volume,
            Action::MouseSpeed,
            Action::MouseWheelSpeed,
            Action::Logs,
            Action::GuideButtons,
        ]
        .into_iter(),
        &v,
    );
    v.profile.volume = 16;
    v.profile.pointer_mode = PointerMode::AbsoluteSwapped;
    v.profile.force_full_range_video = true;
    v.profile.scale_mode = ScaleMode::Fit;
    v.mouse_buttons = vec![1, 15];
    v.mouse_hold = 3;
    session.record(
        [
            Action::Pointer,
            Action::FullRange,
            Action::Scale,
            Action::MouseButtons,
            Action::MouseHold,
        ]
        .into_iter(),
        &v,
    );
    l.settings.stream.bitrate_kbps = 18900;
    session.save(&mut l).unwrap();
    let loaded = home.reload();
    let p = &loaded.settings.stream;
    assert_eq!(
        (p.volume, p.mouse_speed_multiplier, p.bitrate_kbps),
        (382, 81, 18900)
    );
    assert_eq!(p.mouse_wheel_percent, 35);
    assert_eq!(p.keyboard_fingers, -1);
    assert!(p.force_full_range_video && p.volume_amplification);
    assert_eq!(p.pointer_mode, PointerMode::AbsoluteSwapped);
    assert_eq!(p.scale_mode, ScaleMode::Fit);
    assert_eq!(loaded.settings.global.mouse_input_hold_time, 3);
    assert!(loaded.settings.global.write_log);
    assert_eq!(loaded.settings.global.mouse_input_buttons, [1, 15]);
    assert_eq!(loaded.settings.global.guide_key_buttons, [7, 9]);
    assert_eq!(loaded.settings.snapshot().volume, 100);
    assert_eq!(live(&loaded).profile.volume, 382);
}

#[test]
fn toggling_amplification_twice_keeps_the_intermediate_volume_cap() {
    let (home, mut l) = Home::open();
    l.settings.stream.volume_amplification = true;
    l.settings.stream.volume = 300;
    l.settings.save(l.home()).unwrap();
    let mut session = LiveSettings::new(&l, 0).unwrap();
    let mut v = live(&l);
    v.profile.volume = 100;
    session.record([Action::Amplification].into_iter(), &v);
    session.save(&mut l).unwrap();
    let stream = home.reload().settings.stream;
    assert!(stream.volume_amplification);
    assert_eq!(stream.volume, 100);
}

#[test]
fn disabling_amplification_caps_volume_even_without_a_volume_action() {
    let (home, mut l) = Home::open();
    l.settings.stream.volume_amplification = true;
    l.settings.stream.volume = 420;
    let mut session = LiveSettings::new(&l, 0).unwrap();
    let mut v = live(&l);
    v.profile.volume_amplification = false;
    session.record([Action::Amplification].into_iter(), &v);
    session.save(&mut l).unwrap();
    let p = home.reload().settings.stream;
    assert_eq!(p.volume, 100);
    assert!(!p.volume_amplification);
}

#[test]
fn profile_session_discards_stream_global_and_zoom_edits() {
    let (home, mut l) = Home::open();
    let id = bind(&mut l, true);
    let before = home.files();
    let mut session = LiveSettings::new(&l, 0).unwrap();
    let mut v = live(&l);
    assert_eq!(v.profile.id, id);
    v.profile.volume = 12;
    v.profile.remember_zoom_pan = true;
    v.profile.keyboard_fingers = 5;
    v.zoom.zoom = 3.;
    v.logs = true;
    v.guide_system = 2;
    session.record(
        [
            Action::Volume,
            Action::Remember,
            Action::Zoom,
            Action::KeyboardFingers,
            Action::Logs,
            Action::GuideSystem,
        ]
        .into_iter(),
        &v,
    );
    session.save(&mut l).unwrap();
    assert_eq!(before, home.files());
    assert_eq!(l.profiles.get(&id).unwrap().volume, 32);
    assert_eq!(l.settings.zoom_pan.zoom, 2.);
    assert!(!l.settings.global.write_log);
}

#[test]
fn overriding_keyboard_updates_the_bound_stored_profile_only() {
    let (home, mut l) = Home::open();
    let id = bind(&mut l, true);
    let mut before = home.files();
    let mut expected = l.profiles.get(&id).unwrap().clone();
    expected.keyboard_type = 3;
    let mut session = LiveSettings::new(&l, 0).unwrap();
    let mut v = live(&l);
    assert_eq!(v.profile.keyboard_type, 1);
    assert_ne!(
        v.profile.mapping_layout_title,
        expected.mapping_layout_title
    );
    v.profile.keyboard_type = 3;
    v.profile.volume = 15;
    session.record([Action::KeyboardType, Action::Volume].into_iter(), &v);
    session.save(&mut l).unwrap();
    let loaded = home.reload();
    assert_eq!(loaded.profiles.get(&id), Some(&expected));
    assert_eq!(loaded.settings.stream.keyboard_type, 2);
    let mut after = home.files();
    before.remove("profile.json");
    after.remove("profile.json");
    assert_eq!(before, after);
}

#[test]
fn inheriting_keyboard_only_updates_global_keyboard() {
    let (home, mut l) = Home::open();
    let id = bind(&mut l, false);
    let mut before = home.files();
    let mut session = LiveSettings::new(&l, 0).unwrap();
    let mut v = live(&l);
    assert_eq!(v.profile.keyboard_type, 2);
    v.profile.keyboard_type = 0;
    v.profile.swap_ui_ab = true;
    session.record([Action::KeyboardType, Action::SwapAb].into_iter(), &v);
    session.save(&mut l).unwrap();
    let loaded = home.reload();
    assert_eq!(live(&loaded).profile.keyboard_type, 0);
    assert!(!loaded.settings.stream.swap_ui_ab);
    assert_eq!(loaded.profiles.get(&id).unwrap().keyboard_type, 1);
    let mut after = home.files();
    before.remove("settings.json");
    after.remove("settings.json");
    assert_eq!(before, after);
}

#[test]
fn remember_uses_final_zoom_even_without_an_action_and_off_clears_it() {
    let (home, mut l) = Home::open();
    let mut v = live(&l);
    let mut session = LiveSettings::new(&l, 0).unwrap();
    v.zoom = ZoomPan {
        zoom: 4.,
        pan_x: 0.95,
        pan_y: -0.5,
    };
    session.record(std::iter::empty(), &v);
    session.save(&mut l).unwrap();
    assert_eq!(home.reload().settings.zoom_pan, v.zoom.normalized());
    let mut session = LiveSettings::new(&l, 0).unwrap();
    v.profile.remember_zoom_pan = false;
    session.record([Action::Remember].into_iter(), &v);
    session.save(&mut l).unwrap();
    assert_eq!(l.settings.zoom_pan, ZoomPan::default());
    assert_eq!(home.reload().settings.zoom_pan, ZoomPan::default());
    let before = home.files();
    let mut session = LiveSettings::new(&l, 0).unwrap();
    session.record([Action::Zoom, Action::Debug, Action::Info].into_iter(), &v);
    session.save(&mut l).unwrap();
    assert_eq!(home.files(), before);
}

#[test]
fn fps_visibility_survives_relaunch_with_or_without_a_profile() {
    for bound in [false, true] {
        let (home, mut l) = Home::open();
        if bound {
            bind(&mut l, true);
        }
        assert!(!l.settings.show_fps);
        for visible in [true, false] {
            let mut session = LiveSettings::new(&l, 0).unwrap();
            let mut v = live(&l);
            v.show_fps = visible;
            v.detailed_stats = visible;
            v.fps_position = 7;
            session.record(
                [Action::ShowFps, Action::FpsPosition, Action::StatsDetail].into_iter(),
                &v,
            );
            session.save(&mut l).unwrap();
            l = home.reload();
            assert_eq!(l.settings.show_fps, visible);
            assert_eq!(l.settings.detailed_stats, visible);
            assert_eq!(l.settings.fps_position, Some(7));
        }
    }
}

#[test]
fn rotation_uses_independent_display_store_without_replacing_zoom() {
    let (home, mut l) = Home::open();
    bind(&mut l, true);
    let path = home.0.join("artemis_display.json");
    fs::write(
        &path,
        br#"{"schema_version":1,"rotation":180,"zoom":3.0,"other":42}"#,
    )
    .unwrap();
    let mut l = home.reload();
    assert_eq!(l.settings.display_rotation, 180);
    let mut session = LiveSettings::new(&l, 0).unwrap();
    let mut v = live(&l);
    v.rotation = v.rotation.next();
    v.fps_position = 7;
    session.record([Action::Rotate, Action::FpsPosition].into_iter(), &v);
    session.save(&mut l).unwrap();
    assert_eq!(home.reload().settings.display_rotation, 90);
    assert_eq!(home.reload().settings.fps_position, Some(7));
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains(r#""zoom": 3.0"#) && text.contains(r#""other": 42"#));
    assert_eq!(home.reload().settings.zoom_pan.zoom, 2.);
}

#[test]
fn stale_binding_cannot_redirect_an_override_to_the_global_keyboard() {
    let (home, mut l) = Home::open();
    assert!(LiveSettings::new(&l, 42).is_err());
    bind(&mut l, true);
    let mut session = LiveSettings::new(&l, 0).unwrap();
    let mut v = live(&l);
    v.profile.keyboard_type = 0;
    session.record([Action::KeyboardType].into_iter(), &v);
    l.select_profile(0, None).unwrap();
    let before = home.files();
    assert!(session.save(&mut l).is_err());
    assert_eq!(l.settings.stream.keyboard_type, 2);
    assert_eq!(before, home.files());
}

#[test]
fn stepped_pan_is_remembered_globally_but_never_from_a_bound_profile() {
    for bound in [false, true] {
        let (home, mut l) = Home::open();
        if bound {
            bind(&mut l, true);
        }
        let mut v = live(&l);
        v.profile.remember_zoom_pan = true;
        let before = home.files();
        let start = l.settings.zoom_pan;
        v.zoom = v.zoom.nudge_pan(false, 1).nudge_pan(true, -10);
        let mut session = LiveSettings::new(&l, 0).unwrap();
        session.record([Action::PanX, Action::PanY].into_iter(), &v);
        session.save(&mut l).unwrap();
        let saved = home.reload().settings.zoom_pan;
        if bound {
            assert_eq!(saved, start);
            assert_eq!(home.files(), before);
        } else {
            assert_eq!((saved.pan_x, saved.pan_y), (0.26, 0.));
        }
    }
}
