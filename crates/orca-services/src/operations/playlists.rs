use super::path_key;
use crate::{
    operation_types::{OperationRequest, OperationResult, PlaylistExported, PlaylistImported},
    Backend,
};
use orca_core::db;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

pub(super) fn run(
    backend: &Backend,
    operation: &OperationRequest,
    _stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<OperationResult, String> {
    let response = match operation {
        OperationRequest::ImportPlaylist { file } => {
            let file = Path::new(file);
            let text = crate::media::read_text(file, 16 * 1024 * 1024)?;
            let base = file.parent().unwrap_or(Path::new("."));
            let paths: HashMap<_, _> = db::get_active_song_path_index(&backend.conn)?
                .into_iter()
                .map(|(p, id)| (path_key(Path::new(&p)), id))
                .collect();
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
            let name = file
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Imported Playlist");
            let tx = backend
                .conn
                .unchecked_transaction()
                .map_err(|e| e.to_string())?;
            let playlist = db::create_playlist(&tx, name, None)?;
            for id in &ids {
                db::add_to_playlist(&tx, playlist, *id)?;
            }
            tx.commit().map_err(|e| e.to_string())?;
            OperationResult::PlaylistImported(PlaylistImported {
                name: name.into(),
                imported: ids.len(),
                unavailable: missing,
            })
        }
        OperationRequest::ExportPlaylist { id, file } => {
            let songs = db::get_playlist_export_songs(&backend.conn, *id)?;
            let mut content = String::from("#EXTM3U\n");
            for song in &songs {
                content.push_str(&format!(
                    "#EXTINF:{},{} - {}\n{}\n",
                    song.duration / 1000,
                    song.artist.replace(['\r', '\n'], " "),
                    song.title.replace(['\r', '\n'], " "),
                    song.path
                ));
            }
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
