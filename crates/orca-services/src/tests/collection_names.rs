use super::*;

fn track(b: &Backend, f: &Fixture, number: u8, album: &str) -> PathBuf {
    let path = f.0.join(format!("track-{number}.wav"));
    let mut wave = b"RIFF".to_vec();
    wave.extend_from_slice(&1636u32.to_le_bytes());
    wave.extend_from_slice(b"WAVEfmt ");
    wave.extend_from_slice(&16u32.to_le_bytes());
    wave.extend_from_slice(&1u16.to_le_bytes());
    wave.extend_from_slice(&1u16.to_le_bytes());
    wave.extend_from_slice(&8000u32.to_le_bytes());
    wave.extend_from_slice(&16000u32.to_le_bytes());
    wave.extend_from_slice(&2u16.to_le_bytes());
    wave.extend_from_slice(&16u16.to_le_bytes());
    wave.extend_from_slice(b"data");
    wave.extend_from_slice(&1600u32.to_le_bytes());
    wave.extend_from_slice(&[0; 1600]);
    fs::write(&path, wave).unwrap();
    let song = library::scan_music_file(&path, &f.0.join("artwork")).unwrap();
    db::save_songs_to_db(&b.conn, &[song]).unwrap();
    let cover = f.0.join(format!("cover-{number}.png"));
    image::RgbaImage::from_pixel(16, 16, image::Rgba([number, 100, 200, 255]))
        .save(&cover)
        .unwrap();
    b.save_metadata(
        &serde_json::json!({"path":path,"title":format!("Track {number}"),
        "artist":"Artist","album_artist":"Artist","album":album,"genre":"Rock",
        "lyrics":"[00:01.00]Original lyrics","cover_to_embed":cover})
        .to_string(),
    )
    .unwrap();
    path
}

#[test]
fn collection_names_write_tags_preserve_track_covers_lyrics_and_playlist_membership() {
    let f = Fixture::new();
    let b = f.backend();
    let a = track(&b, &f, 1, "Album");
    let c = track(&b, &f, 2, "Album");
    let other = track(&b, &f, 3, "Other");
    let original = b.track(a.to_str().unwrap()).unwrap();
    let second_cover = b.track(c.to_str().unwrap()).unwrap().artwork_original;
    let playlist = db::create_playlist(&b.conn, "Keep", None).unwrap();
    db::add_to_playlist(&b.conn, playlist, original.id).unwrap();
    db::update_album_artwork(
        &b.conn,
        "Artist:Album",
        Some("album.png"),
        Some("album-small.png"),
    )
    .unwrap();
    b.operation(r#"{"action":"collection-edit","kind":"albums","key":"Album","secondary":"Artist","name":"Renamed"}"#).unwrap();
    assert_eq!(b.track(a.to_str().unwrap()).unwrap().album, "Renamed");
    assert_eq!(b.track(other.to_str().unwrap()).unwrap().album, "Other");
    let raw = library::scan_music_file(&a, &f.0.join("artwork")).unwrap();
    assert_eq!(raw.album, "Renamed");
    assert_eq!(raw.lyrics.as_deref(), Some("[00:01.00]Original lyrics"));
    assert_eq!(
        raw.artwork.as_deref(),
        Some(original.artwork_original.as_str())
    );
    assert_eq!(
        b.track(c.to_str().unwrap()).unwrap().artwork_original,
        second_cover
    );
    b.operation(
        r#"{"action":"collection-edit","kind":"artists","key":"Artist","name":"New artist"}"#,
    )
    .unwrap();
    let raw = library::scan_music_file(&a, &f.0.join("artwork")).unwrap();
    assert_eq!(raw.artist, "New artist");
    assert_eq!(raw.album_artist, "New artist");
    assert_eq!(
        db::get_playlist_export_songs(&b.conn, playlist)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(b.track(a.to_str().unwrap()).unwrap().id, original.id);
    assert!(b
        .groups("albums", "")
        .unwrap()
        .iter()
        .any(|g| g.key == "Renamed" && g.artwork == "album.png"));
    b.operation(r#"{"action":"collection-edit","kind":"genres","key":"Rock","name":"Pop"}"#)
        .unwrap();
    assert_eq!(
        library::scan_music_file(&a, &f.0.join("artwork"))
            .unwrap()
            .genre
            .as_deref(),
        Some("Pop")
    );
    drop(b);
    let reopened = f.backend();
    assert_eq!(
        reopened.track(a.to_str().unwrap()).unwrap().album,
        "Renamed"
    );
}

#[test]
fn collection_preflight_refuses_missing_and_read_only_sources_before_any_write() {
    let f = Fixture::new();
    let b = f.backend();
    let a = track(&b, &f, 1, "Album");
    let c = track(&b, &f, 2, "Album");
    let before = fs::read(&a).unwrap();
    let request = r#"{"action":"collection-edit","kind":"albums","key":"Album","secondary":"Artist","name":"Renamed"}"#;
    let mut permissions = fs::metadata(&c).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&c, permissions).unwrap();
    assert!(b.operation(request).unwrap_err().contains("read-only"));
    assert_eq!(fs::read(&a).unwrap(), before);
    let mut permissions = fs::metadata(&c).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(&c, permissions).unwrap();
    fs::remove_file(&c).unwrap();
    assert!(b.operation(request).unwrap_err().contains("unavailable"));
    assert_eq!(fs::read(&a).unwrap(), before);
    assert!(b.collection_overrides().unwrap().is_empty());
}

#[test]
fn collection_renames_keep_lyrics_and_refuse_stale_disk_tags() {
    let fixture = Fixture::new();
    let backend = fixture.backend();
    let path = track(&backend, &fixture, 1, "Original");
    let song = path.to_str().unwrap();
    let sidecar = path.with_extension("lrc");
    fs::write(&sidecar, "[00:00.00]Sidecar").unwrap();
    backend.operation(r#"{"action":"collection-edit","kind":"albums","key":"Original","secondary":"Artist","name":"Renamed"}"#).unwrap();
    fs::remove_file(sidecar).unwrap();
    assert_eq!(backend.lyrics(song).unwrap(), "[00:01.00]Original lyrics");

    let version = orca_core::atomic_file::FileVersion::read(&path)
        .unwrap()
        .token();
    library::update_collection_name_checked(&path, "albums", "Renamed", "New on disk", &version)
        .unwrap();
    let before = fs::read(&path).unwrap();
    assert!(backend.operation(r#"{"action":"collection-edit","kind":"albums","key":"Renamed","secondary":"Artist","name":"Stale edit"}"#).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn literal_comma_artist_keeps_one_card_and_its_portrait() {
    let fixture = Fixture::new();
    let backend = fixture.backend();
    track(&backend, &fixture, 1, "Original");
    db::update_artist_artwork(&backend.conn, "artist", Some("portrait.png"), None).unwrap();
    backend.operation(r#"{"action":"collection-edit","kind":"artists","key":"Artist","name":"Tyler, The Creator"}"#).unwrap();
    let groups = backend.groups("artists", "").unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].key, "Tyler, The Creator");
    assert_eq!(groups[0].artwork, "portrait.png");
}

#[test]
fn collection_renames_preserve_literal_album_names_and_retag_case_variants() {
    let f = Fixture::new();
    let b = f.backend();
    let path = track(&b, &f, 1, "Original");
    b.save_metadata(&serde_json::json!({"path":path,"title":"Track","artist":"Artist","album_artist":"artist","album":"Original"}).to_string()).unwrap();
    db::update_album_artwork(&b.conn, "artist:Original", Some("local.png"), None).unwrap();
    b.operation(r#"{"action":"collection-edit","kind":"artists","key":"Artist","name":"Updated"}"#)
        .unwrap();
    let song = b.track(path.to_str().unwrap()).unwrap();
    assert_eq!(song.album_artist, "Updated");
    assert!(b
        .groups("albums", "Original")
        .unwrap()
        .iter()
        .any(|group| group.artwork == "local.png"));
    b.operation(r#"{"action":"collection-edit","kind":"albums","key":"Original","secondary":"Updated","name":"Unknown"}"#).unwrap();
    assert_eq!(b.track(path.to_str().unwrap()).unwrap().album, "Unknown");
    assert!(b
        .operation(
            r#"{"action":"group-detail","kind":"albums","key":"Unknown","secondary":"Updated"}"#
        )
        .is_ok());
}

#[test]
fn album_rename_replaces_stale_destination_artwork_with_original_artwork() {
    let fixture = Fixture::new();
    let backend = fixture.backend();
    let path = track(&backend, &fixture, 1, "Original");
    for (album, cover) in [("Original", "original.png"), ("Destination", "stale.png")] {
        db::update_album_artwork(
            &backend.conn,
            &db::album_artwork_key("Artist", album),
            Some(cover),
            None,
        )
        .unwrap();
    }
    backend.operation(r#"{"action":"collection-edit","kind":"albums","key":"Original","secondary":"Artist","name":"Destination"}"#).unwrap();
    assert_eq!(
        library::scan_music_file(&path, &fixture.0.join("artwork"))
            .unwrap()
            .album,
        "Destination"
    );
    let covers = backend
        .conn
        .query_row(
            "SELECT COUNT(*), MIN(artwork_path) FROM album_artworks",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .unwrap();
    assert_eq!(covers, (1, "original.png".into()));
}

#[test]
fn artist_rename_rejects_case_insensitive_collisions_and_allows_case_only_changes() {
    let fixture = Fixture::new();
    let backend = fixture.backend();
    let original = track(&backend, &fixture, 1, "First");
    let other = track(&backend, &fixture, 2, "Second");
    backend.save_metadata(&serde_json::json!({
        "path":other,"title":"Second","artist":"target artist","album":"Second","album_artist":"target artist"
    }).to_string()).unwrap();
    let before = fs::read(&original).unwrap();
    let result = backend.operation(
        r#"{"action":"collection-edit","kind":"artists","key":"Artist","name":"TARGET ARTIST"}"#,
    );
    assert!(result.unwrap_err().contains("already exists"));
    assert_eq!(fs::read(&original).unwrap(), before);
    backend
        .operation(
            r#"{"action":"collection-edit","kind":"artists","key":"Artist","name":"ARTIST"}"#,
        )
        .unwrap();
    assert_eq!(
        backend.track(original.to_str().unwrap()).unwrap().artist,
        "ARTIST"
    );
}

#[test]
fn renaming_the_literal_unknown_genre_leaves_untagged_tracks_alone() {
    let fixture = Fixture::new();
    let backend = fixture.backend();
    let tagged = track(&backend, &fixture, 1, "Album");
    let untagged = track(&backend, &fixture, 2, "Album");
    let missing_tag = track(&backend, &fixture, 3, "Album");
    for (path, genre) in [
        (&tagged, Some("Unknown")),
        (&untagged, None),
        (&missing_tag, Some("")),
    ] {
        backend.save_metadata(&serde_json::json!({
            "path":path,"title":"Track","artist":"Artist","album":"Album","album_artist":"Artist","genre":genre
        }).to_string()).unwrap();
    }
    let card = backend.groups("genres", "").unwrap().pop().unwrap();
    assert_eq!(card.key, "Unknown");
    let query = types::Query {
        kind: "genres".into(),
        key: card.key,
        ..Default::default()
    };
    assert_eq!(card.count, 1);
    assert_eq!(backend.page(&query, 0, 10).unwrap().total, 1);
    let untagged_before = fs::read(&untagged).unwrap();
    let empty_before = fs::read(&missing_tag).unwrap();
    backend
        .operation(
            r#"{"action":"collection-edit","kind":"genres","key":"Unknown","name":"Experimental"}"#,
        )
        .unwrap();
    assert_eq!(
        backend.track(tagged.to_str().unwrap()).unwrap().genre,
        "Experimental"
    );
    assert_eq!(backend.statistics().unwrap().genres, 1);
    assert_eq!(fs::read(&untagged).unwrap(), untagged_before);
    assert_eq!(fs::read(&missing_tag).unwrap(), empty_before);
}
