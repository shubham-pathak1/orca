//! Apply metadata editor and playlist completion events.
use super::RuntimeModels;
use crate::{errors, metadata, protocol::Event, OrcaWindow};

pub(super) fn handle(ui: &OrcaWindow, models: &RuntimeModels, event: Event) -> bool {
    let mut update_images = false;
    match event {
        Event::Metadata(document, fetch_cover, generation)
            if generation == ui.dialogs().get_editor_generation() =>
        {
            ui.dialogs().set_draft(metadata::from_document(document));
            ui.dialogs().set_editor_lyrics_edited(false);
            ui.dialogs().set_metadata_open(true);
            ui.dialogs().set_editor_busy(false);
            ui.dialogs().set_editor_status("".into());
            update_images = true;
            if fetch_cover {
                ui.dialogs()
                    .invoke_metadata_action("fetch-cover".into(), "".into());
            }
        }
        Event::MetadataAsset {
            kind,
            target,
            generation,
            revision,
            result,
        } if generation == ui.dialogs().get_editor_generation()
            && ui.dialogs().get_metadata_open()
            && ui.dialogs().get_draft().path == target.as_str()
            && revision
                == match kind {
                    crate::protocol::MetadataAssetKind::Cover => {
                        ui.dialogs().get_editor_cover_revision()
                    }
                    crate::protocol::MetadataAssetKind::Lyrics => {
                        ui.dialogs().get_editor_lyrics_revision()
                    }
                } =>
        {
            let value = match result {
                Ok(value) => value,
                Err(error) => {
                    ui.dialogs().set_editor_status(error.into());
                    return false;
                }
            };
            let mut draft = ui.dialogs().get_draft();
            if kind == crate::protocol::MetadataAssetKind::Cover {
                draft.cover_to_embed = value.into();
                draft.remove_cover = false;
                ui.dialogs()
                    .set_editor_status("Artwork ready — Save metadata to embed it".into());
            } else {
                draft.lyrics = value.into();
                draft.lyrics_fingerprint = Default::default();
                ui.dialogs().set_editor_lyrics_edited(true);
            }
            ui.dialogs().set_draft(draft);
            update_images = true;
        }
        Event::MetadataSaved(path, generation, lyrics_changed) => {
            // New embedded covers have new content-hashed paths. Preserve
            // unrelated decoded covers while fresh catalog rows arrive.
            if generation == ui.dialogs().get_editor_generation()
                && ui.dialogs().get_draft().path == path.as_str()
            {
                ui.dialogs().set_editor_busy(false);
                ui.dialogs().set_metadata_open(false);
            }
            if models.player.now.borrow().path == path {
                // Saving metadata restarts the worker's lyrics lookup.
                ui.lyrics().set_lyrics_refreshing(false);
                if lyrics_changed {
                    super::lyric_events::reset_after_edit(ui, models);
                }
            }
            ui.library().invoke_browse();
        }
        Event::MetadataFailed(generation, error)
            if generation == ui.dialogs().get_editor_generation() =>
        {
            ui.dialogs().set_editor_busy(false);
            if ui.dialogs().get_metadata_open() {
                ui.dialogs().set_editor_status(error.into());
            } else {
                ui.shell().set_error(errors::friendly(&error).into());
            }
        }
        Event::PlaylistChanged { change: result, id } => {
            let matching_detail = ui.shell().get_view() == "playlists"
                && id.is_some_and(|id| {
                    ui.library().get_detail_key().parse::<i64>().ok() == Some(id)
                });
            let editor_saving = ui.dialogs().get_playlist_saving();
            if matches!(
                result,
                crate::protocol::PlaylistChange::Created | crate::protocol::PlaylistChange::Renamed
            ) && ui.dialogs().get_playlist_saving()
            {
                ui.dialogs().set_playlist_saving(false);
                ui.dialogs().set_playlist_dialog(false);
            }
            if result == crate::protocol::PlaylistChange::Deleted && matching_detail {
                ui.library().invoke_go_back();
            } else if result == crate::protocol::PlaylistChange::Renamed && matching_detail {
                if editor_saving {
                    ui.library()
                        .set_detail_title(ui.dialogs().get_playlist_name());
                }
                ui.library().invoke_browse();
            } else if ui.shell().get_view() == "playlists" {
                ui.library().invoke_browse();
            }
        }
        Event::PlaylistFailed(error, editor_save) => {
            if editor_save {
                ui.dialogs().set_playlist_saving(false);
            }
            ui.shell().set_error(errors::friendly(&error).into());
        }
        _ => {}
    }
    update_images
}
