use super::{search_pattern, types, Backend, GroupCacheEntry};
use orca_core::db;

fn artist_override_key(key: &str) -> Option<String> {
    let [kind, name, secondary]: [String; 3] = serde_json::from_str(key).ok()?;
    (kind == "artists" && secondary.is_empty()).then(|| name.to_ascii_lowercase())
}

fn filter_groups(mut groups: Vec<types::Group>, search: &str) -> Vec<types::Group> {
    let search = search.to_lowercase();
    groups.retain(|group| {
        group.title.to_lowercase().contains(&search)
            || group.subtitle.to_lowercase().contains(&search)
    });
    groups
}

impl Backend {
    pub fn groups(&self, kind: &str, search: &str) -> Result<Vec<types::Group>, String> {
        if kind == "folders" {
            return self.folder_groups("", search);
        }
        let revision = self.group_revision()?;
        if let Some(cached) = self.group_cache.borrow().get(kind) {
            if cached.revision == revision {
                return Ok(filter_groups(cached.groups.clone(), search));
            }
        }
        let mut groups = self.raw_groups(kind, "")?;
        let overrides = self.collection_overrides()?;
        let artist_overrides: std::collections::HashMap<_, _> = overrides
            .iter()
            .filter_map(|(key, value)| artist_override_key(key).map(|key| (key, value)))
            .collect();
        for group in &mut groups {
            let key = serde_json::json!([kind, group.key, group.secondary]).to_string();
            let entry = overrides.get(&key).or_else(|| {
                if kind == "artists" {
                    artist_overrides
                        .get(&group.key.to_ascii_lowercase())
                        .copied()
                } else {
                    None
                }
            });
            if let Some(entry) = entry {
                if let Some(name) = entry["name"].as_str() {
                    group.title = name.into();
                }
                if let Some(cover) = entry["cover"].as_str().filter(|cover| {
                    !(matches!(kind, "albums" | "artists")
                        || kind == "playlists" && group.key == "liked")
                        || !cover.is_empty()
                }) {
                    group.artwork = cover.into();
                    group.artwork_tiles.clear();
                }
            }
        }
        if kind == "years" {
            groups.sort_by_key(|group| {
                std::cmp::Reverse(group.key.parse::<i32>().unwrap_or_default())
            });
        } else {
            groups.sort_by_key(|g| {
                (
                    kind == "playlists" && g.key != "liked",
                    g.title.to_lowercase(),
                )
            });
        }
        if self.group_revision()? == revision {
            self.group_cache.borrow_mut().insert(
                kind.into(),
                GroupCacheEntry {
                    revision,
                    groups: groups.clone(),
                },
            );
        }
        Ok(filter_groups(groups, search))
    }
    pub(crate) fn group_revision(&self) -> Result<(i64, i64), String> {
        let local = self
            .conn
            .query_row("SELECT total_changes()", [], |row| row.get(0))
            .map_err(|error| error.to_string())?;
        let external = self
            .conn
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .map_err(|error| error.to_string())?;
        Ok((local, external))
    }
    pub(crate) fn collection_overrides(
        &self,
    ) -> Result<serde_json::Map<String, serde_json::Value>, String> {
        let text =
            db::get_setting(&self.conn, "collection_overrides").unwrap_or_else(|| "{}".into());
        serde_json::from_str(&text).map_err(|e| format!("Invalid collection settings: {e}"))
    }
    pub(crate) fn clear_collection_cover_override(
        &self,
        kind: &str,
        key: &str,
        secondary: &str,
    ) -> Result<(), String> {
        let mut overrides = self.collection_overrides()?;
        let exact = serde_json::json!([kind, key, secondary]).to_string();
        let mut changed = false;
        for (stored, value) in &mut overrides {
            if stored == &exact
                || (kind == "artists"
                    && artist_override_key(stored)
                        .is_some_and(|name| name.eq_ignore_ascii_case(key)))
            {
                if let Some(entry) = value.as_object_mut() {
                    changed |= entry.remove("cover").is_some();
                    changed |= entry.remove("thumb").is_some();
                }
            }
        }
        if changed {
            db::set_setting(
                &self.conn,
                "collection_overrides",
                &serde_json::to_string(&overrides).map_err(|e| e.to_string())?,
            )?;
        }
        Ok(())
    }
    pub(crate) fn raw_groups(&self, kind: &str, search: &str) -> Result<Vec<types::Group>, String> {
        let search_lower = search.to_lowercase();
        // Honor saved cover overrides and explicit artwork removals.
        if kind == "artists" {
            return Ok(db::get_artists(&self.conn)?
                .into_iter()
                .filter(|a| a.name.to_lowercase().contains(&search_lower))
                .map(|a| types::Group {
                    year: None,
                    key: a.name.clone(),
                    secondary: String::new(),
                    title: a.name,
                    subtitle: format!("{} songs", a.song_count),
                    artwork: a
                        .artwork
                        .or(a.artwork_thumb)
                        .or(a.song_artwork_preview)
                        .or(a.song_artwork)
                        .or(a.song_artwork_thumb)
                        .unwrap_or_default(),
                    count: a.song_count as u32,
                    artwork_tiles: Vec::new(),
                })
                .collect());
        }
        if kind == "composers" || kind == "years" {
            // Only allowlisted expressions enter SQL; all user input remains bound.
            let column = if kind == "years" {
                "CAST(s.year AS TEXT)"
            } else {
                "trim(s.composer)"
            };
            let valid = if kind == "years" {
                "s.year>0"
            } else {
                "NULLIF(trim(s.composer),'') IS NOT NULL"
            };
            let order = if kind == "years" {
                "CAST(label AS INTEGER) DESC"
            } else {
                "label COLLATE NOCASE"
            };
            let sql = format!("SELECT {column} AS label,COUNT(*),MIN(COALESCE(NULLIF(NULLIF(s.artwork_thumb_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_preview_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_url,'DELETED'),''))) FROM active_songs s WHERE {valid} GROUP BY {column} ORDER BY {order}");
            let mut statement = self.conn.prepare(&sql).map_err(|error| error.to_string())?;
            let rows = statement
                .query_map([], |row| {
                    let title: String = row.get(0)?;
                    let count: u32 = row.get(1)?;
                    Ok(types::Group {
                        year: None,
                        key: title.clone(),
                        secondary: String::new(),
                        title,
                        subtitle: format!("{count} {}", if count == 1 { "song" } else { "songs" }),
                        count,
                        artwork: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        artwork_tiles: vec![],
                    })
                })
                .map_err(|error| error.to_string())?;
            return rows
                .filter_map(|row| match row {
                    Ok(group) if group.title.to_lowercase().contains(&search_lower) => {
                        Some(Ok(group))
                    }
                    Ok(_) => None,
                    Err(error) => Some(Err(error.to_string())),
                })
                .collect();
        }
        if kind == "albums" {
            return Ok(db::get_albums(&self.conn)?
                .into_iter()
                .filter(|a| {
                    a.title.to_lowercase().contains(&search_lower)
                        || a.artist.to_lowercase().contains(&search_lower)
                })
                .map(|a| types::Group {
                    year: a.year,
                    key: a.title.clone(),
                    secondary: a.artist.clone(),
                    title: a.title,
                    subtitle: a.artist,
                    artwork: a.artwork.or(a.artwork_thumb).unwrap_or_default(),
                    count: a.song_count as u32,
                    artwork_tiles: Vec::new(),
                })
                .collect());
        }
        if kind == "genres" {
            let mut tiles = self.conn.prepare(
                "SELECT COALESCE(artwork_preview_url,artwork_thumb_url,artwork_url) AS cover FROM active_songs WHERE genre=?1 AND COALESCE(artwork_preview_url,artwork_thumb_url,artwork_url) IS NOT NULL GROUP BY cover ORDER BY MIN(title) COLLATE NOCASE LIMIT 4")
                .map_err(|e| e.to_string())?;
            return db::get_genres(&self.conn)?
                .into_iter()
                .filter(|g| g.name.to_lowercase().contains(&search_lower))
                .map(|g| {
                    let mut artwork_tiles = tiles
                        .query_map([&g.name], |row| row.get::<_, String>(0))
                        .map_err(|e| e.to_string())?
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|e| e.to_string())?;
                    if artwork_tiles.is_empty() {
                        if let Some(path) = &g.song_artwork {
                            artwork_tiles.push(path.clone());
                        }
                    }
                    Ok(types::Group {
                        year: None,
                        key: g.name.clone(),
                        secondary: String::new(),
                        title: g.name,
                        subtitle: format!("{} songs", g.song_count),
                        artwork: g.song_artwork.or(g.song_artwork_thumb).unwrap_or_default(),
                        count: g.song_count as u32,
                        artwork_tiles,
                    })
                })
                .collect();
        }
        if kind == "playlists" {
            let liked = db::liked_songs_summary(&self.conn)?;
            let mut groups = vec![types::Group {
                year: None,
                key: "liked".into(),
                secondary: String::new(),
                title: "Liked Songs".into(),
                subtitle: format!("{} songs", liked.count),
                artwork: liked.artwork,
                count: liked.count,
                artwork_tiles: Vec::new(),
            }];
            groups.extend(
                db::get_playlists(&self.conn)?
                    .into_iter()
                    .filter(|p| p.name.to_lowercase().contains(&search.to_lowercase()))
                    .map(|p| {
                        let artwork = self.playlist_artwork(p.id, p.cover_path)?;
                        Ok(types::Group {
                            year: None,
                            key: p.id.to_string(),
                            secondary: String::new(),
                            title: p.name,
                            subtitle: format!("{} songs", p.song_count),
                            artwork: artwork.unwrap_or_default(),
                            count: p.song_count as u32,
                            artwork_tiles: Vec::new(),
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            );
            return Ok(groups);
        }
        let column = match kind {
            "artists" => "artist",
            "albums" => "album",
            "genres" => "COALESCE(genre,'Unknown')",
            _ => return Err("Unknown group type".into()),
        };
        let secondary = if kind == "albums" {
            "album_artist"
        } else {
            "''"
        };
        let sql = format!("SELECT {column},{secondary},COUNT(*),COALESCE(MAX(artwork_preview_url),MAX(artwork_url),'') FROM active_songs WHERE {column} LIKE ?1 ESCAPE '\\' GROUP BY {column},{secondary} ORDER BY {column} COLLATE NOCASE");
        let mut stmt = self.conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([search_pattern(search)], |r| {
                let key: String = r.get(0)?;
                let secondary: String = r.get(1)?;
                let count: u32 = r.get(2)?;
                Ok(types::Group {
                    year: None,
                    title: key.clone(),
                    subtitle: if kind == "albums" {
                        secondary.clone()
                    } else {
                        format!("{count} songs")
                    },
                    key,
                    secondary,
                    artwork: r.get(3)?,
                    count,
                    artwork_tiles: Vec::new(),
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }
}
