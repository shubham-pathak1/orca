use std::collections::HashMap;

use rusqlite::{params, Connection};

#[derive(Clone, serde::Serialize)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    pub cover_path: Option<String>,
    pub song_count: i64,
}

pub struct PlaylistSongExport {
    pub path: String,
    pub title: String,
    pub artist: String,
    pub duration: u32,
}

pub fn create_playlist(
    conn: &Connection,
    name: &str,
    cover_path: Option<&str>,
) -> Result<i64, String> {
    conn.execute(
        "INSERT INTO playlists (name, cover_path) VALUES (?1, ?2)",
        params![name, cover_path],
    )
    .map_err(|error| error.to_string())?;
    Ok(conn.last_insert_rowid())
}

pub fn update_playlist_cover(
    conn: &Connection,
    playlist_id: i64,
    cover_path: Option<&str>,
) -> Result<(), String> {
    conn.execute(
        "UPDATE playlists SET cover_path = ?1 WHERE id = ?2",
        params![cover_path, playlist_id],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

pub fn get_playlists(conn: &Connection) -> Result<Vec<Playlist>, String> {
    let mut statement = conn
        .prepare(
            "SELECT p.id, p.name, p.cover_path, COUNT(DISTINCT s.id) AS song_count
             FROM playlists p
             LEFT JOIN playlist_songs ps ON p.id = ps.playlist_id
             LEFT JOIN active_songs s ON s.id = ps.song_id
             GROUP BY p.id
             ORDER BY p.created_at DESC",
        )
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([], |row| {
            Ok(Playlist {
                id: row.get(0)?,
                name: row.get(1)?,
                cover_path: row.get(2)?,
                song_count: row.get(3)?,
            })
        })
        .map_err(|error| error.to_string())?;

    rows.map(|row| row.map_err(|error| error.to_string()))
        .collect()
}

pub fn add_to_playlist(conn: &Connection, playlist_id: i64, song_id: i64) -> Result<(), String> {
    add_playlist_member(conn, playlist_id, song_id, false)
}

pub fn add_imported_playlist_member(
    conn: &Connection,
    playlist_id: i64,
    song_id: i64,
) -> Result<(), String> {
    add_playlist_member(conn, playlist_id, song_id, true)
}

fn add_playlist_member(
    conn: &Connection,
    playlist_id: i64,
    song_id: i64,
    include_missing: bool,
) -> Result<(), String> {
    let changed = conn.execute(
        "INSERT INTO playlist_songs (playlist_id, song_id, position)
         SELECT ?1, ?2, (SELECT COALESCE(MAX(position), -1) + 1 FROM playlist_songs WHERE playlist_id=?1)
         FROM songs WHERE id=?2 AND (library_visible=1 OR (?3 AND scan_missing=1))
         AND NOT EXISTS(SELECT 1 FROM playlist_songs WHERE playlist_id=?1 AND song_id=?2)",
        params![playlist_id, song_id, include_missing],
    )
    .map_err(|error| error.to_string())?;
    if changed == 0 {
        let visible: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM songs WHERE id=?1 AND (library_visible=1 OR (?2 AND scan_missing=1)))",
                params![song_id, include_missing],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        if !visible {
            return Err("Song is no longer in the library".into());
        }
    }
    Ok(())
}

pub fn remove_from_playlist(
    conn: &Connection,
    playlist_id: i64,
    song_id: i64,
) -> Result<(), String> {
    remove_many_from_playlist(conn, playlist_id, &[song_id])
}

pub fn remove_many_from_playlist(
    conn: &Connection,
    playlist_id: i64,
    song_ids: &[i64],
) -> Result<(), String> {
    let transaction = conn
        .unchecked_transaction()
        .map_err(|error| error.to_string())?;
    ensure_playlist(&transaction, playlist_id)?;
    {
        let mut statement = transaction
            .prepare("DELETE FROM playlist_songs WHERE playlist_id = ?1 AND song_id = ?2")
            .map_err(|error| error.to_string())?;
        for song_id in song_ids {
            statement
                .execute(params![playlist_id, song_id])
                .map_err(|error| error.to_string())?;
        }
    }
    transaction.commit().map_err(|error| error.to_string())
}

pub fn get_playlist_song_ids(conn: &Connection, playlist_id: i64) -> Result<Vec<i64>, String> {
    let mut statement = conn
        .prepare("SELECT song_id FROM playlist_songs WHERE playlist_id = ?1 GROUP BY song_id ORDER BY MIN(position),song_id")
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map(params![playlist_id], |row| row.get(0))
        .map_err(|error| error.to_string())?;

    rows.map(|row| row.map_err(|error| error.to_string()))
        .collect()
}

pub fn get_song_playlist_ids(conn: &Connection, song_id: i64) -> Result<Vec<i64>, String> {
    let mut statement = conn
        .prepare("SELECT DISTINCT playlist_id FROM playlist_songs WHERE song_id = ?1")
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map(params![song_id], |row| row.get(0))
        .map_err(|error| error.to_string())?;
    rows.map(|row| row.map_err(|error| error.to_string()))
        .collect()
}

pub fn get_song_path_index(conn: &Connection) -> Result<HashMap<String, i64>, String> {
    song_path_index(conn, "SELECT id, path FROM songs")
}

pub fn get_playlist_import_path_index(conn: &Connection) -> Result<HashMap<String, i64>, String> {
    song_path_index(
        conn,
        "SELECT id, path FROM songs WHERE library_visible=1 OR scan_missing=1",
    )
}

fn song_path_index(conn: &Connection, sql: &str) -> Result<HashMap<String, i64>, String> {
    let mut statement = conn.prepare(sql).map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(1)?, row.get::<_, i64>(0)?))
        })
        .map_err(|error| error.to_string())?;

    rows.map(|row| row.map_err(|error| error.to_string()))
        .collect()
}

pub fn get_playlist_export_songs(
    conn: &Connection,
    playlist_id: i64,
) -> Result<Vec<PlaylistSongExport>, String> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|error| error.to_string())?;
    ensure_playlist(&tx, playlist_id)?;
    let mut statement = tx
        .prepare(
            "SELECT s.path, s.title, s.artist, s.duration
             FROM playlist_songs ps
             INNER JOIN songs s ON s.id = ps.song_id
             WHERE ps.playlist_id = ?1 AND (s.library_visible=1 OR s.scan_missing=1)
             GROUP BY s.id
             ORDER BY MIN(ps.position),s.id",
        )
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map(params![playlist_id], |row| {
            Ok(PlaylistSongExport {
                path: row.get(0)?,
                title: row.get(1)?,
                artist: row.get(2)?,
                duration: row.get(3)?,
            })
        })
        .map_err(|error| error.to_string())?;

    rows.map(|row| row.map_err(|error| error.to_string()))
        .collect()
}

pub fn delete_playlist(conn: &Connection, playlist_id: i64) -> Result<(), String> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|error| error.to_string())?;
    tx.execute(
        "DELETE FROM playlist_songs WHERE playlist_id = ?1",
        params![playlist_id],
    )
    .map_err(|error| error.to_string())?;
    tx.execute("DELETE FROM playlists WHERE id = ?1", params![playlist_id])
        .map_err(|error| error.to_string())?;
    tx.commit().map_err(|error| error.to_string())
}

pub fn rename_playlist(conn: &Connection, playlist_id: i64, new_name: &str) -> Result<(), String> {
    let changed = conn
        .execute(
            "UPDATE playlists SET name = ?1 WHERE id = ?2",
            params![new_name, playlist_id],
        )
        .map_err(|error| error.to_string())?;
    if changed == 0 {
        Err("Playlist no longer exists".into())
    } else {
        Ok(())
    }
}

fn ensure_playlist(conn: &Connection, id: i64) -> Result<(), String> {
    let exists = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM playlists WHERE id=?1)",
            [id],
            |row| row.get::<_, bool>(0),
        )
        .map_err(|error| error.to_string())?;
    if exists {
        Ok(())
    } else {
        Err("Playlist no longer exists".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_playlist_deletion_keeps_its_members() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE playlists(id INTEGER PRIMARY KEY);
             CREATE TABLE playlist_songs(playlist_id INTEGER, song_id INTEGER);
             INSERT INTO playlists VALUES(1);
             INSERT INTO playlist_songs VALUES(1,11);
             CREATE TRIGGER reject_delete BEFORE DELETE ON playlists BEGIN
                 SELECT RAISE(ABORT, 'injected failure');
             END;",
        )
        .unwrap();
        assert!(delete_playlist(&conn, 1).is_err());
        assert_eq!(
            conn.query_row("SELECT song_id FROM playlist_songs", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            11
        );
    }
}
