use super::path_key;
use crate::{
    operation_types::{OperationRequest, OperationResult, PlaylistExported, PlaylistImported},
    Backend,
};
use orca_core::db;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

fn read_playlist(file: &Path) -> Result<String, String> {
    let bytes = crate::media::read_bytes(file, 16 * 1024 * 1024)?;
    match String::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(error)
            if file
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("m3u")) =>
        {
            const WINDOWS_1252: [char; 32] = [
                '€', '\u{0081}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{008d}',
                'Ž', '\u{008f}', '\u{0090}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›',
                'œ', '\u{009d}', 'ž', 'Ÿ',
            ];
            Ok(error
                .into_bytes()
                .into_iter()
                .map(|byte| match byte {
                    0x80..=0x9f => WINDOWS_1252[(byte - 0x80) as usize],
                    _ => char::from(byte),
                })
                .collect())
        }
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn run(
    backend: &Backend,
    operation: &OperationRequest,
    stop: Option<&AtomicBool>,
) -> Result<OperationResult, String> {
    let check_cancelled = || {
        if stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            Err("Playlist operation cancelled".to_string())
        } else {
            Ok(())
        }
    };
    check_cancelled()?;
    let response =
        match operation {
            OperationRequest::ImportPlaylist { file } => {
                let file = Path::new(file);
                let text = read_playlist(file)?;
                let base = file.parent().unwrap_or(Path::new("."));
                let mut paths = HashMap::new();
                for (path, id) in db::get_playlist_import_path_index(&backend.conn)? {
                    check_cancelled()?;
                    paths.insert(path_key(Path::new(&path)), id);
                }
                let mut seen = HashSet::new();
                let mut ids = Vec::new();
                let mut missing = 0;
                let find_track = |line: &str| {
                    let path = if line
                        .get(..5)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
                    {
                        url::Url::parse(line)
                            .ok()
                            .and_then(|url| url.to_file_path().ok())?
                    } else if Path::new(line).is_absolute() {
                        Path::new(line).to_path_buf()
                    } else {
                        base.join(line)
                    };
                    paths.get(&path_key(&path)).copied()
                };
                for line in text.trim_start_matches('\u{feff}').lines() {
                    check_cancelled()?;
                    let trimmed = line.trim();
                    if trimmed.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    // Whitespace can be part of a filename. Try the exact path first.
                    let id = find_track(line).or_else(|| {
                        (trimmed != line && !trimmed.starts_with('#'))
                            .then(|| find_track(trimmed))
                            .flatten()
                    });
                    match id {
                        Some(id) if seen.insert(id) => ids.push(id),
                        Some(_) => {}
                        None if trimmed.starts_with('#') => {}
                        None => missing += 1,
                    }
                }
                if ids.is_empty() {
                    return Err("No tracks from this playlist are in your library".into());
                }
                let stem = file
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .unwrap_or("Imported Playlist");
                let tx = rusqlite::Transaction::new_unchecked(
                    &backend.conn,
                    rusqlite::TransactionBehavior::Immediate,
                )
                .map_err(|e| e.to_string())?;
                let mut name = stem.to_string();
                for suffix in 2.. {
                    check_cancelled()?;
                    let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM playlists WHERE lower(trim(name))=lower(?1))",
                    [&name],
                    |row| row.get(0),
                    ).map_err(|e| e.to_string())?;
                    if !exists {
                        break;
                    }
                    name = format!("{stem} ({suffix})");
                }
                let playlist = db::create_playlist(&tx, &name, None)?;
                for id in &ids {
                    check_cancelled()?;
                    db::add_imported_playlist_member(&tx, playlist, *id)?;
                }
                check_cancelled()?;
                tx.commit().map_err(|e| e.to_string())?;
                OperationResult::PlaylistImported(PlaylistImported {
                    name,
                    imported: ids.len(),
                    unavailable: missing,
                })
            }
            OperationRequest::ExportPlaylist { id, file } => {
                let songs = db::get_playlist_export_songs(&backend.conn, *id)?;
                let mut content = String::from("#EXTM3U\n");
                for song in &songs {
                    check_cancelled()?;
                    content.push_str(&format!(
                        "#EXTINF:{},{} - {}\n{}\n",
                        song.duration / 1000,
                        song.artist.replace(['\r', '\n'], " "),
                        song.title.replace(['\r', '\n'], " "),
                        song.path
                    ));
                }
                check_cancelled()?;
                orca_core::atomic_file::write(Path::new(file), content.as_bytes())
                    .map_err(|e| e.to_string())?;
                OperationResult::PlaylistExported(PlaylistExported {
                    exported: songs.len(),
                })
            }
            _ => return Err("Invalid playlists operation routing".into()),
        };
    Ok(response)
}
