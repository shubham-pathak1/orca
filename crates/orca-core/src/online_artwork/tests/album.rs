use super::*;

#[test]
fn deezer_album_keeps_a_second_image_size_when_xl_is_unavailable() {
    let script = Script::new(vec![(
        "api.deezer.com".into(),
        Ok(json!({
            "data":[{"artist":{"name":"Artist"},"title":"Album",
            "cover_xl":"https://image.test/xl.png","cover_big":"https://image.test/big.png"}]
        })),
    )]);
    assert_eq!(
        providers::candidates(Provider::Deezer, &query(), &script).unwrap(),
        ["https://image.test/xl.png", "https://image.test/big.png"]
    );
}

#[test]
fn musicbrainz_album_keeps_thumbnail_and_original_image_fallbacks() {
    let script = Script::new(vec![
        (
            "musicbrainz.org".into(),
            Ok(json!({"release-groups":[{
                "id":"mbid","title":"Album","artist-credit":[{"artist":{"name":"Artist"}}]
            }]})),
        ),
        (
            "coverartarchive.org".into(),
            Ok(json!({"images":[{"front":true,
            "thumbnails":{"1200":"https://image.test/1200.png","large":"https://image.test/large.png"},
            "image":"https://image.test/original.png"}]})),
        ),
    ]);
    assert_eq!(
        providers::candidates(Provider::MusicBrainz, &query(), &script).unwrap(),
        [
            "https://image.test/1200.png",
            "https://image.test/large.png",
            "https://image.test/original.png"
        ]
    );
}
#[test]
fn version_and_album_identity_are_preserved_and_duration_rejects_other_recordings() {
    assert!(names_match("*NSYNC", "NSYNC"));
    assert!(!names_match("Love of my life", "Love of your life"));
    assert!(!album_matches(
        "Morning Glory",
        "Morning Glory (Remastered)"
    ));
    assert!(album_matches(
        "Face to Face (Deluxe)",
        "Face to Face (Deluxe Edition) [2011 Remaster]"
    ));
    assert!(!album_matches("Face to Face (Deluxe)", "Face to Face"));
    assert!(!album_matches(
        "Face to Face (Deluxe)",
        "Face to Face (2004 Bonus Tracks Edition)"
    ));
    assert!(album_matches(
        "Two New Malcolm Todd Songs",
        "Two New Malcolm Todd Songs - Single"
    ));
    let mut q = ArtworkQuery::album("Artist", "Album", Some("Song"));
    q.duration_ms = Some(120000);
    let mut track = json!({"artistName":"Artist","trackName":"Song","collectionName":"Album","trackTimeMillis":121000});
    assert!(track_matches(&track, &q));
    track["collectionName"] = json!("Greatest Hits");
    assert!(!track_matches(&track, &q));
    track["collectionName"] = json!("Album");
    track["trackTimeMillis"] = json!(180000);
    assert!(!track_matches(&track, &q));
}

#[test]
fn itunes_accepts_an_equivalent_deluxe_release_title() {
    let mut query = ArtworkQuery::album(
        "The Kinks",
        "Face to Face (Deluxe)",
        Some("Sunny Afternoon"),
    );
    query.duration_ms = Some(215_000);
    let script = Script::new(vec![(
        "itunes.apple.com".into(),
        Ok(json!({"results":[
            {"artistName":"The Kinks","trackName":"Sunny Afternoon",
             "collectionName":"Face to Face (Deluxe Edition) [2011 Remaster]",
             "trackTimeMillis":215000,"collectionId":1,
             "artworkUrl100":"https://image.test/100x100bb.jpg"},
            {"artistName":"The Kinks","trackName":"Sunny Afternoon",
             "collectionName":"Face to Face","trackTimeMillis":215000,
             "collectionId":2,"artworkUrl100":"https://image.test/wrong.jpg"}
        ]})),
    )]);
    assert_eq!(
        providers::candidates(Provider::Itunes, &query, &script).unwrap(),
        ["https://image.test/600x600bb.jpg"]
    );
}
#[test]
fn stalled_first_provider_does_not_prevent_deezer_and_success_is_reused() {
    let f = Fixture::new();
    let script = Script::new(vec![
        ("itunes.apple.com".into(), Err(LookupError::TimedOut)),
        ("api.deezer.com".into(), Ok(album_result())),
    ]);
    let stages = RefCell::new(vec![]);
    let first = lookup(&query(), &f.0, LookupMode::Manual, |provider| {
        stages.borrow_mut().push(provider);
        script.clone()
    })
    .unwrap();
    assert_eq!(*stages.borrow(), [Provider::Itunes, Provider::Deezer]);
    assert!(Path::new(&first.full).is_file());
    let again = lookup(&query(), &f.0, LookupMode::Automatic, |_| -> Script {
        panic!("cached success must avoid HTTP")
    })
    .unwrap();
    assert_eq!(again.full, first.full);
    fs::remove_file(&first.full).unwrap();
    let retry = Script::new(vec![
        ("itunes.apple.com".into(), Ok(json!({"results":[]}))),
        ("api.deezer.com".into(), Ok(album_result())),
    ]);
    assert!(lookup(&query(), &f.0, LookupMode::Automatic, |_| retry.clone()).is_ok());
}
#[test]
fn automatic_misses_are_cached_but_manual_fetch_retries_and_network_errors_do_not_poison_cache() {
    let f = Fixture::new();
    let empty = || {
        Script::new(vec![
            ("itunes.apple.com".into(), Ok(json!({"results":[]}))),
            ("api.deezer.com".into(), Ok(json!({"data":[]}))),
            ("musicbrainz.org".into(), Ok(json!({"release-groups":[]}))),
        ])
    };
    let script = empty();
    assert!(matches!(
        lookup(&query(), &f.0, LookupMode::Automatic, |_| script.clone()),
        Err(LookupError::NotFound)
    ));
    assert!(matches!(
        lookup(&query(), &f.0, LookupMode::Automatic, |_| -> Script {
            panic!("automatic miss must avoid HTTP")
        }),
        Err(LookupError::NotFound)
    ));
    let script = empty();
    assert!(matches!(
        lookup(&query(), &f.0, LookupMode::Manual, |_| script.clone()),
        Err(LookupError::NotFound)
    ));
    assert_eq!(script.calls.borrow().len(), 3);
    let other = ArtworkQuery::album("Artist", "Different album", None);
    let offline = Script::new(vec![
        ("itunes".into(), Err(LookupError::Unavailable)),
        ("deezer".into(), Err(LookupError::Unavailable)),
        ("musicbrainz".into(), Err(LookupError::Unavailable)),
    ]);
    assert!(matches!(
        lookup(&other, &f.0, LookupMode::Automatic, |_| offline.clone()),
        Err(LookupError::Unavailable)
    ));
    let retry = empty();
    assert!(matches!(
        lookup(&other, &f.0, LookupMode::Automatic, |_| retry.clone()),
        Err(LookupError::NotFound)
    ));
    assert_eq!(retry.calls.borrow().len(), 3);
}
#[test]
fn invalid_provider_image_falls_through_to_musicbrainz_and_cannot_be_cached_as_success() {
    let f = Fixture::new();
    let mut bad = Script::new(vec![(
        "itunes".into(),
        Ok(
            json!({"results":[{"artistName":"Artist","collectionName":"Album","artworkUrl100":"https://bad.test/image"}]}),
        ),
    )]);
    bad.bad_image = true;
    let fallback = Script::new(vec![
        ("deezer".into(), Ok(json!({"data":[]}))),
        (
            "musicbrainz".into(),
            Ok(
                json!({"release-groups":[{"id":"mbid","title":"Album","artist-credit":[{"artist":{"name":"Artist"}}]}]}),
            ),
        ),
        (
            "coverartarchive".into(),
            Ok(
                json!({"images":[{"front":true,"thumbnails":{"1200":"https://good.test/1200.png"},"image":"https://good.test/full.png"}]}),
            ),
        ),
    ]);
    let paths = lookup(&query(), &f.0, LookupMode::Manual, |provider| {
        if provider == Provider::Itunes {
            bad.clone()
        } else {
            fallback.clone()
        }
    })
    .unwrap();
    assert!(image::load_from_memory(&fs::read(&paths.full).unwrap()).is_ok());
    assert!(fallback
        .calls
        .borrow()
        .iter()
        .any(|url| url.ends_with("1200.png")));
}
#[test]
fn cache_expires_and_different_song_identities_do_not_share_results() {
    let f = Fixture::new();
    cache::save(&f.0, &query(), None);
    let conn = rusqlite::Connection::open(f.0.join("lookup-cache.sqlite3")).unwrap();
    conn.execute("UPDATE lookups SET saved_at=0", []).unwrap();
    assert!(cache::read(&f.0, &query(), LookupMode::Automatic).is_none());
    let mut song = query();
    song.title = Some("Song A".into());
    cache::save(&f.0, &song, None);
    assert!(cache::read(&f.0, &song, LookupMode::Automatic).is_some());
    song.title = Some("Song B".into());
    assert!(cache::read(&f.0, &song, LookupMode::Automatic).is_none());
    conn.execute_batch("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<2050) INSERT INTO lookups(key,saved_at) SELECT 'extra-'||x,0 FROM n;").unwrap();
    cache::save(&f.0, &song, None);
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM lookups", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2048
    );
}
