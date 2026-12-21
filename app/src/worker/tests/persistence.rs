use super::*;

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
