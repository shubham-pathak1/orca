use rusqlite::{params, Connection, OptionalExtension};

pub fn get_setting(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        params![key],
        |row| row.get(0),
    )
    .ok()
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

pub fn get_lyrics(conn: &Connection, song_path: &str) -> Option<String> {
    conn.query_row(
        "SELECT lyrics_text FROM lyrics WHERE song_path = ?1",
        params![song_path],
        |row| row.get(0),
    )
    .ok()
}

pub fn get_edited_lyrics(conn: &Connection, song_path: &str) -> Option<String> {
    conn.query_row(
        "SELECT l.lyrics_text FROM lyrics l JOIN songs s ON s.path=l.song_path
         WHERE l.song_path=?1 AND l.edited=1 AND l.suppressed=0
             AND trim(l.lyrics_text)=trim(s.lyrics)",
        [song_path],
        |row| row.get(0),
    )
    .ok()
}

pub fn set_lyrics(conn: &Connection, song_path: &str, lyrics_text: &str) -> Result<(), String> {
    set_lyrics_with_suppression(conn, song_path, lyrics_text, false)
}

pub fn lyrics_suppressed(conn: &Connection, song_path: &str) -> bool {
    conn.query_row(
        "SELECT suppressed FROM lyrics WHERE song_path = ?1",
        params![song_path],
        |row| row.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

pub fn set_lyrics_with_suppression(
    conn: &Connection,
    song_path: &str,
    lyrics_text: &str,
    suppressed: bool,
) -> Result<(), String> {
    store_lyrics(conn, song_path, lyrics_text, suppressed, false)
}

pub(super) fn set_edited_lyrics(
    conn: &Connection,
    song_path: &str,
    lyrics_text: &str,
    suppressed: bool,
) -> Result<(), String> {
    store_lyrics(conn, song_path, lyrics_text, suppressed, true)
}

fn store_lyrics(
    conn: &Connection,
    song_path: &str,
    lyrics_text: &str,
    suppressed: bool,
    edited: bool,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO lyrics (song_path, lyrics_text, suppressed, edited) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(song_path) DO UPDATE SET lyrics_text = excluded.lyrics_text,
             suppressed = excluded.suppressed, edited = excluded.edited",
        params![song_path, lyrics_text, suppressed, edited],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

pub fn get_cached_waveform(
    conn: &Connection,
    song_path: &str,
    buckets: usize,
    source_version: &str,
) -> Result<Option<Vec<f32>>, String> {
    let peaks: Option<String> = conn
        .query_row(
            "SELECT peaks FROM waveforms WHERE song_path = ?1 AND buckets = ?2 AND source_version = ?3",
            params![song_path, buckets as i64, source_version],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| error.to_string())?;

    Ok(peaks.map(|value| {
        value
            .split(',')
            .filter_map(|peak| peak.parse::<f32>().ok())
            .collect()
    }))
}

pub fn save_waveform(
    conn: &Connection,
    song_path: &str,
    buckets: usize,
    peaks: &[f32],
    source_version: &str,
) -> Result<(), String> {
    let serialized_peaks = peaks
        .iter()
        .map(|peak| peak.to_string())
        .collect::<Vec<_>>()
        .join(",");

    conn.execute(
        "INSERT INTO waveforms (song_path, buckets, peaks, source_version)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(song_path, buckets) DO UPDATE SET
             peaks = excluded.peaks, source_version = excluded.source_version",
        params![song_path, buckets as i64, serialized_peaks, source_version],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}
