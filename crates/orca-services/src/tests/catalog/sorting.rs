use super::*;

#[test]
fn pages_filter_literal_search_and_distinguish_album_artists() {
    let f = Fixture::new();
    let b = f.backend();
    seed(&b);
    let q = types::Query {
        search: "%".into(),
        ..Default::default()
    };
    let page = b.page(&q, 0, 128).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.tracks[0].path, "一.wav");
    let q = types::Query {
        kind: "albums".into(),
        key: "Shared".into(),
        secondary: "B".into(),
        ..Default::default()
    };
    assert_eq!(b.page(&q, 0, 128).unwrap().tracks[0].path, "two.wav");
    assert_eq!(b.statistics().unwrap().albums, 3);
    assert_eq!(
        b.page(&types::Query::default(), 1, 1).unwrap().tracks.len(),
        1
    );
    assert!(b
        .page(&types::Query::default(), 999, 128)
        .unwrap()
        .tracks
        .is_empty());
}

#[test]
fn recently_added_library_orders_newest_ids_first() {
    let f = Fixture::new();
    let b = f.backend();
    seed(&b);
    let page = b
        .page(
            &types::Query {
                sort: "recent".into(),
                ..Default::default()
            },
            0,
            128,
        )
        .unwrap();
    assert!(page.tracks.len() > 1);
    assert!(page.tracks.windows(2).all(|pair| pair[0].id > pair[1].id));
}

#[test]
fn album_pages_follow_track_numbers_instead_of_library_sort() {
    let f = Fixture::new();
    let b = f.backend();
    seed(&b);
    b.conn
        .execute(
            "UPDATE songs SET album='Solo',track_number=1 WHERE path='two.wav'",
            [],
        )
        .unwrap();
    b.conn
        .execute("UPDATE songs SET track_number=2 WHERE path='three.wav'", [])
        .unwrap();
    b.conn
        .execute("UPDATE songs SET album_artist='A' WHERE path='two.wav'", [])
        .unwrap();
    let query = types::Query {
        kind: "albums".into(),
        key: "Solo".into(),
        secondary: "A".into(),
        sort: "title".into(),
        ..Default::default()
    };
    let page = b.page(&query, 0, 128).unwrap();
    assert_eq!(page.tracks[0].path, "two.wav");
    assert_eq!(page.tracks[0].track_number, 1);
    assert_eq!(page.tracks[1].track_number, 2);
}

#[test]
fn table_sorts_are_numeric_stable_and_shared_by_pages_and_playback() {
    let fixture = Fixture::new();
    let backend = fixture.backend();
    backend
        .conn
        .execute_batch(
            "INSERT INTO songs(path,title,artist,album,album_artist,duration,track_number) VALUES
        ('a.flac','Alpha','Zulu','One','Band',600000,3),
        ('b.flac','beta','Alpha','One','Band',9000,1),
        ('c.flac','Beta','Alpha','One','Band',100000,2);",
        )
        .unwrap();
    for (sort, expected) in [
        ("title-asc", ["a.flac", "b.flac", "c.flac"]),
        ("title-desc", ["c.flac", "b.flac", "a.flac"]),
        ("artist-asc", ["b.flac", "c.flac", "a.flac"]),
        ("artist-desc", ["a.flac", "c.flac", "b.flac"]),
        ("album-asc", ["a.flac", "b.flac", "c.flac"]),
        ("album-desc", ["c.flac", "b.flac", "a.flac"]),
        ("duration-asc", ["b.flac", "c.flac", "a.flac"]),
        ("duration-desc", ["a.flac", "c.flac", "b.flac"]),
    ] {
        for kind in ["", "albums", "genres", "playlists"] {
            backend
                .conn
                .execute("UPDATE songs SET genre='Genre'", [])
                .unwrap();
            backend.conn.execute_batch("INSERT OR IGNORE INTO playlists(id,name) VALUES(1,'List'); INSERT OR IGNORE INTO playlist_songs(playlist_id,song_id,position) SELECT 1,id,id FROM songs;").unwrap();
            let mut query = types::Query {
                sort: sort.into(),
                kind: kind.into(),
                ..Default::default()
            };
            match kind {
                "albums" => {
                    query.key = "One".into();
                    query.secondary = "Band".into();
                }
                "genres" => query.key = "Genre".into(),
                "playlists" => query.key = "1".into(),
                _ => {}
            }
            let paths = backend.context_paths(&query).unwrap();
            assert_eq!(paths, expected, "{kind}: {sort}");
            let ids = backend.context_ids(&query).unwrap();
            for index in 0..3 {
                let page = backend.page(&query, index as u32, 1).unwrap();
                assert_eq!(page.tracks[0].path, expected[index]);
                assert_eq!(page.tracks[0].id, ids[index]);
            }
        }
    }
    let mut query = types::Query {
        sort: "title-desc".into(),
        ..Default::default()
    };
    assert_eq!(backend.locate(&query, "B").unwrap(), 0);
    assert_eq!(backend.locate(&query, "A").unwrap(), 2);
    query.sort = "artist-asc".into();
    assert_eq!(backend.locate(&query, "Z").unwrap(), 2);
    backend.conn.execute_batch("INSERT INTO songs(path,title,artist,duration) VALUES ('symbol.flac','#Intro','Band',1000),('unicode.flac',char(22812),'Band',1000);").unwrap();
    query.sort = "title-desc".into();
    assert_eq!(backend.locate(&query, "#").unwrap(), 0);
    query.sort = "title-asc".into();
    assert_eq!(backend.locate(&query, "#").unwrap(), 0);
    backend
        .conn
        .execute("DELETE FROM songs WHERE path='symbol.flac'", [])
        .unwrap();
    assert_eq!(backend.locate(&query, "#").unwrap(), 3);
}

#[test]
fn folder_header_sort_overrides_paths_without_changing_default_order() {
    let fixture = Fixture::new();
    let backend = fixture.backend();
    backend
        .conn
        .execute_batch(
            "INSERT INTO songs(path,title,artist,duration) VALUES
        ('Music/a.flac','Zulu','Band',1000),('Music/b.flac','Alpha','Band',2000);",
        )
        .unwrap();
    let mut query = types::Query {
        kind: "folders".into(),
        key: "Music".into(),
        sort: "title".into(),
        ..Default::default()
    };
    assert_eq!(
        backend.context_paths(&query).unwrap(),
        ["Music/a.flac", "Music/b.flac"]
    );
    query.sort = "title-asc".into();
    assert_eq!(
        backend.context_paths(&query).unwrap(),
        ["Music/b.flac", "Music/a.flac"]
    );
}

#[test]
fn duration_and_recent_alphabet_jumps_find_titles_without_changing_sort_order() {
    let f = Fixture::new();
    let b = f.backend();
    for (path, title, duration) in [
        ("first", "Zulu", 1000),
        ("second", "Alpha", 2000),
        ("third", "Beta", 3000),
    ] {
        b.conn.execute("INSERT INTO songs(path,title,artist,album_artist,album,duration) VALUES(?1,?2,'Artist','Artist','Album',?3)",params![path,title,duration]).unwrap();
    }
    for (sort, expected) in [("duration-asc", 1), ("duration-desc", 1)] {
        let query = types::Query {
            sort: sort.into(),
            ..Default::default()
        };
        assert_eq!(b.locate(&query, "A").unwrap(), expected);
    }
    let query = types::Query {
        sort: "recent".into(),
        ..Default::default()
    };
    let paths = b.context_paths(&query).unwrap();
    let expected = paths.iter().position(|path| path == "first").unwrap() as u32;
    assert_eq!(b.locate(&query, "Z").unwrap(), expected);
}
