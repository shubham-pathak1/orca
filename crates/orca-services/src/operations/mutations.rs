use super::{path_in_root, path_key};
use crate::{
    operation_types::{LibrarySource, OperationRequest, OperationResult, SourceRemoved, Sources},
    Backend,
};
use orca_core::db;
use serde_json::json;
use std::{fs, path::Path};

pub(super) fn run(
    backend: &Backend,
    operation: &OperationRequest,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<OperationResult, String> {
    let mut response = OperationResult::CollectionEdited;
    match operation {
        OperationRequest::CollectionEdit(edit) => {
            let identity = &edit.identity;
            let kind = identity.kind.as_str();
            let key = identity.key.as_str();
            if kind == "playlists"
                && key == "liked"
                && (edit.name.is_some() || edit.cover.is_none())
            {
                return Err("Only the Liked Songs cover can be changed".into());
            }
            let secondary = if kind == "folders" {
                ""
            } else {
                identity.secondary.as_str()
            };
            if kind == "folders" {
                backend.folder_group(key)?;
            } else if !backend
                .raw_groups(kind, "")?
                .iter()
                .any(|g| g.key == key && g.secondary == secondary)
            {
                return Err("Collection no longer exists".into());
            }
            let name = edit.name.as_deref().map(str::trim);
            if name.is_some_and(str::is_empty) {
                return Err("Please enter a name".into());
            }
            if kind == "folders" && name.is_some() {
                return Err("Folder names come from the directory. Change its cover here, or rename the directory in Explorer.".into());
            }
            // Validate and cache the image before updating names or settings.
            let cover = match edit.cover.as_deref() {
                Some("") => Some((String::new(), String::new())),
                Some(file) => {
                    image::image_dimensions(file)
                        .map_err(|e| format!("Could not read cover: {e}"))?;
                    let bytes = fs::read(file).map_err(|e| e.to_string())?;
                    let format = image::guess_format(&bytes).map_err(|e| e.to_string())?;
                    image::load_from_memory_with_format(&bytes, format)
                        .map_err(|e| format!("Could not decode cover: {e}"))?;
                    let paths = orca_core::artwork_cache::persist_artwork(
                        &backend.data_dir.join("artwork"),
                        &bytes,
                        Some(format.to_mime_type()),
                    )?;
                    Some((paths.full, paths.thumb))
                }
                None => None,
            };
            let mut overrides = backend.collection_overrides()?;
            let rename =
                name.filter(|name| *name != key && matches!(kind, "artists" | "albums" | "genres"));
            let new_key = rename.unwrap_or(key);
            let old_identity = json!([kind, key, secondary]).to_string();
            let new_identity = json!([kind, new_key, secondary]).to_string();
            let renamed_albums: Vec<(String, String)> = if kind == "artists" && rename.is_some() {
                let mut statement = backend
                    .conn
                    .prepare(
                        "SELECT DISTINCT album,album_artist FROM active_songs
                        WHERE trim(album_artist)=?1 COLLATE NOCASE AND id IN
                        (SELECT song_id FROM song_primary_artists WHERE name=?1 COLLATE NOCASE)",
                    )
                    .map_err(|e| e.to_string())?;
                let albums = statement
                    .query_map([key], |row| Ok((row.get(0)?, row.get(1)?)))
                    .map_err(|e| e.to_string())?;
                albums
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?
            } else {
                Vec::new()
            };
            if overrides
                .get(&old_identity)
                .is_some_and(|entry| !entry.is_object())
            {
                return Err("Invalid collection settings; the edit was not saved".into());
            }
            if let Some(name) = rename {
                if backend.raw_groups(kind, "")?.iter().any(|group| {
                    group.secondary == secondary
                        && group.key != key
                        && if kind == "artists" {
                            group.key.eq_ignore_ascii_case(name)
                        } else {
                            group.key == name
                        }
                }) {
                    return Err(
                        "A collection with this name already exists. Choose a different name."
                            .into(),
                    );
                }
                // Never move UI identity until all source-file writes succeed.
                super::collection_names::rename(backend, identity, name, stop)?;
                if let Some(entry) = overrides.remove(&old_identity) {
                    overrides.insert(new_identity.clone(), entry);
                }
                for (album, old_artist) in &renamed_albums {
                    if let Some(entry) = overrides
                        .get(&json!(["albums", album, old_artist]).to_string())
                        .cloned()
                    {
                        overrides
                            .entry(json!(["albums", album, new_key]).to_string())
                            .or_insert(entry);
                    }
                }
            }
            let entry = overrides.entry(new_identity).or_insert_with(|| json!({}));
            if !entry.is_object() {
                return Err("Invalid collection settings; the edit was not saved".into());
            }
            let tx = backend
                .conn
                .unchecked_transaction()
                .map_err(|e| e.to_string())?;
            if let Some(name) = name {
                if kind == "playlists" {
                    db::rename_playlist(&tx, key.parse().map_err(|_| "Invalid playlist")?, name)?;
                    entry.as_object_mut().unwrap().remove("name");
                } else {
                    entry.as_object_mut().unwrap().remove("name");
                }
            }
            if rename.is_some() {
                match kind {
                    "artists" => {
                        tx.execute(
                            "INSERT INTO artist_artworks(artist_name,artwork_path,artwork_thumb_path)
                             SELECT ?1,artwork_path,artwork_thumb_path FROM artist_artworks
                             WHERE artist_name=?2 COLLATE NOCASE
                             ORDER BY (artist_name=?2) DESC,artist_name LIMIT 1
                             ON CONFLICT(artist_name) DO UPDATE SET artwork_path=excluded.artwork_path,
                                 artwork_thumb_path=excluded.artwork_thumb_path",
                            [new_key, key],
                        )
                        .map_err(|e| e.to_string())?;
                        tx.execute("DELETE FROM artist_artworks WHERE artist_name=?1 COLLATE NOCASE AND artist_name!=?2", [key,new_key])
                            .map_err(|e| e.to_string())?;
                    }
                    "albums" => {
                        let old_album = db::album_artwork_key(secondary, key);
                        let new_album = db::album_artwork_key(secondary, new_key);
                        tx.execute(
                            "INSERT INTO album_artworks(album_key,artwork_path,artwork_thumb_path)
                             SELECT ?1,artwork_path,artwork_thumb_path FROM album_artworks WHERE album_key=?2
                             ON CONFLICT(album_key) DO UPDATE SET artwork_path=excluded.artwork_path,
                                 artwork_thumb_path=excluded.artwork_thumb_path",
                            [&new_album, &old_album],
                        )
                        .map_err(|e| e.to_string())?;
                        tx.execute(
                            "DELETE FROM album_artworks WHERE album_key=?1",
                            [&old_album],
                        )
                        .map_err(|e| e.to_string())?;
                    }
                    _ => {}
                }
            }
            for (album, old_artist) in renamed_albums {
                tx.execute("INSERT OR IGNORE INTO album_artworks(album_key,artwork_path,artwork_thumb_path) SELECT ?1,artwork_path,artwork_thumb_path FROM album_artworks WHERE album_key=?2",
                    [db::album_artwork_key(new_key, &album), db::album_artwork_key(&old_artist, &album)]).map_err(|e| e.to_string())?;
            }
            if let Some((full, thumb)) = cover {
                // Removal applies to fetched artwork too; an older database cover
                // must not reappear underneath an empty collection override.
                if full.is_empty() {
                    match kind {
                        "artists" => db::remove_artist_artwork(&tx, new_key)?,
                        "albums" => db::remove_album_artwork(
                            &tx,
                            &db::album_artwork_key(secondary, new_key),
                        )?,
                        _ => {}
                    }
                }
                entry["cover"] = json!(full);
                entry["thumb"] = json!(thumb);
            }
            db::set_setting(
                &tx,
                "collection_overrides",
                &serde_json::to_string(&overrides).map_err(|e| e.to_string())?,
            )?;
            tx.commit().map_err(|e| e.to_string())?;
        }
        OperationRequest::LibrarySources => {
            let index = db::get_song_path_index(&backend.conn)?;
            response = OperationResult::Sources(Sources {
                sources: backend
                    .statistics()?
                    .roots
                    .into_iter()
                    .map(|root| {
                        let available = Path::new(&root).is_dir();
                        let key = path_key(Path::new(&root));
                        let count = index
                            .iter()
                            .filter(|(path, _)| path_in_root(path, &key))
                            .count();
                        LibrarySource {
                            path: root,
                            available,
                            song_count: count,
                        }
                    })
                    .collect(),
            });
        }
        OperationRequest::RemoveSource { key } => {
            // Metadata saves validate membership and upsert the same song row.
            // Serialize removal with their entire read/write transaction.
            let _guard = crate::media::METADATA_SAVE_LOCK
                .lock()
                .map_err(|_| "Metadata save lock unavailable")?;
            if stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Relaxed)) {
                return Err("Library source removal cancelled".into());
            }
            let mut roots = backend.statistics()?.roots;
            let target = path_key(Path::new(key));
            if !roots.iter().any(|root| path_key(Path::new(root)) == target) {
                return Err("Folder is no longer part of the library".into());
            }
            roots.retain(|root| path_key(Path::new(root)) != target);
            let remaining: Vec<_> = roots.iter().map(|root| path_key(Path::new(root))).collect();
            let tx = backend
                .conn
                .unchecked_transaction()
                .map_err(|e| e.to_string())?;
            let mut removed = Vec::new();
            for (path, id) in db::get_song_path_index(&tx)? {
                if path_in_root(&path, &target)
                    && !remaining.iter().any(|root| path_in_root(&path, root))
                {
                    tx.execute("DELETE FROM playlist_songs WHERE song_id=?1", [id])
                        .map_err(|e| e.to_string())?;
                    db::delete_song_by_path(&tx, &path)?;
                    removed.push(path);
                }
            }
            let mut statement = tx
                .prepare("SELECT path FROM folder_rules")
                .map_err(|e| e.to_string())?;
            let rules = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| e.to_string())?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|e| e.to_string())?;
            drop(statement);
            for path in rules {
                if path_in_root(&path, &target)
                    && !remaining.iter().any(|root| path_in_root(&path, root))
                {
                    tx.execute("DELETE FROM folder_rules WHERE path=?1", [&path])
                        .map_err(|e| e.to_string())?;
                }
            }
            db::set_setting(
                &tx,
                "library_scan_roots",
                &serde_json::to_string(&roots).map_err(|e| e.to_string())?,
            )?;
            tx.commit().map_err(|e| e.to_string())?;
            response = OperationResult::SourceRemoved(SourceRemoved {
                removed_paths: removed,
            });
        }
        _ => return Err("Invalid mutations operation routing".into()),
    }
    Ok(response)
}
