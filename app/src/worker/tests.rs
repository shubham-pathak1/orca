mod playback;
use super::*;
use crate::persistence::{read_json, write_json};
use orca_services::types::Snapshot;

#[test]
fn folder_review_defers_first_scan_and_persists_rules_before_registration() {
    let directory = std::env::temp_dir().join(format!(
        "orca-folder-review-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let root = directory.join("music");
    let child = root.join("skip");
    fs::create_dir_all(&child).unwrap();
    let service = AppWorker::start(directory.clone(), false);
    let root = root.canonicalize().unwrap().to_string_lossy().into_owned();
    let child = child.canonicalize().unwrap().to_string_lossy().into_owned();
    service
        .tx
        .send(Request::FolderPreview {
            root: root.clone(),
            current: root.clone(),
            adding: true,
            revision: 1,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            Instant::now() < deadline,
            "folder preview was not delivered"
        );
        match service.rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Event::FolderChildren {
                nodes,
                adding: true,
                ..
            }) => {
                assert_eq!(nodes.len(), 1);
                assert!(nodes[0].included);
                break;
            }
            Ok(Event::Statistics(stats)) => {
                assert!(stats.roots.is_empty(), "preview must not register a root")
            }
            _ => {}
        }
    }
    service
        .tx
        .send(Request::AddFolder(
            root.clone(),
            vec![(child.clone(), "exclude".into())],
        ))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "folder was not registered");
        if let Ok(Event::Statistics(stats)) = service.rx.recv_timeout(Duration::from_millis(100)) {
            if stats.roots.contains(&root) {
                break;
            }
        }
    }
    service
        .tx
        .send(Request::FolderPreview {
            root: root.clone(),
            current: root,
            adding: false,
            revision: 2,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            Instant::now() < deadline,
            "saved folder rules were not returned"
        );
        if let Ok(Event::FolderChildren {
            nodes,
            adding: false,
            ..
        }) = service.rx.recv_timeout(Duration::from_millis(100))
        {
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].path, child);
            assert_eq!(nodes[0].explicit, "exclude");
            assert!(!nodes[0].included);
            break;
        }
    }
    drop(service);
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn metadata_failure_keeps_its_editor_generation_and_never_reports_success() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../target/slint/metadata-failure-{}",
        std::process::id()
    ));
    let service = AppWorker::start(directory, false);
    service
        .tx
        .send(Request::Metadata(crate::protocol::MetadataRequest::Load {
            path: "absent.flac".into(),
            fetch_cover: false,
            generation: 42,
        }))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        assert!(
            Instant::now() < deadline,
            "metadata failure must be delivered promptly"
        );
        match service.rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Event::MetadataFailed(at, error)) => {
                assert_eq!(at, 42);
                assert!(!error.is_empty());
                break;
            }
            Ok(Event::Metadata(..) | Event::MetadataSaved(..)) => {
                panic!("failed load cannot complete successfully")
            }
            _ => {}
        }
    }
}
#[test]
fn failed_operation_is_reported_as_failure_without_success_event() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../target/slint/operation-failure-test-{}",
        std::process::id()
    ));
    fs::create_dir_all(&directory).unwrap();
    let service = AppWorker::start(directory, false);
    let request=OperationRequest::from_value(serde_json::json!({"action":"collection-edit","kind":"albums","key":"Missing","name":"Changed"})).unwrap();
    service
        .tx
        .send(Request::Operation(request.clone()))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        assert!(
            Instant::now() < deadline,
            "operation should report a failure promptly"
        );
        match service.rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Event::OperationFailed(actual, error)) if actual == request => {
                assert!(error.to_string().contains("no longer exists"));
                break;
            }
            Ok(Event::Operation(actual, _)) if actual == request => {
                panic!("failure must not become a successful empty response")
            }
            _ => {}
        }
    }
    drop(service);
}
#[test]
fn newest_analysis_request_replaces_pending_older_requests() {
    let (jobs, receiver) = latest_channel();
    jobs.submit((1, "first"));
    jobs.submit((2, "second"));
    jobs.submit((3, "latest"));
    assert_eq!(
        receiver.receive(&AtomicBool::new(false)),
        Some((3, "latest"))
    );
    assert!(receiver.try_receive().is_none());
}

#[test]
fn reenabled_automatic_artwork_keeps_previous_generation_cancelled() {
    let control = state::AutomaticArtworkControl::default();
    let stop = AtomicBool::new(false);
    control.set_enabled(true, &stop);
    let first = control.current().unwrap();
    control.set_enabled(false, &stop);
    control.set_enabled(true, &stop);
    let second = control.current().unwrap();
    assert!(first.load(Ordering::Acquire));
    assert!(!second.load(Ordering::Acquire));
    assert!(!Arc::ptr_eq(&first, &second));
    stop.store(true, Ordering::Release);
    control.set_enabled(true, &stop);
    assert!(second.load(Ordering::Acquire));
    assert!(control.current().is_none());
}
#[test]
fn watched_library_reconciles_offline_deletions_live_restores_and_source_removal() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../target/slint/watch-service-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let root = directory.join("music");
    fs::create_dir_all(&root).unwrap();
    let song = root.join("song.wav");
    let samples = vec![0u8; 1600];
    let mut wave = Vec::new();
    wave.extend_from_slice(b"RIFF");
    wave.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
    wave.extend_from_slice(b"WAVEfmt ");
    wave.extend_from_slice(&16u32.to_le_bytes());
    wave.extend_from_slice(&1u16.to_le_bytes());
    wave.extend_from_slice(&1u16.to_le_bytes());
    wave.extend_from_slice(&8000u32.to_le_bytes());
    wave.extend_from_slice(&16000u32.to_le_bytes());
    wave.extend_from_slice(&2u16.to_le_bytes());
    wave.extend_from_slice(&16u16.to_le_bytes());
    wave.extend_from_slice(b"data");
    wave.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    wave.extend_from_slice(&samples);
    fs::write(&song, &wave).unwrap();
    {
        let mut backend = orca_services::new_backend(directory.to_str().unwrap(), false).unwrap();
        backend.start_scan(root.to_str().unwrap()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(6);
        while backend.snapshot().unwrap().scanning {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(backend.statistics().unwrap().songs, 1);
        backend.shutdown();
    }
    fs::remove_file(&song).unwrap();
    let service = AppWorker::start(directory.clone(), false);
    fn wait(service: &AppWorker, wanted: u64) {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            assert!(
                Instant::now() < deadline,
                "library did not reconcile to {wanted}"
            );
            match service.rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Event::Statistics(stats)) if stats.songs as u64 == wanted => return,
                Ok(Event::Error(error)) => panic!("{error}"),
                _ => {}
            }
        }
    }
    wait(&service, 0);
    fs::write(&song, &wave).unwrap();
    wait(&service, 1);
    fs::remove_file(&song).unwrap();
    wait(&service, 0);
    fs::write(&song, &wave).unwrap();
    wait(&service, 1);
    let backend = orca_services::new_backend(directory.to_str().unwrap(), false).unwrap();
    let root = backend.statistics().unwrap().roots.remove(0);
    drop(backend);
    service
        .tx
        .send(Request::Operation(OperationRequest::RemoveSource {
            key: root,
        }))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        assert!(Instant::now() < deadline);
        match service.rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Event::Operation(request, _)) if request.removes_source() => {
                service.tx.send(Request::SourceChanged).unwrap();
                break;
            }
            Ok(Event::Error(error)) => panic!("{error}"),
            _ => {}
        }
    }
    wait(&service, 0);
    drop(service);
    let backend = orca_services::new_backend(directory.to_str().unwrap(), false).unwrap();
    assert!(backend.statistics().unwrap().roots.is_empty());
    assert_eq!(backend.statistics().unwrap().songs, 0);
    drop(backend);
    fs::remove_file(&song).unwrap();
    fs::remove_dir(directory.join("music")).unwrap();
}

#[test]
fn collection_page_and_header_are_delivered_without_playback() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../target/slint/header-service-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&directory).unwrap();
    let backend = new_backend(directory.to_str().unwrap(), false).unwrap();
    backend
        .playlist_action("create", 0, 0, "Header fixture")
        .unwrap();
    let group = backend
        .groups("playlists", "")
        .unwrap()
        .into_iter()
        .find(|group| group.title == "Header fixture")
        .unwrap();
    let cover = directory.join("cover.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([120, 160, 200, 255]))
        .save(&cover)
        .unwrap();
    backend.operation(&serde_json::json!({"action":"collection-edit","kind":"playlists","key":group.key,"cover":cover}).to_string()).unwrap();
    drop(backend);
    let service = AppWorker::start(directory.clone(), false);
    service.latest_query.store(1, Ordering::Relaxed);
    service
        .tx
        .send(Request::Browse(
            1,
            Query {
                kind: "playlists".into(),
                key: group.key.clone(),
                ..Default::default()
            },
            "playlists".into(),
        ))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut header = false;
    let mut page = false;
    loop {
        assert!(Instant::now() < deadline, "collection data did not arrive");
        match service.rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Event::CatalogDetail(
                1,
                OperationRequest::GroupDetail(_),
                OperationResult::Detail(result),
            )) => {
                assert_eq!(result.title, "Header fixture");
                assert_eq!(result.count, 0);
                assert!(!result.artwork.as_deref().unwrap().is_empty());
                assert!(!result.backdrop.as_deref().unwrap().is_empty());
                header = true;
            }
            Ok(Event::Page(1, 0, 0, _)) => {
                page = true;
            }
            Ok(Event::Error(error)) => panic!("{error}"),
            _ => {}
        }
        if header && page {
            break;
        }
    }
    let started = Instant::now();
    drop(service);
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "local read must not interfere with shutdown"
    );
}

#[test]
fn no_audio_service_queries_and_shuts_down_without_audio_device_access() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../target/slint/service-test-{}",
        std::process::id()
    ));
    fs::create_dir_all(&directory).unwrap();
    let service = AppWorker::start(directory.clone(), false);
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        assert!(Instant::now() < deadline, "service did not initialize");
        match service.rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Event::Ready) => break,
            Ok(Event::Error(error)) => panic!("{error}"),
            _ => {}
        }
    }
    service.latest_query.store(1, Ordering::Relaxed);
    service
        .tx
        .send(Request::Browse(1, Query::default(), "songs".into()))
        .unwrap();
    loop {
        assert!(
            Instant::now() < deadline,
            "empty library query did not finish"
        );
        match service.rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Event::Page(1, 0, 0, rows)) => {
                assert!(rows.is_empty());
                break;
            }
            Ok(Event::Error(error)) => panic!("{error}"),
            _ => {}
        }
    }
    // The picker result carries its original target so a subsequently opened
    // editor cannot accidentally adopt this song's artwork or lyrics.
    fs::write(
        directory.join("selected.lrc"),
        "\u{feff}[00:01.00]Selected lyrics",
    )
    .unwrap();
    service
        .tx
        .send(Request::Metadata(
            crate::protocol::MetadataRequest::SelectAsset {
                kind: crate::protocol::MetadataAssetKind::Lyrics,
                target: "first.flac".into(),
                file: directory.join("selected.lrc").to_string_lossy().into(),
                generation: 1,
                revision: 3,
            },
        ))
        .unwrap();
    loop {
        assert!(
            Instant::now() < deadline,
            "selected lyrics were not delivered"
        );
        match service.rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Event::MetadataAsset {
                kind,
                target,
                generation,
                revision,
                result,
            }) => {
                assert_eq!(kind, crate::protocol::MetadataAssetKind::Lyrics);
                assert_eq!(generation, 1);
                assert_eq!(revision, 3);
                assert_eq!(target, "first.flac");
                assert_eq!(result.unwrap(), "[00:01.00]Selected lyrics");
                break;
            }
            Ok(Event::Error(error)) => panic!("{error}"),
            _ => {}
        }
    }
    let first = directory.join("first-folder");
    let second = directory.join("second-folder");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    service
        .tx
        .send(Request::Folder(first.to_string_lossy().into()))
        .unwrap();
    service
        .tx
        .send(Request::Folder(second.to_string_lossy().into()))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        assert!(
            Instant::now() < deadline,
            "queued folder scans did not both complete"
        );
        match service.rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Event::Statistics(stats))
                if stats
                    .roots
                    .iter()
                    .any(|root| root.ends_with("first-folder"))
                    && stats
                        .roots
                        .iter()
                        .any(|root| root.ends_with("second-folder")) =>
            {
                break
            }
            Ok(Event::Error(error)) => panic!("{error}"),
            _ => {}
        }
    }
    let shutdown = Instant::now();
    drop(service);
    assert!(
        shutdown.elapsed() < Duration::from_secs(2),
        "idle workers failed to stop promptly"
    );
    assert!(
        !directory.join("slint-session.json").exists(),
        "no-audio validation must not write playback state"
    );
}
#[test]
fn catalog_letters_find_collection_titles_in_display_order() {
    let groups: Vec<_> = ["Zulu", "Alpha", "beta", "Delta"]
        .into_iter()
        .map(|title| Group {
            year: None,
            title: title.into(),
            ..Default::default()
        })
        .collect();
    assert_eq!(catalog_letter_index(&groups, "B"), 2);
    assert_eq!(catalog_letter_index(&groups, "C"), 3);
    assert_eq!(catalog_letter_index(&groups, "#"), 0);
    assert_eq!(catalog_letter_index(&[], "A"), 0);
}
#[test]
fn older_settings_keep_visual_defaults_and_minimal_options_round_trip() {
    let old: Settings =
        serde_json::from_str(r#"{"grid":false,"font_family":"Custom","animated_lyrics":true}"#)
            .unwrap();
    assert!(old.browse_artwork && old.compact_artwork && old.full_artwork);
    assert!(!old.light_theme);
    assert!(old.show_liked_songs);
    assert!(!old.auto_hide_player_controls);
    assert!(!old
        .sidebar_pages
        .iter()
        .any(|page| matches!(page.as_str(), "composers" | "years")));
    assert_eq!(old.font_family, "Custom");
    let mut minimal = old;
    minimal.browse_artwork = false;
    minimal.compact_artwork = false;
    minimal.full_artwork = false;
    minimal.blurred_background = false;
    minimal.light_theme = true;
    minimal.show_liked_songs = false;
    minimal.sidebar_pages = vec!["years".into()];
    minimal.auto_hide_player_controls = true;
    minimal.full_player_background = "image".into();
    let restored: Settings =
        serde_json::from_str(&serde_json::to_string(&minimal).unwrap()).unwrap();
    assert!(
        !restored.browse_artwork
            && !restored.compact_artwork
            && !restored.full_artwork
            && !restored.blurred_background
    );
    assert_eq!(restored.font_family, "Custom");
    assert!(restored.light_theme);
    assert!(!restored.show_liked_songs);
    assert!(restored.auto_hide_player_controls);
    assert_eq!(restored.sidebar_pages, vec!["years".to_owned()]);
    assert_eq!(restored.full_player_background, "image");
    assert!(serde_json::to_value(&restored)
        .unwrap()
        .get("animated_lyrics")
        .is_none());
}
#[test]
fn settings_updates_replace_existing_file() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/slint/settings-test");
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("settings.json");
    write_json(&path, &Settings::default()).unwrap();
    let settings = Settings {
        grid: false,
        ..Default::default()
    };
    write_json(&path, &settings).unwrap();
    assert!(!read_json::<Settings>(&path).unwrap().grid);
}

#[test]
fn last_settings_survive_immediate_shutdown_and_restart_without_audio() {
    let directory = std::env::temp_dir().join(format!(
        "orca-settings-restart-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let expected = Settings {
        light_theme: true,
        browse_artwork: false,
        compact_artwork: false,
        full_artwork: false,
        grid: false,
        folder_grid: false,
        sort: "duration-desc".into(),
        scale: 1.1,
        quality_info: false,
        lyrics_left_aligned: true,
        soft_lyric_sweep: true,
        blur_unfocused_lyrics: true,
        lyrics_blur_strength: 75,
        romanization_mode: orca_services::types::RomanizationMode::Selected,
        romanization_languages: vec!["ja".into(), "ko".into()],
        show_tooltips: false,
        show_liked_songs: false,
        dynamic_accent: false,
        blurred_background: false,
        full_player_background: "color".into(),
        auto_hide_player_controls: true,
        sidebar_pages: vec!["songs".into(), "years".into()],
        gapless: false,
        replaygain: true,
        equalizer: orca_services::types::EqualizerSettings {
            enabled: true,
            gains: [1.0, 2.0, 0.0, -2.0, 3.0],
            preamp: -3.0,
        },
        auto_artwork: true,
        icon_sidebar: false,
        seek_style: "classic".into(),
        font_family: String::new(),
        font_path: String::new(),
        output: orca_services::types::OutputPreference {
            device_id: "saved-device".into(),
            exclusive: true,
            unprocessed: true,
        },
    };
    let service = AppWorker::start(directory.clone(), false);
    service
        .tx
        .send(Request::Settings(Settings::default()))
        .unwrap();
    service
        .tx
        .send(Request::Settings(expected.clone()))
        .unwrap();
    drop(service);
    let path = directory.join("slint-settings.json");
    let saved: Settings = read_json(&path).unwrap();
    assert_eq!(
        serde_json::to_value(&saved).unwrap(),
        serde_json::to_value(&expected).unwrap()
    );
    let restarted = AppWorker::start(directory.clone(), false);
    drop(restarted);
    let restored: Settings = read_json(&path).unwrap();
    assert_eq!(
        serde_json::to_value(&restored).unwrap(),
        serde_json::to_value(&expected).unwrap()
    );
}

#[test]
fn newest_romanization_language_selection_replaces_pending_work() {
    use orca_services::types::{RomanizationMode, RomanizationPolicy};
    let (mut service, _, _) = AppWorker::test_channels();
    let (jobs, receiver) = latest_channel();
    service.romanization_jobs = jobs;
    service.romanize(
        vec!["first".into()],
        RomanizationPolicy {
            mode: RomanizationMode::Selected,
            languages: vec!["ja".into()],
        },
    );
    let first = service.romanization_generation.load(Ordering::Relaxed);
    service.romanize(
        vec!["latest".into()],
        RomanizationPolicy {
            mode: RomanizationMode::Selected,
            languages: vec!["ko".into()],
        },
    );
    let (generation, lines, policy) = receiver.try_receive().unwrap();
    assert!(generation > first);
    assert_eq!(lines, ["latest"]);
    assert_eq!(policy.languages, ["ko"]);
    service.romanize(Vec::new(), RomanizationPolicy::default());
    assert!(service.romanization_generation.load(Ordering::Relaxed) > generation);
}

#[test]
fn page_bursts_are_bounded_and_playback_commands_keep_their_order() {
    let (tx, rx) = mpsc::channel();
    for offset in 1..=100 {
        tx.send(Request::Page(7, offset * 128)).unwrap();
    }
    tx.send(Request::Command(PlayerAction::Next)).unwrap();
    let first = super::catalog::page_batch((7, 0), &rx);
    assert!(first.deferred.is_none());
    assert_eq!(
        first.pages.iter().copied().collect::<Vec<_>>(),
        [(7, 62 * 128), (7, 63 * 128)]
    );
    assert_eq!(first.skipped.get(&7).unwrap().len(), 62);
    let Request::Page(at, offset) = rx.try_recv().unwrap() else {
        panic!("unprocessed pages must remain queued")
    };
    let next = super::catalog::page_batch((at, offset), &rx);
    assert!(matches!(
        next.deferred,
        Some(Request::Command(PlayerAction::Next))
    ));
    assert!(
        next.pages.is_empty(),
        "playback commands must preempt pending page reads"
    );
    assert_eq!(next.skipped.get(&7).unwrap().len(), 37);
    assert!(rx.try_recv().is_err());
}
#[test]
fn startup_failure_preserves_its_diagnostic_and_shuts_down_without_audio() {
    let file = std::env::temp_dir().join(format!(
        "orca-invalid-profile-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::write(&file, b"not a profile directory").unwrap();
    let worker = AppWorker::start(file.clone(), false);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        assert!(
            Instant::now() < deadline,
            "startup failure was not reported"
        );
        if let Ok(Event::Error(error)) = worker.rx.recv_timeout(Duration::from_millis(100)) {
            assert!(error.starts_with("Cannot open the library database: "));
            assert!(error.len() > "Cannot open the library database: ".len());
            break;
        }
    }
    drop(worker);
    fs::remove_file(file).unwrap();
}

#[test]
fn disabled_bulk_artwork_requests_do_not_start_or_persist_a_job() {
    use orca_services::operation_types::ArtworkBulkAction;
    let directory = std::env::temp_dir().join(format!(
        "orca-disabled-bulk-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let worker = AppWorker::start(directory.clone(), false);
    for action in [ArtworkBulkAction::Start, ArtworkBulkAction::Resume] {
        let request = OperationRequest::ArtworkBulk(action);
        worker.tx.send(Request::Operation(request.clone())).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            assert!(
                Instant::now() < deadline,
                "disabled bulk request was not rejected"
            );
            match worker.rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Event::OperationFailed(actual, error)) if actual == request => {
                    assert!(error.to_string().contains("disabled"));
                    break;
                }
                Ok(Event::Operation(actual, _)) if actual == request => {
                    panic!("disabled bulk request must not start a job")
                }
                _ => {}
            }
        }
    }
    drop(worker);
    let backend = orca_services::new_backend(&directory.to_string_lossy(), false).unwrap();
    assert!(!backend.artwork_bulk_progress().unwrap().started);
    drop(backend);
    fs::remove_dir_all(directory).unwrap();
}
