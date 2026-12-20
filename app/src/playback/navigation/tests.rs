#[test]
fn manual_queue_is_visible_without_a_current_track_and_during_repeat_one() {
    let mut navigation = Navigation {
        shuffle: true,
        ..Default::default()
    };
    navigation.manual.push("manual".into());
    assert_eq!(
        navigation.upcoming_limited("", 21, |_| None, |_| None),
        ["manual"]
    );
    navigation.compact_context(vec![1], Query::default(), 1, "first");
    navigation.repeat = 2;
    assert_eq!(
        navigation.upcoming_limited("first", 21, |_| None, |_| None),
        ["first", "manual"]
    );
}

#[test]
fn repeat_all_keeps_collection_tracks_after_a_queue_move() {
    let resolve = |id| Some(format!("song-{id}"));
    let lookup = |path: &str| path.strip_prefix("song-")?.parse().ok();
    let mut navigation = Navigation::default();
    navigation.compact_context(vec![1, 2, 3, 4], Query::default(), 1, "song-1");
    navigation.repeat = 1;
    navigation.reorder_compact("song-1", "song-4", "song-2", resolve, lookup);
    let mut current = "song-1".to_owned();
    for expected in [
        "song-4", "song-2", "song-3", "song-1", "song-2", "song-3", "song-4",
    ] {
        let next = navigation
            .next_compact(&current, false, true, resolve)
            .unwrap();
        assert_eq!(next, expected);
        let manual = navigation.manual.contains(&next);
        navigation.record(&next);
        navigation.mark_id(lookup(&next).unwrap(), manual);
        navigation.mark_id(lookup(&next).unwrap(), false);
        current = next;
    }
}

#[test]
fn next_skips_missing_manual_and_collection_tracks() {
    let resolve = |id| Some(format!("song-{id}"));
    let available = |path: &str| !matches!(path, "song-2" | "missing");
    let mut navigation = Navigation::default();
    navigation.compact_context(vec![1, 2, 3], Query::default(), 1, "song-1");
    navigation.manual.push("missing".into());
    assert_eq!(
        navigation
            .next_available("song-1", false, false, resolve, available)
            .as_deref(),
        Some("song-3")
    );
}
#[test]
fn compact_navigation_handles_external_queue_history_and_removed_anchors() {
    let mut navigation = Navigation::default();
    let resolve = |id| Some(format!("song-{id}"));
    navigation.compact_context(vec![1, 2, 3], Query::default(), 2, "song-2");
    navigation.manual.push("manual".into());
    assert_eq!(
        navigation
            .next_compact("song-2", false, false, resolve)
            .as_deref(),
        Some("manual")
    );
    navigation.record("manual");
    assert_eq!(
        navigation
            .next_compact("manual", true, false, resolve)
            .as_deref(),
        Some("song-2")
    );
    navigation.prune_compact(vec![1, 3], Some(2), |_| true);
    assert_eq!(
        navigation
            .next_compact("song-2", false, true, resolve)
            .as_deref(),
        Some("song-3")
    );
    navigation.shuffle = true;
    navigation.cursor = Some(100);
    assert!(navigation
        .next_compact("song-3", true, false, resolve)
        .is_none());
}
#[test]
fn collection_button_tracks_its_context_and_ignores_external_queue_tracks() {
    let mut navigation = Navigation::default();
    navigation.compact_context(
        vec![1, 2],
        Query {
            kind: "albums".into(),
            key: "Album".into(),
            secondary: "Band".into(),
            ..Default::default()
        },
        1,
        "first",
    );
    assert_eq!(navigation.collection_for_id(2).unwrap().key, "Album");
    assert!(navigation.collection_for_id(9).is_none());
    navigation.clear_compact("first");
    assert!(navigation.collection_for_id(1).is_none());
}

use super::*;

#[test]
fn collection_append_preserves_order_and_excludes_current_and_duplicates() {
    let mut navigation = Navigation {
        manual: vec!["queued".into()],
        ..Default::default()
    };
    navigation.append_collection(
        "current",
        &[
            (1, "current".into()),
            (2, "queued".into()),
            (3, "first".into()),
            (3, "first".into()),
            (4, "second".into()),
        ],
    );
    assert_eq!(navigation.manual, ["queued", "first", "second"]);
}
#[test]
fn queued_external_tracks_resume_the_original_context_after_consumption() {
    let mut q = Navigation::default();
    q.context(vec!["a".into(), "b".into(), "c".into()], "a");
    q.manual
        .extend(["external-one".into(), "external-two".into()]);
    for (current, expected) in [
        ("a", "external-one"),
        ("external-one", "external-two"),
        ("external-two", "b"),
        ("b", "c"),
    ] {
        let next = q.next(current, false, true).unwrap();
        assert_eq!(next, expected);
        q.record(&next);
    }
    assert!(q.next("c", false, true).is_none());
}
#[test]
fn explicit_queue_wins_over_shuffle_history_for_next_but_not_previous() {
    let mut q = Navigation::default();
    q.context(vec!["a".into(), "b".into(), "c".into()], "a");
    q.shuffle = true;
    q.record("b");
    q.next("b", true, false);
    q.record("a");
    q.manual.push("queued".into());
    assert_eq!(q.next("a", false, false).as_deref(), Some("queued"));
    assert_eq!(q.next("a", false, true).as_deref(), Some("queued"));
    q.repeat = 2;
    assert_eq!(q.next("a", false, true).as_deref(), Some("a"));
    assert_eq!(q.next("a", false, false).as_deref(), Some("queued"));
    q.record("queued");
    assert_eq!(q.next("queued", true, false).as_deref(), Some("a"));
}
#[test]
fn repeat_all_replays_a_single_song_context_even_when_shuffle_is_enabled() {
    let mut q = Navigation::default();
    q.context(vec!["only-song".into()], "only-song");
    q.shuffle = true;
    assert!(q.next("only-song", false, true).is_none());
    q.repeat = 1;
    assert_eq!(
        q.next("only-song", false, true).as_deref(),
        Some("only-song")
    );
    q.repeat = 2;
    assert_eq!(
        q.next("only-song", false, true).as_deref(),
        Some("only-song")
    );
}
#[test]
fn context_ends_without_entering_another_collection_unless_repeat_or_queue_requests_it() {
    for kind in ["artist", "album", "genre", "playlist"] {
        let mut q = Navigation::default();
        q.context(
            vec![format!("{kind}-first"), format!("{kind}-last")],
            &format!("{kind}-first"),
        );
        let last = q.next(&format!("{kind}-first"), false, true).unwrap();
        q.record(&last);
        assert!(q.next(&last, false, true).is_none());
        q.repeat = 1;
        assert_eq!(q.next(&last, false, true), Some(format!("{kind}-first")));
        q.repeat = 2;
        assert_eq!(q.next(&last, false, true), Some(last.clone()));
        q.repeat = 0;
        q.manual.push("explicitly-queued-other-artist".into());
        assert_eq!(
            q.next(&last, false, true).as_deref(),
            Some("explicitly-queued-other-artist")
        );
    }
}
#[test]
fn artwork_neighbors_predict_shuffle_without_changing_the_next_choice() {
    let mut q = Navigation::default();
    q.context(vec!["a".into(), "b".into(), "c".into()], "a");
    q.shuffle = true;
    let neighbors = q.neighbors("a");
    assert_eq!(neighbors, q.neighbors("a"));
    let next = q.next("a", false, true).unwrap();
    assert_eq!(neighbors.first(), Some(&next));
    q.record(&next);
    assert!(q.neighbors(&next).contains(&"a".to_string()));
    q.clear(&next);
    assert!(q.neighbors(&next).is_empty());
}
#[test]
fn shuffle_previous_and_next_retrace_history() {
    let mut q = Navigation::default();
    q.context(vec!["a".into(), "b".into(), "c".into()], "a");
    q.shuffle = true;
    let next = q.next("a", false, false).unwrap();
    q.record(&next);
    assert_eq!(q.next(&next, true, false).as_deref(), Some("a"));
    q.record("a");
    assert_eq!(q.next("a", false, false), Some(next));
}

#[test]
fn clearing_a_shuffled_queue_discards_forward_history() {
    let mut queue = Navigation::default();
    queue.compact_context(vec![1, 2, 3], Query::default(), 1, "one");
    queue.shuffle = true;
    queue.record("two");
    queue.record("three");
    let resolve = |id| {
        ["one", "two", "three"]
            .get((id - 1) as usize)
            .map(ToString::to_string)
    };
    assert_eq!(
        queue.next_compact("three", true, false, resolve).as_deref(),
        Some("two")
    );
    queue.clear_compact("two");
    assert_eq!(
        queue.upcoming_limited("two", 20, resolve, |_| None),
        ["two"]
    );
    assert!(queue.next_compact("two", false, true, resolve).is_none());
    assert_eq!(
        queue.next_compact("two", true, false, resolve).as_deref(),
        Some("one")
    );
}

#[test]
fn clearing_search_expands_shuffle_without_resetting_progress_or_manual_tracks() {
    let query = Query::default();
    let mut navigation = Navigation::default();
    navigation.compact_context(
        vec![1, 2],
        Query {
            search: "mind".into(),
            ..query.clone()
        },
        1,
        "song-1",
    );
    navigation.shuffle = true;
    navigation.record("song-2");
    navigation.mark_id(2, false);
    navigation.manual.push("queued".into());
    assert!(navigation.can_expand_search(&query));
    navigation.expand_search(query.clone(), vec![1, 2, 3], Some(2));
    assert!(!navigation.can_expand_search(&query));
    let resolve = |id| Some(format!("song-{id}"));
    assert_eq!(
        navigation.upcoming_limited("song-2", 10, resolve, |_| None),
        ["song-2", "queued", "song-3"]
    );
    assert_eq!(
        navigation
            .next_compact("song-2", false, true, resolve)
            .as_deref(),
        Some("queued")
    );
    navigation.record("queued");
    assert_eq!(
        navigation
            .next_compact("queued", false, true, resolve)
            .as_deref(),
        Some("song-3")
    );
}
#[test]
fn reorder_preserves_current_and_clear_leaves_only_current() {
    let mut q = Navigation::default();
    q.context(vec!["a".into(), "b".into(), "c".into()], "a");
    q.reorder("a", "c", "b");
    assert_eq!(q.upcoming("a"), ["a", "c", "b"]);
    q.reorder("a", "c", "b");
    assert_eq!(q.upcoming("a"), ["a", "b", "c"]);
    q.clear("a");
    assert_eq!(q.upcoming("a"), ["a"]);
}
#[test]
fn manual_tracks_already_before_current_are_inserted_immediately_after_it() {
    let mut q = Navigation::default();
    q.context(vec!["a".into(), "b".into(), "c".into()], "b");
    q.manual.push("a".into());
    assert_eq!(q.playable("b"), ["b", "a", "c"]);
}
#[test]
fn removed_tracks_are_skipped_when_retracing_shuffle_history() {
    let mut q = Navigation::default();
    q.context(vec!["a".into(), "b".into(), "c".into()], "a");
    q.shuffle = true;
    q.record("b");
    q.record("c");
    q.remove("c", "b");
    assert_eq!(q.next("c", true, false).as_deref(), Some("a"));
}
#[test]
fn pruning_removed_library_paths_preserves_valid_history_and_queue() {
    let mut navigation = Navigation::default();
    navigation.context(vec!["a".into(), "b".into(), "c".into()], "a");
    navigation.record("b");
    navigation.record("c");
    navigation.manual = vec!["missing".into(), "a".into()];
    navigation.prune(&HashSet::from(["a".into(), "c".into()]));
    assert_eq!(navigation.history, ["a", "c"]);
    assert_eq!(navigation.manual, ["a"]);
    navigation.shuffle = true;
    assert_eq!(navigation.next("c", true, false).as_deref(), Some("a"));
    navigation.prune(&HashSet::new());
    assert!(navigation.order.is_empty());
    assert!(navigation.manual.is_empty());
    assert!(navigation.history.is_empty());
    assert!(navigation.cursor.is_none());
}
#[test]
fn large_context_keeps_queue_and_saved_session_bounded() {
    let mut navigation = Navigation::default();
    navigation.compact_context(
        (1..=100_000).collect(),
        Query::default(),
        50_000,
        "song-50000",
    );
    assert!(navigation.order.is_empty());
    assert_eq!(
        navigation
            .upcoming_limited(
                "song-50000",
                20,
                |id| Some(format!("song-{id}")),
                |path| path.strip_prefix("song-")?.parse().ok()
            )
            .len(),
        20
    );
    let next = navigation.next_compact("song-50000", false, false, |id| Some(format!("song-{id}")));
    assert_eq!(next.as_deref(), Some("song-50001"));
    assert_eq!(
        navigation
            .next_compact("song-50001", true, false, |id| Some(format!("song-{id}")))
            .as_deref(),
        Some("song-50000")
    );
    let encoded = serde_json::to_vec(&navigation).unwrap();
    assert!(
        encoded.len() < 900_000,
        "compact context grew to {} bytes",
        encoded.len()
    );
    let restored: Navigation = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(restored.order_ids.len(), 100_000);
}

#[test]
fn compact_queue_removal_and_reorder_keep_the_current_position() {
    let mut navigation = Navigation::default();
    navigation.compact_context(vec![1, 2, 3, 4], Query::default(), 1, "song-1");
    navigation.reorder_compact(
        "song-1",
        "song-3",
        "song-2",
        |id| Some(format!("song-{id}")),
        |path| path.strip_prefix("song-").and_then(|id| id.parse().ok()),
    );
    assert_eq!(navigation.order_cursor, Some(0));
    assert_eq!(
        navigation.upcoming_limited(
            "song-1",
            20,
            |id| Some(format!("song-{id}")),
            |path| path.strip_prefix("song-")?.parse().ok()
        ),
        ["song-1", "song-3", "song-2", "song-4"]
    );
    navigation.reorder_compact(
        "song-1",
        "song-3",
        "song-4",
        |id| Some(format!("song-{id}")),
        |path| path.strip_prefix("song-").and_then(|id| id.parse().ok()),
    );
    assert_eq!(
        navigation.upcoming_limited(
            "song-1",
            20,
            |id| Some(format!("song-{id}")),
            |path| path.strip_prefix("song-")?.parse().ok()
        ),
        ["song-1", "song-2", "song-4", "song-3"]
    );
    navigation.reorder_compact(
        "song-1",
        "song-3",
        "song-2",
        |id| Some(format!("song-{id}")),
        |path| path.strip_prefix("song-").and_then(|id| id.parse().ok()),
    );
    navigation.remove_compact("song-1", "song-2", Some(2));
    assert_eq!(
        navigation.upcoming_limited(
            "song-1",
            20,
            |id| Some(format!("song-{id}")),
            |path| path.strip_prefix("song-")?.parse().ok()
        ),
        ["song-1", "song-3", "song-4"]
    );
    navigation.clear_compact("song-1");
    assert_eq!(
        navigation.upcoming_limited(
            "song-1",
            20,
            |id| Some(format!("song-{id}")),
            |path| path.strip_prefix("song-")?.parse().ok()
        ),
        ["song-1"]
    );
}

#[test]
fn compact_queue_reorder_keeps_manual_tracks_outside_the_preview() {
    let mut navigation = Navigation::default();
    navigation.compact_context(vec![1, 2, 3, 4], Query::default(), 1, "song-1");
    navigation.manual = (10..=40).map(|id| format!("manual-{id}")).collect();

    navigation.reorder_compact(
        "song-1",
        "manual-11",
        "manual-10",
        |id| Some(format!("song-{id}")),
        |_| None,
    );

    assert_eq!(navigation.manual.len(), 31);
    assert_eq!(navigation.manual[0], "manual-11");
    assert_eq!(navigation.manual[1], "manual-10");
    assert_eq!(
        navigation.manual.last().map(String::as_str),
        Some("manual-40")
    );
}

#[test]
fn shuffled_queue_matches_playback_without_consuming_state() {
    let resolve = |id| Some(format!("song-{id}"));
    let lookup = |path: &str| path.strip_prefix("song-")?.parse().ok();
    for compact in [false, true] {
        for manual in [false, true] {
            for repeat in [0, 1] {
                for seed in 0..8 {
                    let mut navigation = Navigation::default();
                    if compact {
                        navigation.compact_context(
                            (1..=6).collect(),
                            Query::default(),
                            1,
                            "song-1",
                        );
                    } else {
                        navigation
                            .context((1..=6).map(|id| format!("song-{id}")).collect(), "song-1");
                    }
                    navigation.shuffle = true;
                    navigation.repeat = repeat;
                    navigation.seed = seed;
                    if manual {
                        navigation.manual = vec!["song-5".into(), "song-99".into()];
                    }
                    let before = navigation.clone();
                    let preview = navigation.upcoming_limited("song-1", 20, resolve, lookup);
                    assert!(navigation == before, "queue preview mutated playback state");
                    assert_eq!(
                        navigation.upcoming_limited("song-1", 20, resolve, lookup),
                        preview
                    );
                    let mut current = "song-1".to_owned();
                    for expected in preview.iter().skip(1) {
                        let next = navigation
                            .next_compact(&current, false, false, resolve)
                            .unwrap();
                        assert_eq!(
                            &next, expected,
                            "queue differs from the next playback choice"
                        );
                        let was_manual = navigation.manual.contains(&next);
                        navigation.record(&next);
                        navigation.mark_id(lookup(&next).unwrap(), was_manual);
                        current = next;
                    }
                    assert!(preview.len() >= 6);
                }
            }
        }
    }
}
