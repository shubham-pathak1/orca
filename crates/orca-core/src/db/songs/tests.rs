use super::*;

struct Fixture {
    directory: PathBuf,
    connection: Option<Connection>,
}

impl Fixture {
    fn new() -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "orca-song-transactions-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let connection = super::super::init_db(directory.clone()).unwrap();
        Self {
            directory,
            connection: Some(connection),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        drop(self.connection.take());
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn song(path: &str) -> LocalSong {
    serde_json::from_value(serde_json::json!({
        "path": path, "title": path, "artist": "Artist",
        "album_artist": "Artist", "album": "Album", "duration": 1000
    }))
    .unwrap()
}

#[test]
fn a_buffered_scan_cannot_overwrite_newer_file_metadata() {
    let fixture = Fixture::new();
    let conn = fixture.connection.as_ref().unwrap();
    let path = fixture.directory.join("scan.wav");
    std::fs::write(&path, b"first").unwrap();
    let mut old = song(path.to_str().unwrap());
    let metadata = path.metadata().unwrap();
    old.modified_at = crate::scanner::modification_time(&metadata);
    old.file_size = Some(metadata.len());
    save_scanned_songs(conn, &[(old.clone(), None)], &[]).unwrap();

    std::fs::write(&path, b"longer edit").unwrap();
    let mut edit = old.clone();
    edit.title = "Edited title".into();
    let metadata = path.metadata().unwrap();
    edit.modified_at = crate::scanner::modification_time(&metadata);
    edit.file_size = Some(metadata.len());
    save_retagged_song(conn, &edit, false).unwrap();
    save_scanned_songs(conn, &[(old, None)], &[]).unwrap();
    assert_eq!(get_all_songs(conn).unwrap()[0].title, "Edited title");
}

#[test]
fn missing_legacy_song_preserves_its_like_and_playlist() {
    let fixture = Fixture::new();
    let conn = fixture.connection.as_ref().unwrap();
    let track = song("legacy.wav");
    save_songs_to_db(conn, std::slice::from_ref(&track)).unwrap();
    let id = conn
        .query_row(
            "SELECT id FROM songs WHERE path='legacy.wav' AND file_identity IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let playlist = crate::db::create_playlist(conn, "Preserve", None).unwrap();
    crate::db::add_to_playlist(conn, playlist, id).unwrap();
    crate::db::set_song_liked(conn, id, true).unwrap();
    reconcile_missing_song(conn, id).unwrap();
    assert!(conn
        .query_row(
            "SELECT scan_missing AND NOT library_visible FROM songs WHERE id=?1",
            [id],
            |row| row.get::<_, bool>(0)
        )
        .unwrap());
    save_scanned_songs(conn, &[(track, None)], &[]).unwrap();
    assert_eq!(
        crate::db::get_song_playlist_ids(conn, id).unwrap(),
        [playlist]
    );
    assert!(crate::db::is_song_liked(conn, id).unwrap());
    assert!(conn
        .query_row(
            "SELECT library_visible FROM songs WHERE id=?1",
            [id],
            |row| row.get::<_, bool>(0)
        )
        .unwrap());
}

#[test]
fn failed_batches_roll_back_and_leave_connection_reusable() {
    let fixture = Fixture::new();
    let conn = fixture.connection.as_ref().unwrap();
    save_songs_to_db(conn, &[song("original")]).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER reject_bad_song BEFORE INSERT ON songs
        WHEN NEW.path='bad' BEGIN SELECT RAISE(ABORT,'injected write failure'); END;",
    )
    .unwrap();
    let batch = [song("new"), song("bad")];
    for action in [0, 1, 2] {
        let result = match action {
            0 => save_songs_to_db(conn, &batch),
            1 => apply_song_changes(conn, &batch, &["original".into()]),
            _ => replace_songs_in_db(conn, &batch),
        };
        assert!(result.is_err());
        assert!(
            conn.is_autocommit(),
            "failed write must release its transaction"
        );
        let songs = get_all_songs(conn).unwrap();
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].path, "original");
    }
    save_songs_to_db(conn, &[song("recovered")]).unwrap();
    assert_eq!(get_all_songs(conn).unwrap().len(), 2);
}

#[test]
fn failed_removal_rolls_back_new_tracks_too() {
    let fixture = Fixture::new();
    let conn = fixture.connection.as_ref().unwrap();
    save_songs_to_db(conn, &[song("original")]).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER reject_removal BEFORE DELETE ON songs
        BEGIN SELECT RAISE(ABORT,'injected delete failure'); END;",
    )
    .unwrap();
    for replace in [false, true] {
        let result = if replace {
            replace_songs_in_db(conn, &[song("new")])
        } else {
            apply_song_changes(conn, &[song("new")], &["original".into()])
        };
        assert!(result.is_err());
        assert!(conn.is_autocommit());
        let songs = get_all_songs(conn).unwrap();
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].path, "original");
    }
}

#[test]
fn metadata_cache_failure_rolls_back_song_and_cover_changes() {
    let fixture = Fixture::new();
    let conn = fixture.connection.as_ref().unwrap();
    let mut original = song("original");
    original.title = "Before".into();
    save_songs_to_db(conn, &[original.clone()]).unwrap();
    super::super::set_lyrics(conn, "original", "Old lyrics").unwrap();
    conn.execute_batch("CREATE TRIGGER fail_edited_lyrics BEFORE INSERT ON lyrics BEGIN SELECT RAISE(ABORT,'injected lyrics failure'); END;").unwrap();
    let mut changed = original;
    changed.title = "After".into();
    assert!(save_edited_song(conn, &changed, "New lyrics", false, true).is_err());
    assert!(conn.is_autocommit());
    assert_eq!(get_all_songs(conn).unwrap()[0].title, "Before");
    assert_eq!(
        super::super::get_lyrics(conn, "original").unwrap(),
        "Old lyrics"
    );
    conn.execute_batch("DROP TRIGGER fail_edited_lyrics")
        .unwrap();
    save_edited_song(conn, &changed, "New lyrics", false, true).unwrap();
    assert_eq!(get_all_songs(conn).unwrap()[0].title, "After");
    assert_eq!(
        super::super::get_lyrics(conn, "original").unwrap(),
        "New lyrics"
    );
}
