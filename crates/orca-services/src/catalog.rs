//! Catalog queries, collection identity and artwork selection. SQL input stays bound.
use super::{types, Backend};
use orca_core::db;
use rusqlite::params;
const TRACK_COLUMNS: &str = "s.id,s.path,s.title,s.artist,s.album,s.album_artist,
    COALESCE(s.genre,''),s.duration,CASE WHEN s.artwork_url='DELETED' THEN '' ELSE COALESCE(NULLIF(s.artwork_preview_url,''),NULLIF(s.artwork_url,''),(SELECT NULLIF(artwork_path,'DELETED') FROM album_artworks WHERE album_key=album_artwork_key(s.album_artist,s.album)),'') END,
    CASE WHEN s.artwork_url='DELETED' THEN '' ELSE COALESCE(NULLIF(s.artwork_thumb_url,''),NULLIF(s.artwork_preview_url,''),NULLIF(s.artwork_url,''),(SELECT COALESCE(NULLIF(artwork_thumb_path,'DELETED'),NULLIF(artwork_path,'DELETED')) FROM album_artworks WHERE album_key=album_artwork_key(s.album_artist,s.album)),'') END,
    COALESCE(s.format,''),COALESCE(s.sample_rate,0),COALESCE(s.bitrate,0),COALESCE(s.track_number,0),
    CASE WHEN s.artwork_url='DELETED' THEN '' ELSE COALESCE(NULLIF(s.artwork_url,''),NULLIF(s.artwork_preview_url,''),(SELECT NULLIF(artwork_path,'DELETED') FROM album_artworks WHERE album_key=album_artwork_key(s.album_artist,s.album)),'') END,
    COALESCE(s.explicit_advisory,0),EXISTS(SELECT 1 FROM liked_songs l WHERE l.song_id=s.id),COALESCE(s.bit_depth,0)";

pub(super) struct GroupCacheEntry {
    pub(super) revision: (i64, i64),
    pub(super) groups: Vec<types::Group>,
}

mod groups;

fn read_track(row: &rusqlite::Row<'_>) -> rusqlite::Result<types::Track> {
    let format: String = row.get(10)?;
    let rate: u32 = row.get(11)?;
    let bitrate: u32 = row.get(12)?;
    let mut quality = vec![format];
    if rate > 0 {
        quality.push(format!("{} kHz", rate as f64 / 1000.0));
    }
    if bitrate > 0 {
        quality.push(format!("{bitrate} kbps"));
    }
    Ok(types::Track {
        id: row.get(0)?,
        path: row.get(1)?,
        title: row.get(2)?,
        artist: row.get(3)?,
        album: row.get(4)?,
        album_artist: row.get(5)?,
        genre: row.get(6)?,
        duration_ms: row.get(7)?,
        artwork: row.get(8)?,
        artwork_thumb: row.get(9)?,
        artwork_original: row.get(14)?,
        explicit: row.get(15)?,
        liked: row.get(16)?,
        bit_depth: row.get(17)?,
        quality: quality.join(" | "),
        track_number: row.get(13)?,
    })
}

// User input is always bound. Only allowlisted SQL identifiers are interpolated.
pub(super) fn predicate(kind: &str) -> &'static str {
    match kind {
        "artists" => "s.id IN (SELECT song_id FROM song_primary_artists WHERE name=?2 COLLATE NOCASE)",
        "albums" => "s.album = ?2 AND s.album_artist = ?3",
        "composers" => "trim(s.composer)=?2",
        "years" => "s.year>0 AND CAST(s.year AS TEXT)=?2",
        "genres" => "s.genre = ?2",
        "folders" if cfg!(windows) => "replace(s.path,char(92),'/') >= (rtrim(replace(?2,char(92),'/'),'/') || '/') COLLATE NOCASE AND replace(s.path,char(92),'/') < (rtrim(replace(?2,char(92),'/'),'/') || '0') COLLATE NOCASE",
        "folders" => "s.path >= (rtrim(?2,'/') || '/') COLLATE BINARY AND s.path < (rtrim(?2,'/') || '0') COLLATE BINARY",
        "playlists" => {
            "((?2='liked' AND s.id IN (SELECT song_id FROM liked_songs)) OR (?2!='liked' AND s.id IN (SELECT song_id FROM playlist_songs WHERE playlist_id = CAST(?2 AS INTEGER))))"
        }
        _ => "1=1",
    }
}

fn search_pattern(search: &str) -> String {
    format!(
        "%{}%",
        search
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}
fn query_filter(query: &types::Query) -> String {
    let search = if query.search.trim().is_empty() {
        "?1 IS NOT NULL"
    } else {
        "(orca_lower(s.title) LIKE orca_lower(?1) ESCAPE '\\'
          OR orca_lower(s.artist) LIKE orca_lower(?1) ESCAPE '\\'
          OR orca_lower(s.album) LIKE orca_lower(?1) ESCAPE '\\'
          OR orca_lower(s.format) LIKE orca_lower(?1) ESCAPE '\\')"
    };
    format!(
        "{search} AND ({}) AND (?2 IS NOT NULL AND ?3 IS NOT NULL)",
        predicate(&query.kind)
    )
}

impl Backend {
    pub fn group_exists(&self, kind: &str, key: &str, secondary: &str) -> Result<bool, String> {
        if kind == "artists" {
            db::refresh_artist_index(&self.conn)?;
        }
        if kind == "folders" {
            return self.folder_exists(key);
        }
        if kind == "playlists" {
            if key == "liked" {
                return Ok(true);
            }
            let Ok(id) = key.parse::<i64>() else {
                return Ok(false);
            };
            return self
                .conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM playlists WHERE id=?1)",
                    [id],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string());
        }
        if !matches!(
            kind,
            "artists" | "albums" | "genres" | "composers" | "years"
        ) {
            return Ok(false);
        }
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM active_songs s WHERE {} AND (?3 IS NOT NULL) LIMIT 1)",
            predicate(kind)
        );
        self.conn
            .query_row(&sql, params!["", key, secondary], |row| row.get(0))
            .map_err(|error| error.to_string())
    }
    pub fn locate(&self, query: &types::Query, letter: &str) -> Result<u32, String> {
        if query.kind == "artists" {
            db::refresh_artist_index(&self.conn)?;
        }
        let (column, descending) = sort_column(&query.sort);
        if column == "s.duration" || query.sort == "recent" || letter == "#" {
            // Keep the displayed ordering and find the first matching title in it.
            let label = if column == "s.duration" || query.sort == "recent" {
                "s.title"
            } else {
                column
            };
            let sql=format!("WITH ranked AS (SELECT {label} AS label,ROW_NUMBER() OVER (ORDER BY {})-1 AS position FROM active_songs s WHERE {}) SELECT COALESCE(MIN(position),0) FROM ranked WHERE upper(substr(label,1,1))=?4 OR (?4='#' AND upper(substr(label,1,1)) NOT BETWEEN 'A' AND 'Z')",query_order(query),query_filter(query));
            return self
                .conn
                .query_row(
                    &sql,
                    params![
                        search_pattern(query.search.trim()),
                        query.key,
                        query.secondary,
                        letter
                    ],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string());
        }
        let boundary = if descending {
            format!("upper(substr({column},1,1)) > ?4 COLLATE NOCASE")
        } else {
            format!("{column} < ?4 COLLATE NOCASE")
        };
        let sql = format!(
            "SELECT COUNT(*) FROM active_songs s WHERE {} AND ({boundary})",
            query_filter(query)
        );
        self.conn
            .query_row(
                &sql,
                params![
                    search_pattern(query.search.trim()),
                    query.key,
                    query.secondary,
                    letter
                ],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())
    }
    pub fn context_paths(&self, query: &types::Query) -> Result<Vec<String>, String> {
        Ok(self
            .context_entries(query)?
            .into_iter()
            .map(|(_, path)| path)
            .collect())
    }

    pub fn context_entries(&self, query: &types::Query) -> Result<Vec<(i64, String)>, String> {
        if query.kind == "artists" {
            db::refresh_artist_index(&self.conn)?;
        }
        let filter = query_filter(query);
        let sql = format!(
            "SELECT s.id, s.path FROM active_songs s WHERE {filter} ORDER BY {}",
            query_order(query)
        );
        let mut stmt = self.conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![
                    search_pattern(query.search.trim()),
                    query.key,
                    query.secondary
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn context_paths_limited(
        &self,
        query: &types::Query,
        limit: u32,
    ) -> Result<Vec<String>, String> {
        if query.kind == "artists" {
            db::refresh_artist_index(&self.conn)?;
        }
        let sql = format!(
            "SELECT s.path FROM active_songs s WHERE {} ORDER BY {} LIMIT ?4",
            query_filter(query),
            query_order(query)
        );
        let mut stmt = self.conn.prepare(&sql).map_err(|error| error.to_string())?;
        let rows = stmt
            .query_map(
                params![
                    search_pattern(query.search.trim()),
                    query.key,
                    query.secondary,
                    limit
                ],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    }

    /// Playback order uses compact database IDs. The UI never needs to hold
    /// or serialize every file path in a large collection.
    pub fn context_ids(&self, query: &types::Query) -> Result<Vec<i64>, String> {
        if query.kind == "artists" {
            db::refresh_artist_index(&self.conn)?;
        }
        let sql = format!(
            "SELECT s.id FROM active_songs s WHERE {} ORDER BY {}",
            query_filter(query),
            query_order(query)
        );
        let mut stmt = self.conn.prepare(&sql).map_err(|e| e.to_string())?;
        let ids = stmt
            .query_map(
                params![
                    search_pattern(query.search.trim()),
                    query.key,
                    query.secondary
                ],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(ids)
    }

    /// Resolve one visible page from a previously ordered ID snapshot. Missing
    /// rows retain their slots until the next library revision refreshes it.
    pub fn tracks_by_ids(&self, ids: &[i64]) -> Result<Vec<types::Track>, String> {
        use rusqlite::OptionalExtension;
        let mut statement = self
            .conn
            .prepare_cached(&format!(
                "SELECT {TRACK_COLUMNS} FROM active_songs s WHERE s.id=?1"
            ))
            .map_err(|error| error.to_string())?;
        ids.iter()
            .map(|id| {
                statement
                    .query_row([id], read_track)
                    .optional()
                    .map(|track| track.unwrap_or_default())
                    .map_err(|error| error.to_string())
            })
            .collect()
    }

    pub fn path_for_id(&self, id: i64) -> Result<Option<String>, String> {
        use rusqlite::OptionalExtension;
        self.conn
            .query_row("SELECT path FROM active_songs WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|e| e.to_string())
    }

    pub fn id_for_path(&self, path: &str) -> Result<Option<i64>, String> {
        use rusqlite::OptionalExtension;
        self.conn
            .query_row("SELECT id FROM active_songs WHERE path=?1", [path], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|e| e.to_string())
    }

    pub fn ids_for_paths(&self, paths: &[String]) -> Result<Vec<i64>, String> {
        use rusqlite::OptionalExtension;
        let mut lookup = self
            .conn
            .prepare_cached("SELECT id FROM active_songs WHERE path=?1")
            .map_err(|error| error.to_string())?;
        let mut ids = Vec::with_capacity(paths.len());
        for path in paths {
            if let Some(id) = lookup
                .query_row([path], |row| row.get(0))
                .optional()
                .map_err(|error| error.to_string())?
            {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    pub fn page(
        &self,
        query: &types::Query,
        offset: u32,
        limit: u32,
    ) -> Result<types::Page, String> {
        if query.kind == "artists" {
            db::refresh_artist_index(&self.conn)?;
        }
        let filter = query_filter(query);
        let search = search_pattern(query.search.trim());
        let total = self
            .conn
            .query_row(
                &format!("SELECT COUNT(*) FROM active_songs s WHERE {filter}"),
                params![search, query.key, query.secondary],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        let tracks = self.page_tracks(query, offset, limit)?;
        Ok(types::Page {
            total,
            offset,
            tracks,
        })
    }

    /// Fetch visible rows without waiting for collection counts or navigation IDs.
    pub fn page_tracks(
        &self,
        query: &types::Query,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<types::Track>, String> {
        if query.kind == "artists" {
            db::refresh_artist_index(&self.conn)?;
        }
        let filter = query_filter(query);
        let search = search_pattern(query.search.trim());
        let order = query_order(query);
        // Select page IDs before resolving artwork fallback subqueries. Deep
        // offsets must not assemble every skipped track's media presentation.
        let sql = format!("SELECT {TRACK_COLUMNS} FROM active_songs s JOIN (SELECT s.id FROM active_songs s WHERE {filter} ORDER BY {order} LIMIT ?4 OFFSET ?5) page ON page.id=s.id ORDER BY {order}");
        let mut stmt = self.conn.prepare(&sql).map_err(|e| e.to_string())?;
        let tracks = stmt
            .query_map(
                params![
                    search,
                    query.key,
                    query.secondary,
                    limit.clamp(1, 256),
                    offset
                ],
                read_track,
            )
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(tracks)
    }

    pub fn track(&self, path: &str) -> Result<types::Track, String> {
        self.conn
            .query_row(
                &format!("SELECT {TRACK_COLUMNS} FROM active_songs s WHERE s.path=?1"),
                [path],
                read_track,
            )
            .map_err(|e| e.to_string())
    }

    pub fn statistics(&self) -> Result<types::Statistics, String> {
        // Separate counts can use their covering indexes instead of scanning
        // wide song rows for a combined metadata aggregate.
        let songs = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM songs INDEXED BY idx_active_id WHERE library_visible=1",
                [],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        let albums = self.conn.query_row("SELECT COUNT(*) FROM (SELECT 1 FROM songs INDEXED BY idx_active_album_summary WHERE library_visible=1 GROUP BY album_artist,album)", [], |row| row.get(0)).map_err(|error| error.to_string())?;
        let genres = self.conn.query_row("SELECT COUNT(DISTINCT genre) FROM songs INDEXED BY idx_active_genre WHERE library_visible=1 AND genre!=''", [], |row| row.get(0)).map_err(|error| error.to_string())?;
        db::refresh_artist_index(&self.conn)?;
        let artists = self.conn.query_row("SELECT COUNT(DISTINCT pa.name COLLATE NOCASE) FROM song_primary_artists pa JOIN songs s INDEXED BY idx_active_id ON s.id=pa.song_id WHERE s.library_visible=1", [], |row| row.get(0)).map_err(|error| error.to_string())?;
        let playlists = self
            .conn
            .query_row("SELECT COUNT(*) FROM playlists", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        let roots = self.library_roots()?;
        Ok(types::Statistics {
            songs,
            artists,
            albums,
            genres,
            playlists,
            roots,
        })
    }
}

// Explicit table sorts override collection order; legacy preferences keep natural
// album tracks, playlist positions and folder paths until a header is activated.
fn sort_column(sort: &str) -> (&'static str, bool) {
    let field = sort
        .strip_suffix("-asc")
        .or_else(|| sort.strip_suffix("-desc"))
        .unwrap_or(sort);
    let column = match field {
        "artist" => "s.artist",
        "album" => "s.album",
        "duration" => "s.duration",
        _ => "s.title",
    };
    (column, sort.ends_with("-desc"))
}

fn query_order(query: &types::Query) -> String {
    let (column, descending) = sort_column(&query.sort);
    let explicit = matches!(
        query.sort.as_str(),
        "title-asc"
            | "title-desc"
            | "artist-asc"
            | "artist-desc"
            | "album-asc"
            | "album-desc"
            | "duration-asc"
            | "duration-desc"
    );
    if explicit {
        let direction = if descending { "DESC" } else { "ASC" };
        return if column == "s.title" {
            format!("s.title COLLATE NOCASE {direction},s.id {direction}")
        } else {
            format!("{column} COLLATE NOCASE {direction},s.title COLLATE NOCASE {direction},s.id {direction}")
        };
    }
    if query.kind == "folders" {
        return if cfg!(windows) {
            "replace(s.path,char(92),'/') COLLATE NOCASE,s.id"
        } else {
            "s.path COLLATE BINARY,s.id"
        }
        .into();
    }
    // Songs have no insertion timestamp; IDs retain their insertion order.
    if query.sort == "recent" && query.kind.is_empty() {
        return "s.id DESC".into();
    }
    match query.kind.as_str() {
        "albums" => "COALESCE(NULLIF(s.disc_number,0),1),NULLIF(s.track_number,0) IS NULL,NULLIF(s.track_number,0),s.title COLLATE NOCASE,s.id".into(),
        "playlists" if query.key == "liked" => "(SELECT l.liked_at FROM liked_songs l WHERE l.song_id=s.id) DESC,s.id DESC".into(),
        "playlists" => "(SELECT ps.position FROM playlist_songs ps WHERE ps.playlist_id=CAST(?2 AS INTEGER) AND ps.song_id=s.id),s.id".into(),
        _ if column == "s.title" => "s.title COLLATE NOCASE,s.id".into(),
        _ => format!("{column} COLLATE NOCASE,s.title COLLATE NOCASE,s.id"),
    }
}
