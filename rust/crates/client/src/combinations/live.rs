use super::{
    pages::{self, info, value},
    saved_default, Run, Scope, HEADER,
};
use crate::{
    console::Console,
    control::Result,
    hosts::{Applications, Target},
    logging::Logging,
    media::{self, End},
    pair::Cancellation,
    switch::Window,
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

fn themed(ui: &Console, mut page: Page) -> Page {
    let base = ui.page();
    page.theme = base.theme;
    page.footer_swaps = base.footer_swaps;
    page
}

enum HostCheck {
    Ready(Applications, bool),
    Back,
    Exit,
}

enum Pick {
    Row(usize),
    Back,
    Exit,
}

fn choose(ui: &Console, w: &mut Window, page: Page) -> Result<Pick> {
    let mut page = themed(ui, page);
    let choices = page.rows.iter().take_while(|r| !r.disabled).count();
    if choices == 0 {
        return Err("No test actions available".into());
    }
    let mut dirty = true;
    loop {
        if dirty && !w.show(&page) {
            return Err("Combination Test needs the graphical menu".into());
        }
        w.limit(crate::nav_repeat::Room::enabled(&page));
        dirty = false;
        let keys = w.poll();
        if keys == u64::MAX {
            return Ok(Pick::Exit);
        }
        if w.resumed() {
            return Ok(Pick::Back);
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

type HostWorker = thread::JoinHandle<Result<(Applications, bool)>>;
static PENDING: std::sync::Mutex<Vec<HostWorker>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn finish_checks(deadline: Instant) -> bool {
    crate::nbx::finish_workers(&PENDING, deadline)
}

// Keep authentication, the app list and the NX probe off the applet thread.
fn connect(
    ui: &Console,
    w: &mut Window,
    target: Target,
    page: &mut Page,
    timeout: Duration,
) -> Result<HostCheck> {
    // A cancelled request may still be unwinding TLS. Keep its handle
    // until the next check rather than detaching a two-MiB stack.
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    crate::nbx::join_finished(&mut pending);
    if !pending.is_empty() {
        return Err("Previous host check is still closing. Try again shortly.".into());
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
            pending.push(task);
            return Ok(HostCheck::Exit);
        }
        if w.resumed()
            || ui.buttons(keys) & B != 0
            || matches!(w.touch(page, None), Some(Action::Back))
        {
            cancel.cancel();
            pending.push(task);
            return Ok(HostCheck::Back);
        }
        if task.is_finished() {
            return task
                .join()
                .map_err(|_| "Host worker failed")?
                .map(|(apps, nx)| HostCheck::Ready(apps, nx));
        }
        if start.elapsed() >= timeout {
            cancel.cancel();
            pending.push(task);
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
    let mut loading = themed(
        ui,
        Page::rows(
            "Combination Test",
            [
                info("Applications", "Loading..."),
                info("Network", "Checking NX route..."),
            ],
        ),
    );
    loading.footer = "B  Back".into();
    if !w.show(&loading) {
        return Err("Display unavailable".into());
    }
    let (mut apps, nx) =
        match connect(ui, w, target.clone(), &mut loading, Duration::from_secs(30))? {
            HostCheck::Ready(apps, nx) => (apps, nx),
            HostCheck::Back => return Ok(true),
            HostCheck::Exit => return Ok(false),
        };
    if apps.apps.is_empty() {
        return Err("No applications on this host".into());
    }
    let mut profile = ui.test_profile(index, &apps)?;
    if !matches!(profile.fps, 30 | 60) {
        return Err("Choose a 30 or 60 FPS profile for this test".into());
    }
    let mut scope = Scope::Distinct;
    profile.frames_queue_size = 3;
    profile.terminate_app_on_disconnect = false;

    let mut selected = saved_default(&default, &apps.apps);
    let mut remember = false;
    let mut focus = 0;
    let mut picking = selected.is_none();
    let app = loop {
        if picking {
            let mut page = Page::rows(
                "Combination Test  /  Application",
                apps.apps.iter().map(|app| {
                    value(
                        &app.name,
                        if apps.host.running_matches(app) {
                            "Running"
                        } else {
                            ""
                        },
                    )
                }),
            );
            page.selected = selected.unwrap_or(0);
            match choose(ui, w, page)? {
                Pick::Row(i) => {
                    selected = Some(i);
                    remember = false;
                }
                Pick::Back if selected.is_some() => (),
                Pick::Back => return Ok(true),
                Pick::Exit => return Ok(false),
            }
            picking = false;
        }
        let app = &apps.apps[selected.ok_or("Choose an app")?];
        let mut page = pages::setup(&app.name, nx, profile.fps, remember, scope);
        page.selected = focus;
        match choose(ui, w, page)? {
            Pick::Row(0) => break app.clone(),
            Pick::Row(1) => {
                focus = 1;
                picking = true;
            }
            Pick::Row(2) => {
                focus = 2;
                let options = [Scope::Distinct, Scope::Exhaustive]
                    .into_iter()
                    .chain(artemis_settings::PacingPreset::ALL.map(Scope::Only))
                    .collect::<Vec<_>>();
                let mut page = Page::rows(
                    "Combination Test  /  Frame pacing",
                    options
                        .iter()
                        .map(|o| value(o.label(), format!("{} runs", o.cases(nx).len()))),
                );
                page.selected = options.iter().position(|o| *o == scope).unwrap_or(0);
                match choose(ui, w, page)? {
                    Pick::Row(j) => scope = options[j],
                    Pick::Back => (),
                    Pick::Exit => return Ok(false),
                }
            }
            Pick::Row(_) => {
                focus = 3;
                remember = !remember;
            }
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
    drop(file);
    let append = |run: &mut Run, index, status: &str| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new().append(true).open(logs.join(&name))?;
        run.write(&mut file, index, status)?;
        file.sync_all()
    };
    let cases = scope.cases(nx);
    let count = cases.len() as u8;
    let mut completed = 0;
    let mut i = 0;
    let mut attempt = 1;
    while i < count {
        crate::nbx::reclaim_workers();
        let (preset, case) = cases[i as usize];
        profile.set_pacing_preset(preset);
        let mut run = Run::new(case, nx, &profile);
        run.attempt = attempt;
        let mut progress = themed(ui, pages::progress(i, count, &run, &app.name));
        if !w.show(&progress) {
            return Err("Display unavailable".into());
        }
        // Allow the previous host session to retire inside the ten-second budget.
        while (i > 0 || attempt > 1) && run.elapsed() < Duration::from_secs(4) {
            let keys = w.poll();
            if keys == u64::MAX {
                return Ok(false);
            }
            if w.resumed()
                || ui.buttons(keys) & B != 0
                || matches!(w.touch(&mut progress, None), Some(Action::Back))
            {
                return Ok(true);
            }
        }
        {
            let fresh = connect(
                ui,
                w,
                target.clone(),
                &mut progress,
                (super::WARMUP + super::MEASURE).saturating_sub(run.elapsed()),
            );
            match fresh {
                Ok(HostCheck::Ready(next, matched))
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
                        Ok(HostCheck::Exit) => "exit",
                        Ok(HostCheck::Back) => "cancelled",
                        _ => "target_changed",
                    };
                    if let Err(e) = &other {
                        run.record_error(e.as_ref());
                    }
                    append(&mut run, i + 1, status)?;
                    return match other {
                        Err(e) => Err(e),
                        Ok(HostCheck::Exit) => Ok(false),
                        Ok(HostCheck::Back) => Ok(true),
                        _ => Err(
                            "Test stopped because the app, host route or NX status changed".into(),
                        ),
                    };
                }
            }
        }
        run.phase = "setup";
        profile.adaptive_socket_buffer = case.socket();
        if !w.begin_video() {
            return Ok(false);
        }
        let startup = w.0.is_some().then(|| std::mem::take(w));
        let result = media::play(
            ui,
            logging,
            &apps.host,
            &app,
            StreamPreferences::new(profile.clone()),
            encrypted,
            None,
            startup,
            Some(&mut run),
            #[cfg(feature = "switch-display-sweep")]
            crate::controls::sweep::Launch::Normal,
        );
        if let Err(error) = &result {
            run.record_error(error.as_ref());
        }
        let status = match &result {
            Ok(End::Measured) => {
                completed += 1;
                run.phase = "finished";
                "complete"
            }
            Ok(End::Exit) => "exit",
            _ if crate::app_lifecycle::wake_pending() => "cancelled",
            Ok(_) => "cancelled",
            Err(_) if run.matched.is_some_and(|m| m != nx) => "nx_changed",
            Err(_) => "stream_failed",
        };
        let saved = append(&mut run, i + 1, status);
        if matches!(result, Ok(End::Exit)) {
            return Ok(false);
        }
        let Some(browser) = Window::after_video() else {
            return Ok(false);
        };
        *w = browser;
        saved?;
        if crate::app_lifecycle::wake_pending() || matches!(result, Ok(End::Refresh | End::Quit)) {
            break;
        }
        if status == "nx_changed" {
            result?;
        }
        if status == "stream_failed" {
            if run.failure == "IO OutOfMemory" {
                return Err(
                    "Out of memory. Results saved. Restart AriaNX before testing again.".into(),
                );
            }
            let prompt = Page::rows(
                format!("{}  /  Run {} failed", preset.label(), i + 1),
                [
                    value("Retry", ""),
                    value("Skip this run", ""),
                    value("Stop and keep results", ""),
                    info("Stage", run.phase.replace('_', " ")),
                    info("Error", &run.failure),
                    info("Log file", &name),
                ],
            );
            match choose(ui, w, prompt)? {
                Pick::Exit => return Ok(false),
                Pick::Row(0) => {
                    attempt += 1;
                    continue;
                }
                Pick::Row(1) => (),
                _ => break,
            }
        }
        i += 1;
        attempt = 1;
    }
    let summary = Page::rows(
        if i == count {
            "Combination Test  /  Finished"
        } else {
            "Combination Test  /  Stopped"
        },
        [
            value("Done", ""),
            info("Frame pacing", scope.label()),
            info("Completed", format!("{completed} of {count}")),
            info("Application", &app.name),
            info("Saved in logs", &name),
        ],
    );
    Ok(!matches!(choose(ui, w, summary)?, Pick::Exit))
}
