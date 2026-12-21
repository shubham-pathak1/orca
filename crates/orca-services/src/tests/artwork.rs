mod collections;
use super::*;

#[test]
fn artist_detail_finds_the_same_case_insensitive_portrait_as_the_grid() {
    let fixture = Fixture::new();
    let backend = fixture.backend();
    seed(&backend);
    db::update_artist_artwork(&backend.conn, "a", Some("portrait.png"), Some("thumb.png")).unwrap();
    let artist = backend
        .groups("artists", "")
        .unwrap()
        .into_iter()
        .find(|group| group.key == "A")
        .unwrap();
    assert_eq!(artist.artwork, "portrait.png");
    let detail: serde_json::Value = serde_json::from_str(
        &backend
            .operation(r#"{"action":"artist-detail","key":"A"}"#)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(detail["artwork"], artist.artwork);
    assert_eq!(detail["backdrop"], "thumb.png");
}

#[test]
fn artwork_is_independent_for_album_names_that_share_a_legacy_key() {
    let fixture = Fixture::new();
    let backend = fixture.backend();
    for (path, artist, album) in [
        ("one.flac", "Live:Studio", "Sessions"),
        ("two.flac", "Live", "Studio:Sessions"),
    ] {
        backend.conn.execute(
            "INSERT INTO songs(path,title,artist,album_artist,album,duration) VALUES(?1,'Song',?2,?2,?3,1000)",
            params![path,artist,album],
        ).unwrap();
    }
    db::update_album_artwork(
        &backend.conn,
        &db::album_artwork_key("Live:Studio", "Sessions"),
        Some("one.jpg"),
        None,
    )
    .unwrap();
    db::update_album_artwork(
        &backend.conn,
        &db::album_artwork_key("Live", "Studio:Sessions"),
        Some("two.jpg"),
        None,
    )
    .unwrap();
    assert_eq!(backend.track("one.flac").unwrap().artwork, "one.jpg");
    assert_eq!(backend.track("two.flac").unwrap().artwork, "two.jpg");
}

#[test]
fn automatic_artwork_is_scoped_deduplicated_and_local_first() {
    use operation_types::{ArtworkDemand, CollectionIdentity, CollectionKind, OperationRequest};
    let fixture = Fixture::new();
    let backend = fixture.backend();
    seed(&backend);
    backend
        .conn
        .execute(
            "UPDATE songs SET artwork_url='embedded-cover.webp' WHERE artist='B'",
            [],
        )
        .unwrap();
    let id: i64 = backend
        .conn
        .query_row("SELECT id FROM songs WHERE artist='A' LIMIT 1", [], |row| {
            row.get(0)
        })
        .unwrap();
    let jobs = backend
        .artwork_demand_jobs(&ArtworkDemand {
            playing: Some(id),
            tracks: vec![id, id],
            collections: vec![CollectionIdentity {
                kind: CollectionKind::Artists,
                key: "A".into(),
                secondary: String::new(),
            }],
        })
        .unwrap();
    assert_eq!(jobs.len(), 2, "one missing album and one artist, once each");
    assert!(
        matches!(&jobs[0], OperationRequest::FetchCoverAuto(fetch) if fetch.kind == CollectionKind::Albums)
    );
    assert!(jobs.iter().all(|job| matches!(job, OperationRequest::FetchCoverAuto(fetch) if fetch.artist != "B" && fetch.key != "B")));
    let covered = backend
        .artwork_demand_jobs(&ArtworkDemand {
            collections: vec![CollectionIdentity {
                kind: CollectionKind::Albums,
                key: "Shared".into(),
                secondary: "B".into(),
            }],
            ..Default::default()
        })
        .unwrap();
    assert!(
        covered.is_empty(),
        "embedded covers must prevent online album lookups"
    );
    db::remove_artist_artwork(&backend.conn, "A").unwrap();
    backend
        .conn
        .execute("UPDATE songs SET library_visible=0 WHERE artist='A'", [])
        .unwrap();
    assert!(backend
        .artwork_demand_jobs(&ArtworkDemand {
            playing: Some(id),
            tracks: vec![id],
            ..Default::default()
        })
        .unwrap()
        .is_empty());
}

#[test]
fn automatic_artwork_respects_saved_removal_and_rechecks_queued_jobs() {
    use operation_types::{ArtworkDemand, CollectionIdentity, CollectionKind, OperationResult};
    let fixture = Fixture::new();
    let backend = fixture.backend();
    seed(&backend);
    let demand = ArtworkDemand {
        collections: vec![CollectionIdentity {
            kind: CollectionKind::Artists,
            key: "A".into(),
            secondary: String::new(),
        }],
        ..Default::default()
    };
    let queued = backend.artwork_demand_jobs(&demand).unwrap().pop().unwrap();
    db::remove_artist_artwork(&backend.conn, "A").unwrap();
    assert!(backend.artwork_demand_jobs(&demand).unwrap().is_empty());
    assert!(
        matches!(
            backend.execute(&queued).unwrap(),
            OperationResult::ArtworkSkipped
        ),
        "a later manual removal must supersede queued network work"
    );
}

#[test]
fn automatic_artwork_jobs_are_bounded_at_the_service_boundary() {
    use operation_types::{ArtworkDemand, CollectionIdentity, CollectionKind};
    let fixture = Fixture::new();
    let backend = fixture.backend();
    for index in 0..200 {
        backend.conn.execute("INSERT INTO songs(path,title,artist,album_artist,album,duration) VALUES(?1,'Track',?2,?2,'Album',1000)", params![format!("{index}.wav"),format!("Artist {index}")]).unwrap();
    }
    let jobs = backend
        .artwork_demand_jobs(&ArtworkDemand {
            collections: (0..200)
                .map(|index| CollectionIdentity {
                    kind: CollectionKind::Artists,
                    key: format!("Artist {index}"),
                    secondary: String::new(),
                })
                .collect(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(jobs.len(), 64);
    backend
        .conn
        .execute("UPDATE songs SET artwork_url='embedded.webp'", [])
        .unwrap();
    let ids = backend.context_ids(&types::Query::default()).unwrap();
    let demand = ArtworkDemand {
        tracks: ids.into_iter().take(80).collect(),
        ..Default::default()
    };
    let first = backend.artwork_demand_jobs(&demand).unwrap();
    let attempted = first
        .iter()
        .map(|job| {
            let operation_types::OperationRequest::FetchCoverAuto(fetch) = job else {
                panic!()
            };
            CollectionIdentity {
                kind: fetch.kind.clone(),
                key: fetch.key.clone(),
                secondary: fetch.artist.clone(),
            }
        })
        .collect();
    let next = backend
        .artwork_demand_jobs_excluding(&demand, &attempted)
        .unwrap();
    assert_eq!(
        (first.len(), next.len()),
        (64, 16),
        "later visible collections must not starve behind the first bounded batch"
    );
}

#[test]
fn bulk_artwork_cursor_survives_restart_and_cancellation_without_network() {
    use operation_types::ArtworkBulkAction;
    let fixture = Fixture::new();
    let backend = fixture.backend();
    for index in 0..160 {
        let artist = format!("Artist {index:03}");
        backend.conn.execute("INSERT INTO songs(path,title,artist,album_artist,album,duration,artwork_url) VALUES(?1,'Track',?2,?2,'Album',1000,'embedded.webp')", params![format!("{index}.wav"),artist]).unwrap();
        db::remove_artist_artwork(&backend.conn, &artist).unwrap();
    }
    backend
        .artwork_bulk_control(&ArtworkBulkAction::Start)
        .unwrap();
    let (first, changed) = backend
        .artwork_bulk_step(&std::sync::atomic::AtomicBool::new(false))
        .unwrap();
    assert!(!first.complete && !changed && !first.key.is_empty());
    let (cancelled, _) = backend
        .artwork_bulk_step(&std::sync::atomic::AtomicBool::new(true))
        .unwrap();
    assert_eq!(first.key, cancelled.key);
    drop(backend);
    let backend = fixture.backend();
    let resumed = backend
        .artwork_bulk_control(&ArtworkBulkAction::Resume)
        .unwrap();
    assert_eq!(resumed.key, first.key);
    assert!(!resumed.running, "restart must wait for an explicit Resume");
    let mut finished = false;
    for _ in 0..10 {
        let (progress, changed) = backend
            .artwork_bulk_step(&std::sync::atomic::AtomicBool::new(false))
            .unwrap();
        assert!(!changed);
        assert_eq!(progress.attempted, 0);
        if progress.complete {
            finished = true;
            break;
        }
    }
    assert!(finished);
}

#[test]
#[ignore = "contacts artwork providers with a staged edit in a disposable library"]
fn editor_artwork_uses_current_draft_and_does_not_commit_it() {
    let f = Fixture::new();
    let b = f.backend();
    b.conn.execute("INSERT INTO songs(path,title,artist,album_artist,album,duration) VALUES('draft.flac','Wrong old title','Wrong old artist','Wrong old artist','Wrong old album',0)",[]).unwrap();
    let request=operation_types::OperationRequest::from_value(serde_json::json!({"action":"fetch-cover","kind":"albums","key":"Malcolm Todd:Two New Malcolm Todd Songs","artist":"Malcolm Todd","album":"Two New Malcolm Todd Songs","title":"You Owe Me","track_artist":"Malcolm Todd","editor_path":"draft.flac","editor_generation":1})).unwrap();
    let operation_types::OperationResult::Artwork(result) = b.execute(&request).unwrap() else {
        panic!("Expected artwork")
    };
    assert!(image::image_dimensions(result.artwork).unwrap().0 >= 256);
    assert_eq!(b.track("draft.flac").unwrap().title, "Wrong old title");
    assert_eq!(b.track("draft.flac").unwrap().artwork_original, "");
}

#[test]
fn removed_artist_cover_uses_available_song_artwork_and_new_portrait_wins() {
    let f = Fixture::new();
    let b = f.backend();
    seed(&b);
    db::update_artist_artwork(
        &b.conn,
        "A",
        Some("old-online-portrait.png"),
        Some("old-online-thumb.png"),
    )
    .unwrap();
    b.conn
        .execute(
            "UPDATE songs SET artwork_url='',artwork_thumb_url='' WHERE artist='A'",
            [],
        )
        .unwrap();
    b.conn.execute("UPDATE songs SET artwork_preview_url='song-preview.webp' WHERE id=(SELECT MAX(id) FROM songs WHERE artist='A')",[]).unwrap();
    b.operation(r#"{"action":"collection-edit","kind":"artists","key":"A","cover":""}"#)
        .unwrap();
    let detail = || {
        serde_json::from_str::<serde_json::Value>(
            &b.operation(r#"{"action":"artist-detail","key":"A"}"#)
                .unwrap(),
        )
        .unwrap()
    };
    assert_eq!(detail()["artwork"], "song-preview.webp");
    let group = b.groups("artists", "A").unwrap().remove(0);
    assert_eq!(group.artwork, "song-preview.webp");
    db::update_artist_artwork(&b.conn, "A", Some("fetched.png"), Some("fetched-thumb.png"))
        .unwrap();
    assert_eq!(detail()["artwork"], "fetched.png");
    assert_eq!(b.groups("artists", "A").unwrap()[0].artwork, "fetched.png");
}

#[test]
fn empty_saved_album_cover_override_uses_song_artwork_without_losing_name() {
    let f = Fixture::new();
    let b = f.backend();
    seed(&b);
    db::update_album_artwork(
        &b.conn,
        "A:Shared",
        Some("old-online-album.png"),
        Some("old-online-album-thumb.png"),
    )
    .unwrap();

    b.conn.execute("UPDATE songs SET artwork_url='original.png',artwork_preview_url='preview.webp',artwork_thumb_url='thumb.webp' WHERE album_artist='A' AND album='Shared'",[]).unwrap();
    b.operation(
        r#"{"action":"collection-edit","kind":"albums","key":"Shared","secondary":"A","cover":""}"#,
    )
    .unwrap();
    let before = b.collection_overrides().unwrap();
    let group = b
        .groups("albums", "")
        .unwrap()
        .into_iter()
        .find(|album| album.key == "Shared" && album.secondary == "A")
        .unwrap();
    assert_eq!(group.title, "Shared");
    assert_eq!(group.artwork, "preview.webp");
    let read = |action: &str, kind: &str, key: &str, secondary: &str| {
        serde_json::from_str::<serde_json::Value>(
            &b.operation(
                &serde_json::json!({"action":action,"kind":kind,"key":key,"secondary":secondary})
                    .to_string(),
            )
            .unwrap(),
        )
        .unwrap()
    };
    let detail = read("group-detail", "albums", "Shared", "A");
    assert_eq!(detail["artwork"], "preview.webp");
    assert_eq!(detail["backdrop"], "thumb.webp");
    assert_eq!(detail["title"], "Shared");
    assert_eq!(
        read("collection-preview", "albums", "Shared", "A")["artwork"],
        "original.png"
    );
    let artist = read("artist-detail", "artists", "A", "");
    assert!(artist["albums"]
        .as_array()
        .unwrap()
        .iter()
        .any(|album| album["title"] == "Shared" && album["artwork"] == "preview.webp"));
    assert_eq!(
        b.collection_overrides().unwrap(),
        before,
        "fallback must not rewrite user settings"
    );
    b.conn.execute("UPDATE songs SET artwork_url=NULL,artwork_preview_url=NULL,artwork_thumb_url=NULL WHERE album_artist='A' AND album='Shared'",[]).unwrap();
    assert!(read("group-detail", "albums", "Shared", "A")["artwork"].is_null());
}

#[test]
fn album_overview_and_header_fall_back_to_available_song_artwork() {
    let f = Fixture::new();
    let b = f.backend();
    seed(&b);
    for (original, preview, thumb, expected) in [
        ("original.png", "", "", "original.png"),
        ("", "preview.webp", "thumb.webp", "preview.webp"),
        ("", "", "thumb.webp", "thumb.webp"),
        ("", "", "", ""),
    ] {
        b.conn
            .execute(
                "UPDATE songs SET artwork_url=?1,artwork_preview_url=?2,artwork_thumb_url=?3",
                params![original, preview, thumb],
            )
            .unwrap();
        let groups = b.groups("albums", "").unwrap();
        assert!(groups.iter().all(|album| album.artwork == expected));
        let album = &groups[0];
        let request = serde_json::json!({"action":"group-detail","kind":"albums","key":album.key,"secondary":album.secondary});
        let detail: serde_json::Value =
            serde_json::from_str(&b.operation(&request.to_string()).unwrap()).unwrap();
        assert_eq!(detail["artwork"].as_str().unwrap_or(""), expected);
        if expected.is_empty() {
            assert!(detail["backdrop"].is_null());
        }
    }
    b.conn.execute("INSERT INTO songs(path,title,artist,album_artist,album,duration) VALUES('first-without-art.wav','First','A','A','Solo',1000)",[]).unwrap();
    b.conn
        .execute(
            "UPDATE songs SET artwork_url='later-cover.png' WHERE path='three.wav'",
            [],
        )
        .unwrap();
    assert_eq!(
        b.groups("albums", "")
            .unwrap()
            .iter()
            .find(|album| album.key == "Solo")
            .unwrap()
            .artwork,
        "later-cover.png"
    );
    b.conn.execute("UPDATE songs SET artwork_url='song.png',artwork_preview_url=NULL,artwork_thumb_url=NULL WHERE artist='A'",[]).unwrap();
    db::update_album_artwork(
        &b.conn,
        "A:Shared",
        Some("custom.png"),
        Some("custom-thumb.webp"),
    )
    .unwrap();
    assert_eq!(
        b.groups("albums", "")
            .unwrap()
            .iter()
            .find(|album| album.key == "Shared" && album.secondary == "A")
            .unwrap()
            .artwork,
        "custom.png"
    );
}

#[test]
fn internal_header_backgrounds_use_matching_small_artwork_and_no_default_source() {
    let f = Fixture::new();
    let b = f.backend();
    seed(&b);
    b.conn.execute("UPDATE songs SET artwork_url='song-original',artwork_preview_url='song-preview',artwork_thumb_url='song-thumb'",[]).unwrap();
    db::update_artist_artwork(&b.conn, "A", Some("artist-original"), Some("artist-thumb")).unwrap();
    db::update_album_artwork(
        &b.conn,
        "A:Album",
        Some("album-original"),
        Some("album-thumb"),
    )
    .unwrap();
    for (source, expected) in [
        ("song-preview", "song-thumb"),
        ("song-original", "song-thumb"),
        ("artist-original", "artist-thumb"),
        ("album-original", "album-thumb"),
        ("custom-cover", "custom-cover"),
    ] {
        assert_eq!(
            b.small_artwork(Some(source)).unwrap().as_deref(),
            Some(expected)
        );
    }
    assert_eq!(b.small_artwork(None).unwrap(), None);
    assert_eq!(b.small_artwork(Some("DELETED")).unwrap(), None);
    assert_eq!(b.small_artwork(Some("")).unwrap(), None);
    let artist: serde_json::Value = serde_json::from_str(
        &b.operation(r#"{"action":"artist-detail","key":"A"}"#)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(artist["backdrop"], "artist-thumb");
}

#[test]
fn missing_song_artwork_inherits_album_cover_without_replacing_embedded_art() {
    let f = Fixture::new();
    let b = f.backend();
    seed(&b);
    db::update_album_artwork(
        &b.conn,
        "A:Shared",
        Some("album.png"),
        Some("album-thumb.png"),
    )
    .unwrap();
    let q = types::Query {
        kind: "songs".into(),
        ..Default::default()
    };
    let page = b.page(&q, 0, 128).unwrap();
    let song = page
        .tracks
        .iter()
        .find(|s| s.artist == "A" && s.album == "Shared")
        .unwrap();
    assert_eq!(song.artwork_original, "album.png");
    assert_eq!(song.artwork_thumb, "album-thumb.png");
    b.conn.execute("UPDATE songs SET artwork_url='embedded.png',artwork_preview_url='preview.webp' WHERE artist='A' AND album='Shared'",[]).unwrap();
    let page = b.page(&q, 0, 128).unwrap();
    let song = page
        .tracks
        .iter()
        .find(|s| s.artist == "A" && s.album == "Shared")
        .unwrap();
    assert_eq!(song.artwork_original, "embedded.png");
    assert_eq!(song.artwork, "preview.webp");
}
