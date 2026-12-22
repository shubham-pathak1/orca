//! Exhaustive operation routing. Domains own SQL, provider work and file mutations.
mod artwork;
mod catalog;
mod collection_names;
mod media;
mod mutations;
mod playlists;
use super::{operation_types::*, Backend};
use std::path::Path;
pub(super) fn run_with_stop(
    backend: &Backend,
    operation: &OperationRequest,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<OperationResult, String> {
    match operation {
        OperationRequest::CollectionEdit(_) => mutations::run(backend, operation, stop),
        OperationRequest::LibrarySources => mutations::run(backend, operation, stop),
        OperationRequest::RemoveSource { .. } => mutations::run(backend, operation, stop),
        OperationRequest::ArtworkBulk(_) => artwork::run(backend, operation, stop),
        OperationRequest::ArtistDetail { .. } => catalog::run(backend, operation, stop),
        OperationRequest::CollectionPreview(_) => catalog::run(backend, operation, stop),
        OperationRequest::GroupDetail(_) => catalog::run(backend, operation, stop),
        OperationRequest::ArtistQueue { .. } | OperationRequest::GroupQueue(_) => {
            catalog::run(backend, operation, stop)
        }
        OperationRequest::FetchCover(_) | OperationRequest::FetchCoverAuto(_) => {
            artwork::run(backend, operation, stop)
        }
        OperationRequest::FetchLyrics(_) => media::run(backend, operation, stop),
        OperationRequest::Cover { .. } | OperationRequest::RemoveCover { .. } => {
            media::run(backend, operation, stop)
        }
        OperationRequest::ReadLyrics { .. } => media::run(backend, operation, stop),
        OperationRequest::ImportPlaylist { .. } => playlists::run(backend, operation, stop),
        OperationRequest::ExportPlaylist { .. } => playlists::run(backend, operation, stop),
    }
}

fn path_key(path: &Path) -> String {
    // A missing file can still be inside an existing canonical library root.
    let path = path
        .ancestors()
        .find_map(|ancestor| {
            let canonical = ancestor.canonicalize().ok()?;
            let suffix = path.strip_prefix(ancestor).ok()?;
            Some(if suffix.as_os_str().is_empty() {
                canonical
            } else {
                canonical.join(suffix)
            })
        })
        .unwrap_or_else(|| path.to_path_buf());
    let value = path.to_string_lossy().replace('/', "\\");
    if cfg!(target_os = "windows") {
        if let Some(unc) = value.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{unc}").to_ascii_lowercase()
        } else {
            value
                .strip_prefix(r"\\?\")
                .unwrap_or(&value)
                .to_ascii_lowercase()
        }
    } else {
        value
    }
}

fn path_in_root(path: &str, root: &str) -> bool {
    let path = path_key(Path::new(path));
    path == root || path.starts_with(&format!("{}\\", root.trim_end_matches('\\')))
}
