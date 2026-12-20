#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

slint::include_modules!();
mod controllers;
mod infrastructure;
mod media;
mod platform;
mod playback;
mod protocol;
mod runtime;
#[cfg(test)]
mod tests;
mod views;
mod worker;

use infrastructure::{errors, jobs, operation_dispatch, persistence, watcher};
use media::{artwork, lyric_render, lyrics, metadata};
#[cfg(windows)]
use platform::media_session;
use platform::{hotkey, render_mode};
use playback::{navigation, playback_clock, playback_flow};
use views::{models, presentation};

use protocol::Request;
use slint::{Timer, TimerMode};
use std::{path::PathBuf, rc::Rc, time::Duration};
use worker::AppWorker;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let result = run();
    #[cfg(all(windows, not(debug_assertions)))]
    if let Err(error) = &result {
        if !std::env::args().any(|arg| arg == "--media-smoke" || arg == "--register-shell") {
            rfd::MessageDialog::new()
                .set_title("Orca could not start")
                .set_description(errors::friendly(&error.to_string()))
                .set_level(rfd::MessageLevel::Error)
                .show();
        }
    }
    result
}

fn argument_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|pair| pair[0] == flag)
        .map(|pair| pair[1].as_str())
}

fn library_import_source(args: &[String], appdata: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(source) = argument_value(args, "--library-db") {
        return Some(PathBuf::from(source));
    }
    if argument_value(args, "--data-dir").is_none() {
        return appdata.map(|base| base.join("orca/orca.db"));
    }
    None
}

#[cfg(test)]
#[test]
fn explicit_profiles_import_only_an_explicit_library() {
    let appdata = PathBuf::from("test-appdata");
    assert_eq!(
        library_import_source(&[], Some(appdata.clone())),
        Some(appdata.join("orca/orca.db"))
    );
    let isolated = ["--data-dir", "test-profile"].map(str::to_owned);
    assert!(library_import_source(&isolated, Some(appdata.clone())).is_none());
    let explicit = ["--data-dir", "test-profile", "--library-db", "test.db"].map(str::to_owned);
    assert_eq!(
        library_import_source(&explicit, Some(appdata)),
        Some(PathBuf::from("test.db"))
    );
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    #[cfg(windows)]
    if args.iter().any(|arg| arg == "--register-shell") {
        return media_session::identity();
    }
    #[cfg(windows)]
    if let Err(error) = media_session::identity() {
        eprintln!("Windows app identity: {error}");
    }
    let media_smoke = args.iter().any(|arg| arg == "--media-smoke");
    let mode = render_mode::requested(&args)?;
    let renderer = render_mode::renderer(&mode, cfg!(feature = "gpu"))?;
    let selector = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name(renderer.into());
    let selector = if mode == render_mode::Mode::Gpu {
        selector.require_opengl()
    } else {
        selector
    };
    #[cfg(windows)]
    let frame_pacing = (mode == render_mode::Mode::Cpu).then(|| {
        platform::frame_pacing::FramePacing::new(
            !args.iter().any(|arg| arg == "--legacy-frame-pacing"),
        )
    });
    #[cfg(windows)]
    let selector = if let Some(pacing) = &frame_pacing {
        selector.with_winit_custom_application_handler(pacing.clone())
    } else {
        selector
    };
    selector.select()?;
    eprintln!("Orca renderer: {renderer}");
    let audio = !args.iter().any(|a| a == "--no-audio");
    // Lock before migration or opening the database; keep the guard alive
    // until the worker has joined and the final settings have been saved.
    let profile_lock;
    let directory = if let Some(path) = argument_value(&args, "--data-dir") {
        let directory = PathBuf::from(path);
        profile_lock = infrastructure::profile::lock_profile(&directory)?;
        directory
    } else if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        let base = PathBuf::from(base);
        profile_lock = infrastructure::profile::lock_profile(&base.join("Orca"))?;
        let legacy = base.join("OrcaSlintTauri");
        let _legacy_lock = legacy
            .exists()
            .then(|| infrastructure::profile::lock_profile(&legacy))
            .transpose()?;
        orca_services::migrate_profile_directory(&base)?
    } else if let Some(base) = std::env::var_os("XDG_DATA_HOME") {
        let directory = PathBuf::from(base).join("orca-slint");
        profile_lock = infrastructure::profile::lock_profile(&directory)?;
        directory
    } else {
        let directory = PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
            .join(".local/share/orca-slint");
        profile_lock = infrastructure::profile::lock_profile(&directory)?;
        directory
    };
    std::fs::create_dir_all(&directory)?;
    // An explicit profile is isolated unless a legacy database is also requested.
    if !media_smoke && !directory.join("orca.db").exists() {
        let source = library_import_source(&args, std::env::var_os("APPDATA").map(PathBuf::from));
        if let Some(source) = source.filter(|path| path.is_file()) {
            orca_services::import_library(&source, &directory)?;
        }
    }
    let saved =
        persistence::read_json(&directory.join("slint-settings.json")).unwrap_or_else(|| {
            crate::protocol::Settings {
                full_player_background: "dimmed-artwork".into(),
                ..Default::default()
            }
        });
    let worker = Rc::new(AppWorker::start(directory.clone(), audio));
    let desktop = platform::desktop::Desktop::new(
        worker.clone(),
        saved,
        mode == render_mode::Mode::Cpu,
        #[cfg(windows)]
        frame_pacing,
    );
    let phantom_hotkey = desktop.register_hotkey();
    desktop.open()?;
    if let Some(scan) = argument_value(&args, "--scan") {
        let _ = worker.tx.send(Request::Folder(scan.to_owned()));
    }
    #[cfg(windows)]
    let media_session = if audio {
        let weak = Rc::downgrade(&desktop);
        match media_session::Session::new(worker.tx.clone(), move || {
            weak.upgrade().map(|desktop| desktop.media_state())
        }) {
            Ok(controls) => {
                if media_smoke {
                    if let Err(error) = controls.diagnose() {
                        eprintln!("Windows media controls diagnostic: {error}");
                    }
                }
                Some(controls)
            }
            Err(error) => {
                eprintln!("Windows media controls: {error}");
                None
            }
        }
    } else {
        None
    };
    let smoke_timer = Timer::default();
    if media_smoke {
        smoke_timer.start(TimerMode::SingleShot, Duration::from_secs(3), || {
            let _ = slint::quit_event_loop();
        });
    }
    slint::run_event_loop_until_quit()?;
    #[cfg(windows)]
    drop(media_session);
    drop(phantom_hotkey);
    let final_settings = desktop.final_settings();
    drop(desktop);
    drop(worker);
    persistence::write_json(&directory.join("slint-settings.json"), &final_settings)?;
    drop(profile_lock);
    Ok(())
}
