//! Song persistence and incremental library changes.
use crate::library::LocalSong;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::path::{Path, PathBuf};

mod queries;
pub use queries::{get_all_songs, get_existing_songs_map, migrate_legacy_songs_if_needed};

pub fn save_songs_to_db(conn: &Connection, songs: &[LocalSong]) -> Result<(), String> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    for song in songs {
        upsert_song(&tx, song)?;
    }
    tx.commit().map_err(|e| e.to_string())
}

/// Save one scan batch and report the IDs retained for renamed files.
pub fn save_scanned_songs(
    conn: &Connection,
    songs: &[(LocalSong, Option<String>)],
    identities: &[(String, String)],
) -> Result<Vec<i64>, String> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|error| error.to_string())?;
    tx.pragma_update(None, "defer_foreign_keys", true)
        .map_err(|error| error.to_string())?;
    let mut renamed = Vec::new();
    for (song, identity) in songs {
        if let Some((modified, size)) = song.modified_at.zip(song.file_size) {
            let path = Path::new(&song.path);
            let current = path.metadata().ok().is_some_and(|metadata| {
                metadata.len() == size
                    && crate::scanner::modification_time(&metadata) == Some(modified)
                    && (identity.is_none()
                        || crate::scanner::file_identity(path, &metadata) == *identity)
            });
            if !current {
                continue;
            }
        }
        #[cfg(windows)]
        if let Some(id) = adopt_normalized_song_path(&tx, song)? {
            renamed.push(id);
        }
        if let Some(identity) = identity {
            if let Some(id) = adopt_renamed_song(&tx, song, identity)? {
                renamed.push(id);
            }
        }
        upsert_song(&tx, song)?;
        tx.execute(
            "UPDATE songs SET file_identity=?1, scan_missing=0, library_visible=1
             WHERE path=?2 AND (file_identity IS NOT ?1 OR scan_missing=1 OR library_visible=0)",
            params![identity, song.path],
        )
        .map_err(|error| error.to_string())?;
    }
    for (path, identity) in identities {
        tx.execute(
            "UPDATE songs SET file_identity=?1 WHERE path=?2 AND file_identity IS NULL",
            params![identity, path],
        )
        .map_err(|error| error.to_string())?;
    }
    tx.commit().map_err(|error| error.to_string())?;
    Ok(renamed)
}

#[cfg(windows)]
fn adopt_normalized_song_path(conn: &Connection, song: &LocalSong) -> Result<Option<i64>, String> {
    let key = crate::scanner::normalized_path_key(Path::new(&song.path));
    let previous = conn.query_row(
        "SELECT id,path FROM songs WHERE lower(replace(replace(path,char(92),'/'),'//?/',''))=?1 AND path!=?2",
        params![key,song.path],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
    ).optional().map_err(|e| e.to_string())?;
    if let Some((id, path)) = previous {
        rebase_song_path(conn, id, &path, &song.path)?;
        return Ok(Some(id));
    }
    Ok(None)
}

fn adopt_renamed_song(
    conn: &Connection,
    song: &LocalSong,
    identity: &str,
) -> Result<Option<i64>, String> {
    // Older rows stored whole seconds. The file identity and size still have to match.
    let previous = conn
        .query_row(
            "SELECT MIN(id), MIN(path) FROM songs
             WHERE file_identity=?1 AND (modified_at=?2 OR modified_at=?2/1000000000) AND file_size=?3
               AND NOT EXISTS(SELECT 1 FROM songs WHERE path=?4)
             HAVING COUNT(*)=1",
            params![identity, song.modified_at, song.file_size, song.path],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    let Some((id, old_path)) = previous else {
        return Ok(None);
    };
    // On Windows a case-only rename can leave the old spelling resolvable.
    let old_path_on_disk = Path::new(&old_path);
    let replaced_path = match old_path_on_disk.try_exists() {
        Ok(false) => true,
        Ok(true) if cfg!(windows) && old_path.eq_ignore_ascii_case(&song.path) => old_path_on_disk
            .canonicalize()
            .ok()
            .zip(Path::new(&song.path).canonicalize().ok())
            .is_some_and(|(old, new)| old.as_os_str() == new.as_os_str()),
        _ => false,
    };
    if !replaced_path {
        return Ok(None);
    }
    rebase_song_path(conn, id, &old_path, &song.path)?;
    Ok(Some(id))
}

pub fn rebase_song_path(
    conn: &Connection,
    id: i64,
    old_path: &str,
    new_path: &str,
) -> Result<(), String> {
    conn.execute(
        "UPDATE songs SET path=?1 WHERE id=?2",
        params![new_path, id],
    )
    .map_err(|error| error.to_string())?;
    conn.execute(
        "UPDATE waveforms SET song_path=?1 WHERE song_path=?2",
        params![new_path, old_path],
    )
    .map_err(|error| error.to_string())?;
    conn.execute(
        "UPDATE OR REPLACE lyrics SET song_path=?1 WHERE song_path=?2",
        params![new_path, old_path],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

/// A metadata save updates the song, explicit cover removal and lyrics cache together.
pub fn save_edited_song(
    conn: &Connection,
    song: &LocalSong,
    lyrics: &str,
    lyrics_removed: bool,
    cover_removed: bool,
) -> Result<(), String> {
    save_tagged_song(conn, song, Some((lyrics, lyrics_removed)), cover_removed)
}

pub fn save_retagged_song(
    conn: &Connection,
    song: &LocalSong,
    cover_removed: bool,
) -> Result<(), String> {
    save_tagged_song(conn, song, None, cover_removed)
}

fn save_tagged_song(
    conn: &Connection,
    song: &LocalSong,
    lyrics: Option<(&str, bool)>,
    cover_removed: bool,
) -> Result<(), String> {
    let path = Path::new(&song.path);
    let identity = path
        .metadata()
        .ok()
        .and_then(|metadata| crate::scanner::file_identity(path, &metadata));
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    upsert_song(&tx, song)?;
    tx.execute(
        "UPDATE songs SET file_identity=?1 WHERE path=?2 AND file_identity IS NOT ?1",
        params![identity, song.path],
    )
    .map_err(|error| error.to_string())?;
    if cover_removed {
        tx.execute("UPDATE songs SET artwork_url='DELETED',artwork_preview_url='DELETED',artwork_thumb_url='DELETED' WHERE path=?1", [&song.path]).map_err(|e| e.to_string())?;
    }
    if let Some((lyrics, removed)) = lyrics {
        super::set_lyrics_with_suppression(&tx, &song.path, lyrics, removed)?;
    }
    tx.commit().map_err(|e| e.to_string())
}

pub fn apply_song_changes(
    conn: &Connection,
    updated_songs: &[LocalSong],
    removed_paths: &[String],
) -> Result<(), String> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    for song in updated_songs {
        upsert_song(&tx, song)?;
    }
    for path in removed_paths {
        tx.execute("DELETE FROM songs WHERE path = ?1", params![path])
            .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

pub fn replace_songs_in_db(conn: &Connection, songs: &[LocalSong]) -> Result<(), String> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    for song in songs {
        upsert_song(&tx, song)?;
    }
    let scanned_paths = songs
        .iter()
        .map(|song| song.path.as_str())
        .collect::<std::collections::HashSet<_>>();
    let existing = {
        let mut stmt = tx
            .prepare("SELECT id, path FROM songs")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    for (song_id, path) in existing {
        if scanned_paths.contains(path.as_str()) {
            continue;
        }
        tx.execute(
            "DELETE FROM playlist_songs WHERE song_id = ?1",
            params![song_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM songs WHERE id = ?1", params![song_id])
            .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

fn upsert_song(conn: &Connection, song: &LocalSong) -> Result<(), String> {
    conn.execute(
        "INSERT INTO songs (id, title, artist, album_artist, album, year, track_number, disc_number, genre, path, duration, artwork_url, artwork_thumb_url, artwork_preview_url, lyrics, sample_rate, bitrate, bit_depth, format, modified_at, file_size, explicit_advisory, composer)
         VALUES ((SELECT max_id+1 FROM song_id_sequence), ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)
         ON CONFLICT DO UPDATE SET
             title = excluded.title,
             artist = excluded.artist,
             album_artist = excluded.album_artist,
             album = excluded.album,
             year = excluded.year,
             track_number = excluded.track_number,
             disc_number = excluded.disc_number,
             genre = excluded.genre,
             path = excluded.path,
             duration = excluded.duration,
             artwork_url = CASE WHEN songs.artwork_url='DELETED' AND excluded.artwork_url IS NULL THEN 'DELETED' ELSE excluded.artwork_url END,
             artwork_thumb_url = CASE WHEN songs.artwork_url='DELETED' AND excluded.artwork_url IS NULL THEN 'DELETED' ELSE excluded.artwork_thumb_url END,
             artwork_preview_url = CASE WHEN songs.artwork_url='DELETED' AND excluded.artwork_url IS NULL THEN 'DELETED' ELSE excluded.artwork_preview_url END,
             lyrics = excluded.lyrics,
             sample_rate = excluded.sample_rate,
             bitrate = excluded.bitrate,
             bit_depth = excluded.bit_depth,
             format = excluded.format,
             modified_at = excluded.modified_at,
             file_size = excluded.file_size,
             explicit_advisory = excluded.explicit_advisory,
             composer = excluded.composer",
        params![
            song.title,
            song.artist,
            song.album_artist,
            song.album,
            song.year,
            song.track_number,
            song.disc_number,
            song.genre,
            song.path,
            song.duration,
            song.artwork,
            song.artwork_thumb,
            song.artwork_preview,
            song.lyrics,
            song.sample_rate,
            song.bitrate,
            song.bit_depth,
            song.format,
            song.modified_at,
            song.file_size,
            song.explicit,
            song.composer
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn delete_song_by_path(conn: &Connection, path: &str) -> Result<(), String> {
    conn.execute("DELETE FROM songs WHERE path = ?1", params![path])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Retain collection links while another library root may still discover the file.
pub fn reconcile_missing_song(conn: &Connection, id: i64) -> Result<(), String> {
    let hidden = conn
        .execute(
            "UPDATE songs SET scan_missing=1, library_visible=0
         WHERE id=?1 AND (
             EXISTS(SELECT 1 FROM liked_songs WHERE song_id=?1)
             OR EXISTS(SELECT 1 FROM playlist_songs WHERE song_id=?1)
         )",
            [id],
        )
        .map_err(|error| error.to_string())?;
    if hidden == 0 {
        conn.execute("DELETE FROM songs WHERE id=?1", [id])
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
