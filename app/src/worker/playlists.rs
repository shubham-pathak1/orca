//! Handle playlist membership, editing and selection requests on the library worker.
use super::scanning::ScanCoordinator;
use crate::protocol::Event;
use orca_services::Backend;
use std::sync::mpsc::Sender;

pub(super) fn choices(
    backend: &Backend,
    events: &Sender<Event>,
    song_id: i64,
) -> Result<(), String> {
    let groups = backend
        .groups("playlists", "")?
        .into_iter()
        .filter(|group| group.key != "liked")
        .collect();
    let selected = backend.song_playlist_ids(song_id)?;
    let _ = events.send(Event::PlaylistChoices(song_id, groups, selected));
    Ok(())
}

pub(super) fn liked_status(
    backend: &Backend,
    events: &Sender<Event>,
    song_id: i64,
) -> Result<(), String> {
    let liked = backend.is_song_liked(song_id)?;
    let _ = events.send(Event::LikedStatus(song_id, liked));
    Ok(())
}

pub(super) fn toggle_liked(
    backend: &Backend,
    events: &Sender<Event>,
    song_id: i64,
    scans: &mut ScanCoordinator,
) -> Result<(), String> {
    let liked = !backend.is_song_liked(song_id)?;
    backend.set_song_liked(song_id, liked)?;
    let _ = events.send(Event::LikedStatus(song_id, liked));
    let _ = events.send(Event::PlaylistChanged {
        change: orca_services::types::PlaylistChange::Membership,
        id: None,
    });
    scans.request_reconcile();
    Ok(())
}

pub(super) fn edit(
    backend: &Backend,
    events: &Sender<Event>,
    edit: orca_services::types::PlaylistEdit,
    scans: &mut ScanCoordinator,
) -> Result<(), String> {
    let id = match &edit {
        orca_services::types::PlaylistEdit::Rename { id, .. }
        | orca_services::types::PlaylistEdit::Delete { id } => Some(*id),
        _ => None,
    };
    let editor_save = matches!(
        &edit,
        orca_services::types::PlaylistEdit::Create { .. }
            | orca_services::types::PlaylistEdit::Rename { .. }
    );
    let removed_likes = match &edit {
        orca_services::types::PlaylistEdit::RemoveMany { id: None, song_ids } => song_ids.clone(),
        _ => Vec::new(),
    };
    let action = match backend.edit_playlist(edit) {
        Ok(action) => action,
        Err(error) => {
            let _ = events.send(Event::PlaylistFailed(error, editor_save));
            return Ok(());
        }
    };
    if matches!(
        action,
        orca_services::types::PlaylistChange::Membership
            | orca_services::types::PlaylistChange::Deleted
    ) {
        scans.request_reconcile();
    }
    for song_id in removed_likes {
        let _ = events.send(Event::LikedStatus(song_id, false));
    }
    let _ = events.send(Event::PlaylistChanged { change: action, id });
    let _ = events.send(Event::Playlists(backend.groups("playlists", "")?));
    Ok(())
}
