use super::*;

#[cfg(windows)]
#[test]
#[ignore = "reserves the default Windows endpoint and plays generated silent tracks"]
fn library_advances_through_32_bit_output_with_shuffle_on_and_off() {
    verify_library_output_handoff(1);
}

#[cfg(windows)]
#[test]
#[ignore = "reserves the default Windows endpoint and plays generated silent tracks"]
fn library_advances_to_float_wav_rejected_by_the_integer_decoder() {
    verify_library_output_handoff(3);
}

#[cfg(windows)]
fn verify_library_output_handoff(wide_encoding: u16) {
    use orca_services::types::{OutputPreference, Query};

    let directory = std::env::temp_dir().join(format!(
        "orca-library-output-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let music = directory.join("music");
    fs::create_dir_all(&music).unwrap();
    let result = std::panic::catch_unwind(|| {
        for (name, rate, bits, encoding) in [
            ("01-int16.wav", 44100u32, 16u16, 1u16),
            ("02-wide.wav", 44100, 32, wide_encoding),
        ] {
            let frame_bytes = bits / 8 * 2;
            let data_len = rate * u32::from(frame_bytes) * 2;
            let mut wav = Vec::new();
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36 + data_len).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt \x10\0\0\0");
            wav.extend_from_slice(&encoding.to_le_bytes());
            wav.extend_from_slice(&2u16.to_le_bytes());
            wav.extend_from_slice(&rate.to_le_bytes());
            wav.extend_from_slice(&(rate * u32::from(frame_bytes)).to_le_bytes());
            wav.extend_from_slice(&frame_bytes.to_le_bytes());
            wav.extend_from_slice(&bits.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&data_len.to_le_bytes());
            wav.resize(data_len as usize + 44, 0);
            fs::write(music.join(name), wav).unwrap();
        }
        let query = Query {
            sort: "title".into(),
            ..Default::default()
        };
        let first = {
            let mut backend =
                orca_services::new_backend(directory.to_str().unwrap(), false).unwrap();
            backend.start_scan(music.to_str().unwrap()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while backend.snapshot().unwrap().scanning {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(20));
            }
            let paths = backend.context_paths_limited(&query, 2).unwrap();
            assert_eq!(paths.len(), 2);
            assert!(paths[0].ends_with("01-int16.wav"));
            paths[0].clone()
        };
        let send = |worker: &AppWorker, request| worker.tx.send(request).unwrap();
        let wait = |worker: &AppWorker, name: &str, file: &str| {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                assert!(Instant::now() < deadline, "timed out waiting for {name}");
                match worker.rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(Event::Playback(snapshot))
                        if snapshot.path.ends_with(file) && snapshot.playing =>
                    {
                        return snapshot;
                    }
                    Ok(Event::Error(error)) => panic!("{name}: {error}"),
                    _ => {}
                }
            }
        };
        let worker = AppWorker::start(directory.clone(), true);
        send(&worker, Request::SuspendWindow);
        send(&worker, Request::Volume(0.0));
        let mut shuffle_enabled = false;
        for (shuffle, gapless) in [(false, false), (false, true), (true, false), (true, true)] {
            send(
                &worker,
                Request::Settings(Settings {
                    gapless,
                    output: OutputPreference {
                        exclusive: true,
                        unprocessed: true,
                        ..Default::default()
                    },
                    ..Default::default()
                }),
            );
            if shuffle != shuffle_enabled {
                send(
                    &worker,
                    Request::Command(crate::protocol::PlayerAction::Shuffle),
                );
                shuffle_enabled = shuffle;
            }
            send(&worker, Request::Play(first.clone(), false, query.clone()));
            let ordinary = wait(&worker, "16-bit fixture starts", "01-int16.wav");
            assert!(ordinary.output.unprocessed);
            let wide = wait(
                &worker,
                &format!("32-bit successor starts, shuffle={shuffle}, gapless={gapless}"),
                "02-wide.wav",
            );
            assert!(wide.output.error.is_empty());
            if wide.output.unprocessed {
                assert_eq!(wide_encoding, 1);
                assert_eq!(wide.output.sample_format, "32-bit Int");
            } else {
                assert!(!wide.output.exclusive);
                assert!(wide.output.notice.contains("Shared output for this track"));
            }
        }
    });
    let _ = fs::remove_dir_all(directory);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn audio_errors_report_once_per_attempt_and_reappear_after_recovery() {
    let mut reporter = PlaybackErrors::default();
    let mut snapshot = Snapshot {
        playback_error: "playback:play:bad file".into(),
        playback_error_revision: 1,
        output: orca_services::types::OutputStatus {
            error: "no device".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(reporter.collect(&snapshot).len(), 2);
    assert!(reporter.collect(&snapshot).is_empty());
    snapshot.playback_error_revision = 2;
    assert_eq!(reporter.collect(&snapshot), ["playback:play:bad file"]);
    snapshot.playback_error.clear();
    snapshot.output.error.clear();
    assert!(reporter.collect(&snapshot).is_empty());
    snapshot.output.error = "no device".into();
    assert_eq!(reporter.collect(&snapshot), ["output:no device"]);
    snapshot.output.error.clear();
    reporter.collect(&snapshot);
    snapshot.playback_error = "output:no device".into();
    snapshot.playback_error_revision += 1;
    snapshot.output.error = "no device".into();
    assert_eq!(reporter.collect(&snapshot), ["output:no device"]);
}
#[test]
fn repeated_output_error_reanchors_navigation_to_the_playing_track() {
    let mut playback = state::PlaybackState::default();
    playback
        .navigation
        .compact_context(vec![1, 2, 3], Query::default(), 2, "current");
    for revision in 1..=2 {
        playback.requested = "rejected".into();
        playback.navigation.record("rejected");
        playback.navigation.mark_id(3, false);
        let mut snapshot = Snapshot {
            path: "current".into(),
            playback_error_revision: revision,
            playback_error: "playback:play:unsupported-source-format: 32-bit PCM".into(),
            ..Default::default()
        };
        snapshot.output.error = "unsupported-source-format: 32-bit PCM".into();
        assert_eq!(
            playback
                .collect_errors(&snapshot, |path| (path == "current").then_some(2))
                .len(),
            if revision == 1 { 2 } else { 1 },
        );
        assert!(playback.requested.is_empty());
        assert_eq!(playback.navigation.order_cursor, Some(1));
        assert_eq!(playback.navigation.cursor, Some(0));
    }
}

#[test]
fn latest_sorted_catalog_expands_filtered_playback_after_a_superseded_clear() {
    let directory = std::env::temp_dir().join(format!(
        "orca-search-clear-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&directory).unwrap();
    let backend = new_backend(&directory.to_string_lossy(), false).unwrap();
    let mut playback = state::PlaybackState::default();
    let filtered = Query {
        search: "mind".into(),
        ..Default::default()
    };
    playback
        .navigation
        .compact_context(vec![1], filtered.clone(), 1, "current");
    let mut catalog = state::CatalogState {
        query: Query::default(),
        generation: 2,
        ids: vec![1, 2],
        ..Default::default()
    };
    assert!(!playback
        .expand_cleared_search(&backend, false, &catalog, 3)
        .unwrap());
    assert_eq!(playback.navigation.context_query, Some(filtered));

    catalog.generation = 3;
    catalog.query.sort = "title".into();
    catalog.ids = vec![2, 1];
    assert!(playback
        .expand_cleared_search(&backend, false, &catalog, 3)
        .unwrap());
    assert_eq!(playback.navigation.context_query, Some(catalog.query));
    assert_eq!(playback.navigation.order_ids.as_ref(), &[2, 1]);
    assert_eq!(playback.navigation.order_cursor, Some(1));
}

#[test]
fn rejected_play_preserves_context_history_and_pending_target() {
    let mut navigation = Navigation::default();
    navigation.context(vec!["a".into(), "b".into()], "a");
    navigation.manual.push("missing".into());
    let original = serde_json::to_value(&navigation).unwrap();
    let mut requested = "a".to_string();
    let mut planned = navigation.clone();
    let target = planned.next("a", false, false).unwrap();
    assert!(
        submit_play(&mut navigation, &mut requested, planned, target, |_| Err(
            "Audio file no longer exists".into()
        ))
        .is_err()
    );
    assert_eq!(serde_json::to_value(&navigation).unwrap(), original);
    assert_eq!(requested, "a");
    let planned = navigation.clone();
    submit_play(&mut navigation, &mut requested, planned, "b".into(), |_| {
        Ok(())
    })
    .unwrap();
    assert_eq!(requested, "b");
    assert_eq!(navigation.history.last().map(String::as_str), Some("b"));
}

#[test]
fn session_checkpoint_pairs_the_audible_track_with_its_queue() {
    let mut playback = state::PlaybackState {
        path: "first".into(),
        observed_position: 500,
        track_generation: 3,
        ..Default::default()
    };
    playback
        .navigation
        .context(vec!["first".into(), "old next".into()], "first");
    let mut plan = Navigation::default();
    plan.context(vec!["second".into(), "new next".into()], "second");
    playback
        .submit_play(plan, "second".into(), |_, _| Ok(()))
        .unwrap();
    let mut snapshot = Snapshot {
        path: "first".into(),
        position_ms: 650,
        track_generation: 3,
        ..Default::default()
    };
    let (path, position, navigation) = playback.session_checkpoint(&snapshot, None);
    assert_eq!((path, position), ("first", 650));
    assert_eq!(navigation.order, ["first", "old next"]);
    snapshot.path = "second".into();
    snapshot.track_request_id = playback.request_id;
    snapshot.position_ms = 30;
    snapshot.track_generation = 4;
    let (path, position, navigation) = playback.session_checkpoint(&snapshot, None);
    assert_eq!((path, position), ("second", 30));
    assert_eq!(navigation.order, ["second", "new next"]);
}

#[test]
fn an_older_failed_request_cannot_rollback_a_newer_play_request() {
    let mut playback = state::PlaybackState {
        path: "first".into(),
        ..Default::default()
    };
    playback.navigation.context(vec!["first".into()], "first");
    let mut second = Navigation::default();
    second.context(vec!["second".into(), "second-next".into()], "second");
    playback
        .submit_play(second, "second".into(), |_, _| Ok(()))
        .unwrap();
    let second_id = playback.request_id;
    let mut third = Navigation::default();
    third.context(vec!["third".into(), "third-next".into()], "third");
    playback
        .submit_play(third, "third".into(), |_, _| Ok(()))
        .unwrap();
    let third_id = playback.request_id;
    let mut snapshot = Snapshot {
        path: "first".into(),
        playback_error: "playback:play:decode error".into(),
        playback_error_revision: 1,
        error_request_id: second_id,
        ..Default::default()
    };
    playback.collect_errors(&snapshot, |_| None);
    assert_eq!(playback.requested, "third");
    assert_eq!(playback.navigation.order, ["third", "third-next"]);
    snapshot.path = "second".into();
    snapshot.track_request_id = second_id;
    snapshot.track_generation = 1;
    snapshot.playback_error_revision = 2;
    snapshot.error_request_id = third_id;
    playback.collect_errors(&snapshot, |_| None);
    assert!(playback.requested.is_empty());
    assert_eq!(playback.navigation.order, ["second", "second-next"]);
}

#[test]
fn failed_track_change_keeps_queue_edits_made_after_it_was_requested() {
    let directory =
        std::env::temp_dir().join(format!("orca-queue-rollback-{}", std::process::id()));
    let backend = new_backend(directory.to_str().unwrap(), false).unwrap();
    let mut playback = state::PlaybackState {
        path: "first".into(),
        ..Default::default()
    };
    playback
        .navigation
        .context(vec!["first".into(), "old next".into()], "first");
    let mut plan = Navigation::default();
    plan.context(vec!["missing".into()], "missing");
    playback
        .submit_play(plan, "missing".into(), |_, _| Ok(()))
        .unwrap();
    playback
        .queue(
            &backend,
            false,
            crate::protocol::QueueAction::Add("manual".into()),
        )
        .unwrap();
    let failed = Snapshot {
        path: "first".into(),
        playback_error: "playback:play: could not decode".into(),
        playback_error_revision: 1,
        error_request_id: playback.request_id,
        ..Default::default()
    };
    playback.collect_errors(&failed, |_| None);
    assert_eq!(playback.navigation.order, ["first", "old next"]);
    assert_eq!(playback.navigation.manual, ["manual"]);
    drop(backend);
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn cancelling_gapless_discards_old_plan_only_after_audio_accepts_it() {
    let mut preloaded = "old-next".to_string();
    let mut planned = Some(Navigation::default());
    assert!(cancel_preload(&mut preloaded, &mut planned, || Err("disconnected".into())).is_err());
    assert_eq!(preloaded, "old-next");
    assert!(planned.is_some());
    cancel_preload(&mut preloaded, &mut planned, || Ok(())).unwrap();
    assert!(preloaded.is_empty());
    assert!(planned.is_none());
    cancel_preload(&mut preloaded, &mut planned, || panic!("nothing queued")).unwrap();
}

#[test]
fn restored_session_preserves_position_volume_queue_and_shuffle_choice() {
    let empty: Session = serde_json::from_str("{}").unwrap();
    assert_eq!(empty.volume, 1.0);
    let paused_empty: Session = serde_json::from_str(r#"{"volume":0.25}"#).unwrap();
    assert!(paused_empty.path.is_empty());
    assert_eq!(paused_empty.volume, 0.25);
    let mut navigation = Navigation::default();
    navigation.context(vec!["a".into(), "b".into(), "c".into()], "a");
    navigation.shuffle = true;
    navigation.repeat = 1;
    navigation.record("b");
    navigation.manual.push("outside".into());
    navigation.remove("b", "c");
    let session = Session {
        path: "b".into(),
        position: 12345,
        volume: 0.65,
        navigation,
    };
    let mut restored: Session =
        serde_json::from_slice(&serde_json::to_vec(&session).unwrap()).unwrap();
    assert_eq!(restored.path, "b");
    assert_eq!(restored.position, 12345);
    assert_eq!(restored.volume, 0.65);
    assert_eq!(
        restored.navigation.upcoming("b"),
        session.navigation.upcoming("b")
    );
    let mut original = session.navigation;
    for _ in 0..4 {
        let current = restored.path.clone();
        let expected = original.next(&current, false, true);
        let next = restored.navigation.next(&current, false, true);
        assert_eq!(next, expected);
        if let Some(next) = next {
            original.record(&next);
            restored.navigation.record(&next);
            restored.path = next;
        }
    }
}
#[test]
fn closing_before_slider_commands_are_processed_saves_the_last_valid_volume() {
    let (tx, rx) = mpsc::channel();
    tx.send(Request::Volume(0.35)).unwrap();
    tx.send(Request::Command(PlayerAction::Pause)).unwrap();
    tx.send(Request::Volume(0.2)).unwrap();
    tx.send(Request::Shutdown).unwrap();
    tx.send(Request::Volume(f64::NAN)).unwrap();
    assert_eq!(shutdown_state(&rx, 1.0).0, 0.2);
    assert_eq!(shutdown_state(&rx, 0.2).0, 0.2);
}
