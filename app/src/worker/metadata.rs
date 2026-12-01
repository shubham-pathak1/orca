//! Apply metadata operations and publish their accepted results to the UI.
use crate::protocol::{Event, MetadataAssetKind, MetadataRequest};
use orca_services::Backend;
use std::sync::mpsc::Sender;

/// A committed edit returns its path so playback analysis can be refreshed.
pub(super) fn handle_metadata_request(
    backend: &Backend,
    events: &Sender<Event>,
    request: MetadataRequest,
) -> Option<String> {
    let generation = request.generation();
    let result = (|| -> Result<Option<String>, String> {
        match request {
            MetadataRequest::Load {
                path,
                fetch_cover,
                generation,
            } => {
                let document = backend.read_metadata(&path)?;
                let _ = events.send(Event::Metadata(document, fetch_cover, generation));
                let _ = events.send(Event::LibraryChanged);
            }
            MetadataRequest::Save { edit, generation } => {
                let path = edit.fields.path.clone();
                let lyrics_changed = edit.lyrics_changed();
                backend.write_metadata(*edit)?;
                let _ = events.send(Event::MetadataSaved(
                    path.clone(),
                    generation,
                    lyrics_changed,
                ));
                return Ok(Some(path));
            }
            MetadataRequest::SelectAsset {
                kind,
                target,
                file,
                generation,
                revision,
            } => {
                let result = if kind == MetadataAssetKind::Lyrics {
                    backend.read_lyrics_file(&file)
                } else {
                    Ok(file)
                };
                let _ = events.send(Event::MetadataAsset {
                    kind,
                    target,
                    generation,
                    revision,
                    result,
                });
            }
        }
        Ok(None)
    })();
    match result {
        Ok(path) => path,
        Err(error) => {
            let _ = events.send(Event::MetadataFailed(generation, error));
            None
        }
    }
}
