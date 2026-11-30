use crate::{
    operation_types::{
        AlbumDetail, CollectionDetail, CollectionIdentity, CollectionKind, OperationRequest,
        OperationResult, QueueSong, Songs,
    },
    Backend,
};
use orca_core::db;
use rusqlite::OptionalExtension;
use serde_json::json;

pub(super) fn run(
    backend: &Backend,
    operation: &OperationRequest,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<OperationResult, String> {
    if stop.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
        return Err("Operation cancelled".into());
    }
    let mut response;
    match operation {
        OperationRequest::ArtistDetail { key, .. } => {
            db::refresh_artist_index(&backend.conn)?;
            let key = key.as_str();
            let mut statement = backend
                .conn
                .prepare("SELECT s.duration,s.album_artist,s.album,
                    COALESCE(NULLIF(NULLIF(s.artwork_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_preview_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_thumb_url,'DELETED'),''),NULLIF(NULLIF(awa.artwork_path,'DELETED'),'')),
                    COALESCE(NULLIF(NULLIF(s.artwork_thumb_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_preview_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_url,'DELETED'),''),NULLIF(NULLIF(awa.artwork_thumb_path,'DELETED'),''))
                    FROM active_songs s LEFT JOIN album_artworks awa ON awa.album_key=album_artwork_key(s.album_artist,s.album)
                    WHERE s.id IN (SELECT song_id FROM song_primary_artists WHERE name=?1 COLLATE NOCASE) ORDER BY s.id")
                .map_err(|e| e.to_string())?;
            let rows = statement
                .query_map([key], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            let mut count = 0_i64;
            let mut duration = 0_i64;
            let mut memberships = std::collections::HashSet::new();
            let mut song_artwork = None;
            let mut song_thumb = None;
            for row in rows {
                let (song_duration, album_artist, album, cover, thumb) =
                    row.map_err(|e| e.to_string())?;
                count += 1;
                duration += song_duration;
                memberships.insert((album_artist, album));
                if song_artwork.is_none() {
                    song_artwork = cover;
                }
                if song_thumb.is_none() {
                    song_thumb = thumb;
                }
            }
            if count == 0 {
                return Err("Artist not found".into());
            }
            let mut albums = Vec::new();
            for (artist, title) in memberships {
                albums.extend(db::get_album_collection(
                    &backend.conn,
                    Some(&title),
                    &artist,
                )?);
            }
            albums.sort_by_key(|album| album.title.to_lowercase());
            let portrait = backend.conn.query_row(
                "SELECT NULLIF(NULLIF(artwork_path,'DELETED'),''),NULLIF(NULLIF(artwork_thumb_path,'DELETED'),'')
                 FROM artist_artworks WHERE artist_name=?1 COLLATE NOCASE
                 ORDER BY (artist_name=?1) DESC, artist_name LIMIT 1",
                [key], |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?))
            ).optional().map_err(|error| error.to_string())?;
            let (portrait_full, portrait_thumb) = portrait.unwrap_or_default();
            let artwork = portrait_full
                .or(portrait_thumb)
                .or(song_artwork)
                .or(song_thumb);
            let backdrop = backend.small_artwork(artwork.as_deref())?;
            response = OperationResult::Detail(CollectionDetail {
                year: None,
                identity: CollectionIdentity {
                    kind: CollectionKind::Artists,
                    key: key.into(),
                    secondary: String::new(),
                },
                title: key.into(),
                artwork,
                backdrop,
                count: count.max(0) as u64,
                duration: duration.max(0) as u64,
                album_count: albums.len() as u64,
                albums: albums.into_iter().map(album_detail).collect(),
            });
        }
        OperationRequest::CollectionPreview(preview) => {
            let identity = &preview.identity;
            let detail = if identity.kind == crate::operation_types::CollectionKind::Artists {
                OperationRequest::ArtistDetail {
                    key: identity.key.clone(),
                    secondary: identity.secondary.clone(),
                }
            } else {
                OperationRequest::GroupDetail(identity.clone())
            };
            let OperationResult::Detail(mut response) = run(backend, &detail, stop)? else {
                return Err("Expected collection detail".into());
            };
            let overridden = backend
                .collection_overrides()?
                .get(&json!([identity.kind.as_str(), identity.key, identity.secondary]).to_string())
                .is_some_and(|entry| {
                    entry.get("cover").is_some()
                        && (identity.kind != crate::operation_types::CollectionKind::Albums
                            || entry["cover"]
                                .as_str()
                                .is_some_and(|cover| !cover.is_empty()))
                });
            if identity.kind == crate::operation_types::CollectionKind::Albums && !overridden {
                use rusqlite::OptionalExtension;
                let artwork: Option<String> = backend.conn.query_row(
                    "SELECT COALESCE(NULLIF(a.artwork_path,'DELETED'),NULLIF(s.artwork_url,''),NULLIF(s.artwork_preview_url,''),NULLIF(s.artwork_thumb_url,'')) AS cover FROM active_songs s LEFT JOIN album_artworks a ON a.album_key=album_artwork_key(s.album_artist,s.album) WHERE s.album=?1 AND s.album_artist=?2 AND cover IS NOT NULL ORDER BY s.disc_number,s.track_number,s.id LIMIT 1",
                    rusqlite::params![identity.key, identity.secondary], |row| row.get(0),
                ).optional().map_err(|error| error.to_string())?;
                response.artwork = artwork;
            }
            return Ok(OperationResult::Detail(response));
        }
        OperationRequest::GroupDetail(identity) => {
            let kind = identity.kind.as_str();
            let key = identity.key.as_str();
            let secondary = identity.secondary.as_str();
            let mut year = None;
            let (title, artwork, albums) = match kind {
                "folders" => {
                    let selected = backend.folder_group(key)?;
                    (
                        selected.title,
                        Some(selected.artwork).filter(|cover| !cover.is_empty()),
                        Vec::new(),
                    )
                }
                "albums" => {
                    let all = db::get_album_collection(&backend.conn, None, secondary)?;
                    let selected = all
                        .iter()
                        .find(|a| a.title == key && a.artist == secondary)
                        .ok_or_else(|| "Album not found".to_string())?;
                    year = selected.year;
                    let artwork = selected.artwork.clone();
                    let related: Vec<_> = all
                        .into_iter()
                        .filter(|a| a.artist == secondary && a.title != key)
                        .collect();
                    (key.to_string(), artwork, related)
                }
                "composers" | "years" => {
                    let sql=format!("SELECT COALESCE(NULLIF(NULLIF(s.artwork_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_preview_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_thumb_url,'DELETED'),''),NULLIF(NULLIF(awa.artwork_path,'DELETED'),'')) FROM active_songs s LEFT JOIN album_artworks awa ON awa.album_key=album_artwork_key(s.album_artist,s.album) WHERE ({}) AND ?1 IS NOT NULL AND ?3 IS NOT NULL ORDER BY s.disc_number,s.track_number,s.id LIMIT 1",crate::catalog::predicate(kind));
                    let artwork = backend
                        .conn
                        .query_row(&sql, rusqlite::params!["", key, ""], |row| {
                            row.get::<_, Option<String>>(0)
                        })
                        .optional()
                        .map_err(|error| error.to_string())?
                        .ok_or_else(|| "Collection not found".to_string())?;
                    (key.to_owned(), artwork, Vec::new())
                }
                "genres" => {
                    let selected = db::get_genres(&backend.conn)?
                        .into_iter()
                        .find(|g| g.name == key)
                        .ok_or_else(|| "Genre not found".to_string())?;
                    (selected.name, selected.song_artwork, Vec::new())
                }
                "playlists" => {
                    if key == "liked" {
                        let liked = db::liked_songs_summary(&backend.conn)?;
                        (
                            "Liked Songs".into(),
                            Some(liked.artwork).filter(|art| !art.is_empty()),
                            Vec::new(),
                        )
                    } else {
                        let playlist_id = key.parse::<i64>().map_err(|_| "Invalid playlist id")?;
                        let selected = db::get_playlists(&backend.conn)?
                            .into_iter()
                            .find(|p| p.id == playlist_id)
                            .ok_or_else(|| "Playlist not found".to_string())?;
                        let artwork = backend.playlist_artwork(playlist_id, selected.cover_path)?;
                        (selected.name, artwork, Vec::new())
                    }
                }
                _ => return Err("Unknown detail type".into()),
            };
            let sql = format!("SELECT COUNT(*),COALESCE(SUM(s.duration),0) FROM active_songs s WHERE ({}) AND (?3 IS NOT NULL)", crate::catalog::predicate(kind));
            let (count, duration): (i64, i64) = if kind == "folders" {
                backend.folder_totals(key)?
            } else {
                backend
                    .conn
                    .query_row(&sql, rusqlite::params!["", key, secondary], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })
                    .map_err(|e| e.to_string())?
            };
            let backdrop = backend.small_artwork(artwork.as_deref())?;
            response = OperationResult::Detail(CollectionDetail {
                year,
                identity: identity.clone(),
                title,
                artwork,
                backdrop,
                count: count.max(0) as u64,
                duration: duration.max(0) as u64,
                album_count: 0,
                albums: albums.into_iter().map(album_detail).collect(),
            });
        }
        OperationRequest::ArtistQueue { .. } | OperationRequest::GroupQueue(_) => {
            let (kind, key, secondary) = match operation {
                OperationRequest::ArtistQueue { key, secondary } => ("artists", key, secondary),
                OperationRequest::GroupQueue(identity) => {
                    (identity.kind.as_str(), &identity.key, &identity.secondary)
                }
                _ => unreachable!(),
            };
            if ![
                "artists",
                "albums",
                "genres",
                "playlists",
                "folders",
                "composers",
                "years",
            ]
            .contains(&kind)
            {
                return Err("Unknown queue group type".into());
            }
            let query = crate::types::Query {
                kind: kind.into(),
                key: key.clone(),
                secondary: secondary.clone(),
                sort: "title".into(),
                ..Default::default()
            };
            let mut songs = Vec::new();
            let mut offset = 0;
            loop {
                let page = backend.page(&query, offset, 512)?;
                if page.tracks.is_empty() {
                    break;
                }
                offset += page.tracks.len() as u32;
                songs.extend(page.tracks.into_iter().map(|s| QueueSong {
                    id: s.id,
                    path: s.path,
                    title: s.title,
                    artist: s.artist,
                    album: s.album,
                    album_artist: s.album_artist,
                    artwork: s.artwork_thumb,
                    duration: s.duration_ms,
                }));
                if offset >= page.total {
                    break;
                }
            }
            response = OperationResult::Songs(Songs { songs });
        }
        _ => return Err("Invalid catalog operation routing".into()),
    }

    let detail_identity = match operation {
        OperationRequest::ArtistDetail { key, secondary } => {
            Some(("artists", key.as_str(), secondary.as_str()))
        }
        OperationRequest::GroupDetail(identity) => Some((
            identity.kind.as_str(),
            identity.key.as_str(),
            identity.secondary.as_str(),
        )),
        _ => None,
    };
    if let (OperationResult::Detail(detail), Some((kind, key, secondary))) = (
        &mut response,
        detail_identity.filter(|(kind, _, _)| *kind != "folders"),
    ) {
        let overrides = backend.collection_overrides()?;
        if let Some(entry) = overrides.get(&json!([kind, key, secondary]).to_string()) {
            if let Some(name) = entry["name"].as_str() {
                detail.title = name.into();
            }
            if let Some(cover) = entry["cover"].as_str().filter(|cover| {
                !(matches!(kind, "albums" | "artists" | "folders")
                    || kind == "playlists" && key == "liked")
                    || !cover.is_empty()
            }) {
                detail.artwork = Some(cover.into());
                detail.backdrop = entry["thumb"].as_str().map(str::to_owned);
            }
        }
    }
    if let OperationResult::Detail(detail) = &mut response {
        let overrides = backend.collection_overrides()?;
        for album in &mut detail.albums {
            let key = album.title.clone();
            let artist = album.artist.clone();
            album.navigation_title = key.clone();
            if let Some(entry) = overrides.get(&json!(["albums", key, artist]).to_string()) {
                if let Some(name) = entry["name"].as_str() {
                    album.title = name.into();
                }
                if let Some(cover) = entry["cover"].as_str().filter(|cover| !cover.is_empty()) {
                    album.artwork = Some(cover.into());
                }
            }
        }
    }
    Ok(response)
}

fn album_detail(album: db::AlbumEntry) -> AlbumDetail {
    AlbumDetail {
        year: album.year,
        navigation_title: album.title.clone(),
        key: album.key,
        title: album.title,
        artist: album.artist,
        artwork: album.artwork,
        artwork_thumb: album.artwork_thumb,
        song_count: album.song_count.max(0) as u32,
        duration: album.duration.max(0) as u64,
    }
}
