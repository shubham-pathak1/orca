//! Read song metadata and import legacy song records.
use super::*;

pub fn get_all_songs(conn: &Connection) -> Result<Vec<LocalSong>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT s.id, s.title, s.artist, s.album_artist, s.album, s.year, s.track_number, s.disc_number,
                    s.genre, s.path, s.duration,
                    CASE WHEN s.artwork_url='DELETED' THEN NULL ELSE COALESCE(s.artwork_url, awa.artwork_path) END,
                    CASE WHEN s.artwork_url='DELETED' THEN NULL ELSE COALESCE(s.artwork_thumb_url, awa.artwork_thumb_path) END,
                    CASE WHEN s.artwork_url='DELETED' THEN NULL ELSE COALESCE(s.artwork_preview_url, awa.artwork_path) END,
                    s.lyrics, s.sample_rate, s.bitrate, s.bit_depth, s.format, s.modified_at, s.file_size, s.explicit_advisory, s.composer
             FROM songs s
             LEFT JOIN album_artworks awa ON awa.album_key=CASE
                WHEN instr(s.album_artist, ':')>0 OR instr(s.album, ':')>0
                THEN hex(s.album_artist) || '|' || hex(s.album)
                ELSE s.album_artist || ':' || s.album END"
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok(LocalSong {
                id: Some(row.get(0)?),
                title: row.get(1)?,
                artist: row.get(2)?,
                album_artist: row.get(3)?,
                album: row.get(4)?,
                year: row.get(5)?,
                track_number: row.get(6)?,
                disc_number: row.get(7)?,
                genre: row.get(8)?,
                path: row.get(9)?,
                duration: row.get(10)?,
                artwork: row.get(11)?,
                artwork_thumb: row.get(12)?,
                artwork_preview: row.get(13)?,
                lyrics: row.get(14)?,
                sample_rate: row.get(15)?,
                bitrate: row.get(16)?,
                bit_depth: row.get(17)?,
                format: row.get(18)?,
                modified_at: row.get(19)?,
                file_size: row.get(20)?,
                explicit: row.get(21)?,
                composer: row.get(22)?,
            })
        })
        .map_err(|e| e.to_string())?;

    let mut songs = Vec::new();
    for row in rows {
        songs.push(row.map_err(|e| e.to_string())?);
    }
    Ok(songs)
}

pub fn get_existing_songs_map(
    conn: &Connection,
) -> Result<std::collections::HashMap<String, (i64, u64, LocalSong)>, String> {
    let songs = get_all_songs(conn)?;
    let mut map = std::collections::HashMap::new();
    for song in songs {
        let mtime = song.modified_at.unwrap_or(0);
        let size = song.file_size.unwrap_or(0);
        map.insert(song.path.clone(), (mtime, size, song));
    }
    Ok(map)
}

pub fn migrate_legacy_songs_if_needed(
    conn: &Connection,
    legacy_app_data_dir: PathBuf,
) -> Result<usize, String> {
    let legacy_db_path = legacy_app_data_dir.join("orca.db");
    if !legacy_db_path.exists() {
        return Ok(0);
    }

    let current_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM songs", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if current_count > 0 {
        return Ok(0);
    }

    let legacy_conn = Connection::open(legacy_db_path).map_err(|e| e.to_string())?;
    let legacy_has_songs_table: i64 = legacy_conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'songs'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if legacy_has_songs_table == 0 {
        return Ok(0);
    }

    let mut stmt = legacy_conn
        .prepare("SELECT title, artist, path, duration, artwork_url FROM songs")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok(LocalSong {
                path: row.get(2)?,
                title: row.get(0)?,
                artist: row.get(1)?,
                album_artist: row.get(1)?,
                album: "Unknown Album".to_string(),
                year: None,
                track_number: None,
                disc_number: None,
                genre: None,
                explicit: None,
                composer: None,
                duration: row.get(3)?,
                artwork: row.get(4)?,
                artwork_thumb: None,
                artwork_preview: None,
                lyrics: None,
                sample_rate: None,
                bitrate: None,
                bit_depth: None,
                format: None,
                id: None,
                modified_at: None,
                file_size: None,
            })
        })
        .map_err(|e| e.to_string())?;

    let mut imported = 0usize;
    for row in rows {
        let song = row.map_err(|e| e.to_string())?;
        upsert_song(conn, &song)?;
        imported += 1;
    }

    Ok(imported)
}
