use super::{saved_default, Case, Run, HEADER};
use crate::{
    console::Console,
    control::Result,
    hosts::{Applications, Target},
    logging::Logging,
    media::{self, End},
    pair::Cancellation,
    switch::{artemis_console_ready, Window},
};
use artemis_display::{Action, Page};
use artemis_host_ui::keys::{A, B, DOWN, UP};
use artemis_overlay::StreamPreferences;
use std::{
    fs,
    io::Write,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn on(value: bool) -> &'static str {
    if value {
        "On"
    } else {
        "Off"
    }
}

enum Pick {
    Row(usize),
    Back,
    Exit,
}

fn choose(ui: &Console, w: &mut Window, mut page: Page, choices: usize) -> Result<Pick> {
    let mut dirty = true;
    loop {
        if dirty && !w.show(&page) {
            return Err("Combination Test needs the graphical menu".into());
        }
        dirty = false;
        let keys = w.poll();
        if keys == u64::MAX {
            return Ok(Pick::Exit);
        }
        let mut keys = ui.buttons(keys);
        if keys == 0 {
            match w.touch(&mut page, None) {
                Some(Action::Back) => return Ok(Pick::Back),
                Some(Action::Activate(i)) if i < choices => return Ok(Pick::Row(i)),
                Some(Action::Focus(i)) if i < choices => {
                    page.selected = i;
                    dirty = true;
                }
                Some(Action::Buttons(k)) => keys = k,
                _ => continue,
            }
        }
        if keys & B != 0 {
            return Ok(Pick::Back);
        }
        if keys & A != 0 {
            return Ok(Pick::Row(page.selected));
        }
        if keys & (UP | DOWN) != 0 {
            page.selected =
                (page.selected + if keys & UP != 0 { choices - 1 } else { 1 }) % choices;
            dirty = true;
        }
    }
}

// Keep authentication, the app list and the NX probe off the applet thread.
fn connect(
    ui: &Console,
    w: &mut Window,
    target: Target,
    title: &str,
) -> Result<Option<(Applications, bool)>> {
    let mut page = Page::rows(
        "Combination Test",
        [title, "Checking the host and external NX route..."],
    );
    page.footer = "B  Stop".into();
    if !w.show(&page) {
        return Err("Display unavailable".into());
    }
    let cancel = Cancellation::default();
    let token = cancel.clone();
    let task = thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || -> Result<_> {
            let apps = target.open_apps(&token, false)?;
            let nx = apps.host.route() == artemis_host::Route::Direct
                && crate::nbx::matches_peer(apps.host.stream_address());
            Ok((apps, nx))
        })?;
    let start = Instant::now();
    loop {
        let keys = w.poll();
        if keys == u64::MAX {
            cancel.cancel();
            return Ok(None);
        }
        if ui.buttons(keys) & B != 0 || matches!(w.touch(&mut page, None), Some(Action::Back)) {
            cancel.cancel();
            return Err("Test stopped. Completed rows are saved in logs.".into());
        }
        if task.is_finished() {
            return task.join().map_err(|_| "Host worker failed")?.map(Some);
        }
        if start.elapsed() > Duration::from_secs(30) {
            cancel.cancel();
            return Err("Test host connection timed out".into());
        }
    }
}

pub(crate) fn run(
    ui: &mut Console,
    index: usize,
    w: &mut Window,
    logging: Option<&Logging>,
) -> Result<bool> {
    let lib = ui.library_mut();
    let target = lib.target(index)?;
    if !target.has_pin()? {
        return Err("Pair this host before running Combination Test".into());
    }
    let id = lib.hosts.list()[index].credential_id();
    let home = lib.home().to_owned();
    let encrypted = lib.settings.global.stream_encryption;
    let defaults = home.join("test-defaults");
    let default = defaults.join(format!("{id}.json"));
    match choose(
        ui,
        w,
        Page::rows(
            "Combination Test",
            [
                "Connect and choose an application",
                "Tests all four frame buffering switches, plus socket buffering on NX.",
                "16 or 32 streams. Each warms up for 5 seconds and measures for 30.",
                "Use a repeatable moving scene. The host app stays open.",
                "Results are saved to logs. B stops the test.",
            ],
        ),
        1,
    )? {
        Pick::Exit => return Ok(false),
        Pick::Back => return Ok(true),
        _ => (),
    }
    let Some((mut apps, nx)) = connect(ui, w, target.clone(), "Loading applications")? else {
        return Ok(false);
    };
    if apps.apps.is_empty() {
        return Err("No applications on this host".into());
    }
    let mut profile = ui.test_profile(index, &apps)?;
    if !matches!(profile.fps, 30 | 60) {
        return Err("Choose a 30 or 60 FPS profile for this test".into());
    }
    profile.set_pacing_preset(artemis_settings::PacingPreset::Smooth);
    profile.frames_queue_size = 3;
    profile.terminate_app_on_disconnect = false;
    let count = Case::count(nx);
    let mut selected = saved_default(&default, &apps.apps);
    let mut remember = false;
    let app = loop {
        if selected.is_none() {
            let page = Page::rows(
                "Choose test application",
                apps.apps.iter().map(|app| app.name.clone()),
            );
            selected = match choose(ui, w, page, apps.apps.len())? {
                Pick::Row(i) => Some(i),
                Pick::Back => return Ok(true),
                Pick::Exit => return Ok(false),
            };
        }
        let app = &apps.apps[selected.ok_or("Choose an app")?];
        let page = Page::rows(
            "Combination Test",
            [
                format!(
                    "Start {count} runs • {} min {} sec plus reconnects",
                    count as u32 * 35 / 60,
                    count as u32 * 35 % 60
                ),
                format!("Application   {}", app.name),
                format!(
                    "Save as test default   {}",
                    if remember { "Yes" } else { "No" }
                ),
                format!(
                    "{} FPS • Smooth pacing • Queue 3 • Temporary settings",
                    profile.fps
                ),
                if nx {
                    "External NX detected • Testing both socket modes"
                } else {
                    "No matching NX peer • Socket buffering off"
                }
                .into(),
                "B stops the test. Results are saved after each run.".into(),
            ],
        );
        match choose(ui, w, page, 3)? {
            Pick::Row(0) => break app.clone(),
            Pick::Row(1) => {
                selected = None;
                remember = false;
            }
            Pick::Row(_) => remember = !remember,
            Pick::Back => return Ok(true),
            Pick::Exit => return Ok(false),
        }
    };
    if app.id <= 0 || app.resolve_in(&apps.apps).is_none() {
        return Err("Choose an unambiguous application".into());
    }
    if apps.host.info().current_game != 0 && !apps.host.running_matches(&app) {
        return Err("Another app is running. Select it or close it first.".into());
    }
    if remember {
        fs::create_dir_all(&defaults)?;
        artemis_settings::replace_file(
            &default,
            &serde_json::to_vec(&(app.id, &app.name, &app.uuid))?,
        )?;
    }
    let logs = home.join("logs");
    fs::create_dir_all(&logs)?;
    let name = format!(
        "combinations-{}.csv",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis()
    );
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(logs.join(&name))?;
    writeln!(file, "{HEADER}")?;
    file.sync_all()?;
    let mut completed = 0;
    let mut failed = 0;
    for i in 0..count {
        let case = Case::at(i, nx);
        let mut run = Run::new(case, nx, &profile);
        let title = format!("Run {} / {count}    •    {} completed", i + 1, completed);
        if i != 0 {
            let fresh = connect(ui, w, target.clone(), &title);
            match fresh {
                Ok(Some((next, matched)))
                    if matched == nx
                        && app.resolve_in(&next.apps).is_some()
                        && (next.host.info().current_game == 0
                            || next.host.running_matches(&app))
                        && apps.host.stream_address() == next.host.stream_address() =>
                {
                    apps = next
                }
                other => {
                    let status = match &other {
                        Err(_) => "connection_failed",
                        Ok(None) => "exit",
                        _ => "target_changed",
                    };
                    run.write(&mut file, i + 1, status)?;
                    file.sync_all()?;
                    return match other {
                        Err(e) => Err(e),
                        Ok(None) => Ok(false),
                        _ => Err(
                            "Test stopped because the app, host route or NX status changed".into(),
                        ),
                    };
                }
            }
        }
        let tuning = case.tuning();
        let mut progress = Page::rows(
            "Combination Test",
            [
                title,
                format!("{} • 5 s warmup + 30 s measurement", app.name),
                format!(
                    "Jitter smoothing   {}     Spike protection   {}",
                    on(tuning.jitter_buffer),
                    on(tuning.spike_buffer)
                ),
                format!(
                    "Gradual release   {}     Preallocation   {}",
                    on(tuning.gradual_release),
                    on(tuning.preallocate_frames)
                ),
                format!("Adaptive socket buffer   {}", on(case.socket())),
            ],
        );
        progress.footer = "B  Stop".into();
        if !w.show(&progress) {
            return Err("Display unavailable".into());
        }
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(1) {
            let keys = w.poll();
            if keys == u64::MAX {
                return Ok(false);
            }
            if ui.buttons(keys) & B != 0 {
                return Ok(true);
            }
        }
        profile.adaptive_socket_buffer = case.socket();
        w.close();
        if !unsafe { artemis_console_ready() } {
            return Ok(false);
        }
        let result = media::play(
            ui,
            logging,
            &apps.host,
            &app,
            StreamPreferences::new(profile.clone()),
            encrypted,
            None,
            Some(&mut run),
        );
        let status = match &result {
            Ok(End::Measured) => {
                completed += 1;
                failed = 0;
                "complete"
            }
            Ok(End::Exit) => "exit",
            Ok(_) => "cancelled",
            Err(_) if run.matched.is_some_and(|m| m != nx) => "nx_changed",
            Err(_) => {
                failed += 1;
                "stream_failed"
            }
        };
        let saved = run
            .write(&mut file, i + 1, status)
            .and_then(|_| file.sync_all());
        if matches!(result, Ok(End::Exit)) || !unsafe { artemis_console_ready() } {
            return Ok(false);
        }
        *w = Window::open();
        saved?;
        if matches!(result, Ok(End::Refresh | End::Quit)) {
            break;
        }
        if status == "nx_changed" || failed >= 2 {
            result?;
        }
    }
    let summary = Page::rows(
        "Combination Test",
        [
            format!("{completed} of {count} runs completed"),
            format!("Saved to logs/{name}"),
            "Your stream settings are unchanged.".into(),
        ],
    );
    Ok(!matches!(choose(ui, w, summary, 1)?, Pick::Exit))
}
