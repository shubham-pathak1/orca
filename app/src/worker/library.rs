//! Run the service request loop and coordinate catalog, playback and scan state.
use super::state::{AutomaticArtworkControl, CatalogState, PlaybackState};
use super::{catalog_letter_index, metadata, shutdown_state};
use crate::jobs::LatestJob;
use crate::persistence::{read_json, write_json};
use crate::{
    operation_dispatch,
    persistence::{read_session, Session, SessionWriter},
    playback_flow::cancel_preload,
    protocol::{Event, PlayerAction, Request, Settings},
};
use orca_services::{
    new_backend,
    operation_types::OperationRequest,
    types::{PlaybackCommand, Track},
};
use std::{
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc,
    },
    time::{Duration, Instant},
};
pub(super) struct LibraryWorker {
    pub directory: PathBuf,
    pub audio: bool,
    pub worker_stop: Arc<AtomicBool>,
    pub revision: Arc<AtomicU64>,
    pub query_revision: Arc<AtomicU64>,
    pub auto_artwork_cancel: Arc<AutomaticArtworkControl>,
    pub events: Sender<Event>,
    pub requests: Receiver<Request>,
    pub operations: mpsc::SyncSender<OperationRequest>,
    pub analysis_jobs: LatestJob<(u64, String, bool)>,
    pub lyrics_jobs: LatestJob<(u64, String, bool)>,
}
pub(super) fn run_library_loop(worker: LibraryWorker) {
    let LibraryWorker {
        directory,
        audio,
        worker_stop,
        revision,
        query_revision,
        auto_artwork_cancel,
        events,
        requests,
        operations,
        analysis_jobs,
        lyrics_jobs,
    } = worker;
    let mut backend = match new_backend(&directory.to_string_lossy(), audio) {
        Ok(backend) => backend,
        Err(error) => {
            let _ = events.send(Event::Error(format!(
                "Cannot open the library database: {error}"
            )));
            return;
        }
    };
    let mut settings: Settings =
        read_json(&directory.join("slint-settings.json")).unwrap_or_default();
    // Collection membership is resolved only when playback/context changes, never
    // on each position tick or on the UI thread.
    let mut collection_path = String::new();
    let mut collection_query = None;
    let mut collection_cleared = false;
    auto_artwork_cancel.set_enabled(settings.auto_artwork, &worker_stop);
    let mut session = read_session(&directory.join("slint-session.json")).unwrap_or_default();
    if !session.navigation.order.is_empty() {
        let ids = backend.ids_for_paths(&session.navigation.order);
        let removed: Vec<_> = session.navigation.removed.iter().cloned().collect();
        let played: Vec<_> = session.navigation.played.iter().cloned().collect();
        if let (Ok(ids), Ok(removed_ids), Ok(played_ids)) = (
            ids,
            backend.ids_for_paths(&removed),
            backend.ids_for_paths(&played),
        ) {
            let current_id = backend.id_for_path(&session.path).ok().flatten();
            session.navigation.migrate_legacy(
                ids,
                current_id,
                removed_ids.into_iter().collect(),
                played_ids.into_iter().collect(),
            );
        }
    }
    let mut session_writer = SessionWriter::default();
    let mut startup_restore =
        (!session.path.is_empty()).then(|| (session.path.clone(), session.position));
    let mut playback = PlaybackState {
        navigation: std::mem::take(&mut session.navigation),
        ..Default::default()
    };
    let mut catalog = CatalogState::default();
    let mut saved = Instant::now();
    let mut last_revision = 0;
    let mut library_change_pending = false;
    let mut initial_statistics = true;
    let mut session_save_failed = false;
    let mut pending_scans = std::collections::VecDeque::<String>::new();
    let mut active_scan = None;
    let _ = events.send(Event::Modes(
        playback.navigation.shuffle,
        playback.navigation.repeat,
    ));
    session.volume = if session.volume.is_finite() {
        session.volume.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if audio {
        if let Err(error) = backend.set_output_preference(&settings.output) {
            let _ = events.send(Event::Error(error));
        }
        if let Err(error) =
            backend.playback_command(PlaybackCommand::ReplayGain(settings.replaygain))
        {
            let _ = events.send(Event::Error(error));
        }
        if let Err(error) = backend.playback_command(PlaybackCommand::Volume(session.volume)) {
            let _ = events.send(Event::Error(error));
        }
        if !session.path.is_empty() {
            if let Err(error) = backend.playback_command(PlaybackCommand::LoadPaused {
                path: session.path.clone(),
                position_ms: session.position,
            }) {
                let _ = events.send(Event::Error(error));
            }
        }
    }
    let mut watcher = crate::watcher::LibraryWatcher::new()
        .map_err(|error| {
            let _ = events.send(Event::Error(format!(
                "Folder watching unavailable: {error}"
            )));
        })
        .ok();
    let roots = backend.library_roots().unwrap_or_default();
    if let Some(watcher) = watcher.as_mut() {
        for error in watcher.sync(&roots) {
            let _ = events.send(Event::Error(error));
        }
    }
    let mut available_roots: std::collections::HashSet<_> = roots
        .into_iter()
        .filter(|root| std::path::Path::new(root).is_dir())
        .collect();
    pending_scans.extend(available_roots.iter().cloned());
    let mut checked_roots = Instant::now();
    let mut reconcile = true;
    let mut pending_source_removals = 0usize;
    let mut window_open = true;
    let mut deferred_request = None;
    let _ = events.send(Event::Ready);
    while !worker_stop.load(Ordering::Relaxed) {
        let mut shutdown = false;
        let next_request = deferred_request
            .take()
            .or_else(|| requests.recv_timeout(Duration::from_millis(200)).ok());
        if let Some(request) = next_request {
            let mut refresh_queue = matches!(
                &request,
                Request::Play(..)
                    | Request::Queue(..)
                    | Request::Collection(..)
                    | Request::ArtworkRefresh(..)
                    | Request::RestoreWindow
            ) || matches!(&request,Request::Command(action) if action.refresh_queue());
            let result: Result<(), String> = (|| {
                match request {
                    Request::Browse(at, new_query, kind) => {
                        if let Err(error) =
                            catalog.browse(&backend, &events, at, new_query, kind, &query_revision)
                        {
                            let _ = events.send(Event::CatalogError(at, error));
                        } else if catalog.generation == at {
                            refresh_queue = playback.expand_cleared_search(
                                &backend,
                                audio,
                                &catalog,
                                query_revision.load(Ordering::Relaxed),
                            )?;
                        }
                    }
                    Request::Page(at, offset) => {
                        let batch = super::catalog::page_batch((at, offset), &requests);
                        deferred_request = batch.deferred;
                        for (generation, offsets) in batch.skipped {
                            let _ = events.send(Event::PagesSkipped(generation, offsets));
                        }
                        for (page_at, page_offset) in batch.pages {
                            catalog.page(
                                &backend,
                                &events,
                                page_at,
                                page_offset,
                                &query_revision,
                            )?;
                        }
                    }
                    Request::Play(target, from_queue, play_query) => {
                        playback.play(&backend, audio, target, from_queue, play_query)?
                    }
                    Request::Collection(action, collection) => {
                        playback.collection(&backend, audio, action, collection)?
                    }
                    Request::Command(PlayerAction::Letter(letter)) => {
                        let index = if catalog.query.kind.is_empty() && catalog.kind != "songs" {
                            catalog_letter_index(
                                &backend.groups(&catalog.kind, &catalog.query.search)?,
                                &letter,
                            )
                        } else {
                            backend.locate(&catalog.query, &letter)?
                        };
                        let _ = events.send(Event::Jump(catalog.generation, index));
                    }
                    Request::Command(action) => {
                        let stop = action == PlayerAction::Stop;
                        playback.command(&backend, &events, audio, action)?;
                        if stop {
                            startup_restore = None;
                            playback.stop_requested = true;
                            playback.requested.clear();
                            playback.pending_session = None;
                        }
                    }
                    Request::Seek { path, position_ms } if audio => {
                        if !position_ms.is_finite() {
                            return Err("Invalid seek position".into());
                        }
                        let snapshot = backend.snapshot()?;
                        if snapshot.path == path {
                            let clear_queued = snapshot.transitioned == playback.transitioned
                                && !playback.preloaded.is_empty();
                            backend.playback_command(PlaybackCommand::SeekTrack {
                                path,
                                position_ms: position_ms.clamp(0.0, 86_400_000.0) as u64,
                                clear_queued,
                            })?;
                            if clear_queued {
                                playback.preloaded.clear();
                                playback.planned_navigation = None;
                            }
                        }
                    }
                    Request::Volume(value) if audio => {
                        backend.playback_command(PlaybackCommand::Volume(
                            value.clamp(0.0, 1.0) as f32
                        ))?;
                        session.volume = value.clamp(0.0, 1.0) as f32;
                    }
                    Request::Folder(folder) if !pending_scans.contains(&folder) => {
                        pending_scans.push_back(folder);
                    }
                    Request::FolderPreview {
                        root,
                        current,
                        adding,
                        revision,
                    } => {
                        let root = std::path::Path::new(&root)
                            .canonicalize()
                            .map_err(|e| e.to_string())?
                            .to_string_lossy()
                            .into_owned();
                        let current = std::path::Path::new(&current)
                            .canonicalize()
                            .map_err(|e| e.to_string())?
                            .to_string_lossy()
                            .into_owned();
                        let adding = adding
                            && !backend.library_roots()?.iter().any(|existing| {
                                std::path::Path::new(existing).canonicalize().ok()
                                    == std::path::Path::new(&root).canonicalize().ok()
                            });
                        let nodes =
                            backend.folder_children(&current, adding.then_some(root.as_str()))?;
                        if adding && root == current && nodes.is_empty() {
                            let root = backend.add_folder_with_rules(&root, &[])?;
                            requeue_interrupted_scan(&mut active_scan, &mut pending_scans);
                            if !pending_scans.contains(&root) {
                                pending_scans.push_back(root);
                            }
                            reconcile = true;
                        } else {
                            let _ = events.send(Event::FolderChildren {
                                root,
                                current,
                                adding,
                                open: true,
                                revision,
                                nodes,
                            });
                        }
                    }
                    Request::AddFolder(root, rules) => {
                        let root = backend.add_folder_with_rules(&root, &rules)?;
                        requeue_interrupted_scan(&mut active_scan, &mut pending_scans);
                        if !pending_scans.contains(&root) {
                            pending_scans.push_back(root);
                        }
                        reconcile = true;
                    }
                    Request::SetFolderRule {
                        root,
                        path,
                        mode,
                        revision,
                    } => {
                        backend.set_folder_rule(&path, &mode)?;
                        requeue_interrupted_scan(&mut active_scan, &mut pending_scans);
                        if !pending_scans.contains(&root) {
                            pending_scans.push_back(root.clone());
                        }
                        reconcile = true;
                        let nodes = backend.folder_children(
                            &std::path::Path::new(&path)
                                .parent()
                                .unwrap_or(std::path::Path::new(&root))
                                .to_string_lossy(),
                            None,
                        )?;
                        let current = std::path::Path::new(&path)
                            .parent()
                            .unwrap_or(std::path::Path::new(&root))
                            .to_string_lossy()
                            .into_owned();
                        let _ = events.send(Event::FolderChildren {
                            root,
                            current,
                            adding: false,
                            open: false,
                            revision,
                            nodes,
                        });
                    }
                    Request::Reconcile => {
                        reconcile = true;
                        if !playback.path.is_empty() {
                            if let Ok(track) = backend.track(&playback.path) {
                                let _ = events.send(Event::Now(track));
                            }
                        }
                    }
                    Request::ArtworkRefresh(at, offsets) => {
                        catalog.refresh_artwork(
                            &backend,
                            &events,
                            at,
                            &offsets,
                            &query_revision,
                        )?;
                        if !playback.path.is_empty() {
                            if let Ok(track) = backend.track(&playback.path) {
                                let _ = events.send(Event::Now(track));
                            }
                        }
                    }
                    Request::SourceChanged => {
                        reconcile = true;
                        pending_source_removals = pending_source_removals.saturating_sub(1);
                    }
                    Request::CollectionDraft(value) => {
                        let _ = events.send(Event::CollectionDraft(value));
                    }
                    Request::Refresh => {
                        reconcile = true;
                        for folder in backend.library_roots()? {
                            if !pending_scans.contains(&folder) {
                                pending_scans.push_back(folder);
                            }
                        }
                    }
                    Request::SuspendWindow => {
                        window_open = false;
                        revision.fetch_add(1, Ordering::Relaxed);
                    }
                    Request::RestoreWindow => {
                        window_open = true;
                        let _ = events.send(Event::Statistics(backend.statistics()?));
                        let _ = events.send(Event::Modes(
                            playback.navigation.shuffle,
                            playback.navigation.repeat,
                        ));
                        collection_path.clear();
                        collection_query = None;
                        if !playback.path.is_empty() {
                            let track = backend.track(&playback.path).unwrap_or_else(|_| Track {
                                path: playback.path.clone(),
                                ..Default::default()
                            });
                            let _ = events.send(Event::Now(track));
                            let at = revision.fetch_add(1, Ordering::Relaxed) + 1;
                            analysis_jobs.submit((at, playback.path.clone(), false));
                            if audio {
                                lyrics_jobs.submit((at, playback.path.clone(), false));
                            }
                        }
                    }
                    Request::RefreshLyrics(path) if path == playback.path && !path.is_empty() => {
                        lyrics_jobs.submit((revision.load(Ordering::Relaxed), path, true));
                    }
                    Request::RefreshLyrics(_) => {}
                    Request::Queue(action) => playback.queue(&backend, audio, action)?,
                    Request::Operation(request) => {
                        if request.is_local_read() {
                            match backend.execute(&request) {
                                Ok(result) => {
                                    let _ = events.send(Event::Operation(request, result));
                                }
                                Err(error) => {
                                    let _ = events.send(Event::OperationFailed(request, error));
                                }
                            }
                        } else {
                            let removing = request.removes_source();
                            if removing {
                                backend.cancel_and_join_scan();
                                requeue_interrupted_scan(&mut active_scan, &mut pending_scans);
                                // A rejected enqueue also emits a completion.
                                pending_source_removals += 1;
                            }
                            operation_dispatch::enqueue(&operations, &events, request);
                        }
                    }
                    Request::Metadata(request) => {
                        let edited = metadata::handle_metadata_request(&backend, &events, request);
                        if edited.as_deref() == Some(playback.path.as_str()) {
                            if let Ok(track) = backend.track(&playback.path) {
                                let _ = events.send(Event::Now(track));
                            }
                            let at = revision.fetch_add(1, Ordering::Relaxed) + 1;
                            analysis_jobs.submit((at, playback.path.clone(), false));
                            if audio {
                                lyrics_jobs.submit((at, playback.path.clone(), false));
                            }
                        }
                    }
                    Request::Context(target, at) => {
                        let result = (|| {
                            let groups = backend.groups("playlists", "")?;
                            let _ = events.send(Event::Playlists(groups));
                            backend.track(&target)
                        })();
                        let _ = events.send(Event::Context(at, result));
                    }
                    Request::PlaylistRange {
                        query,
                        first,
                        last,
                        token,
                    } => {
                        let ids = if query == catalog.query
                            && catalog.generation == query_revision.load(Ordering::Relaxed)
                            && query.kind == "playlists"
                        {
                            catalog
                                .ids
                                .get(first..=last)
                                .unwrap_or_default()
                                .iter()
                                .filter_map(|id| i32::try_from(*id).ok())
                                .collect()
                        } else {
                            Vec::new()
                        };
                        let _ =
                            events.send(Event::PlaylistRangeLoaded(catalog.generation, token, ids));
                    }
                    Request::PlaylistChoices(song_id) => {
                        let groups = backend
                            .groups("playlists", "")?
                            .into_iter()
                            .filter(|group| group.key != "liked")
                            .collect();
                        let selected = backend.song_playlist_ids(song_id)?;
                        let _ = events.send(Event::PlaylistChoices(song_id, groups, selected));
                    }
                    Request::LikedStatus(song_id) => {
                        let liked = backend.is_song_liked(song_id)?;
                        let _ = events.send(Event::LikedStatus(song_id, liked));
                    }
                    Request::ToggleLiked(song_id) => {
                        let liked = !backend.is_song_liked(song_id)?;
                        backend.set_song_liked(song_id, liked)?;
                        let _ = events.send(Event::LikedStatus(song_id, liked));
                        let _ = events.send(Event::PlaylistChanged {
                            change: orca_services::types::PlaylistChange::Membership,
                            id: None,
                        });
                        reconcile = true;
                    }
                    Request::Playlist(edit) => {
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
                            orca_services::types::PlaylistEdit::RemoveMany {
                                id: None,
                                song_ids,
                            } => song_ids.clone(),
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
                            reconcile = true;
                        }
                        for song_id in removed_likes {
                            let _ = events.send(Event::LikedStatus(song_id, false));
                        }
                        let _ = events.send(Event::PlaylistChanged { change: action, id });
                        let _ = events.send(Event::Playlists(backend.groups("playlists", "")?));
                    }
                    Request::Settings(value) => {
                        if audio && settings.output != value.output {
                            if let Err(error) = backend.set_output_preference(&value.output) {
                                let _ = events.send(Event::Error(error));
                            }
                        }
                        if audio && settings.replaygain != value.replaygain {
                            if let Err(error) = backend
                                .playback_command(PlaybackCommand::ReplayGain(value.replaygain))
                            {
                                let _ = events.send(Event::Error(error));
                            }
                        }
                        if settings.gapless && !value.gapless {
                            if let Err(error) = cancel_preload(
                                &mut playback.preloaded,
                                &mut playback.planned_navigation,
                                || {
                                    if audio {
                                        backend.playback_command(PlaybackCommand::ClearQueued)
                                    } else {
                                        Ok(())
                                    }
                                },
                            ) {
                                let _ = events.send(Event::Error(error));
                            }
                        }
                        settings = value;
                        auto_artwork_cancel.set_enabled(settings.auto_artwork, &worker_stop);
                        write_json(&directory.join("slint-settings.json"), &settings)?;
                    }
                    Request::OutputDevices => {
                        // Endpoint discovery can enter a driver. Keep one in flight
                        // and never stall catalog/navigation or join a stuck driver.
                        static ENUMERATING: AtomicBool = AtomicBool::new(false);
                        if !ENUMERATING.swap(true, Ordering::AcqRel) {
                            let events = events.clone();
                            let stop = worker_stop.clone();
                            let result = std::thread::Builder::new()
                                .name("orca-output-devices".into())
                                .spawn(move || {
                                    let result = orca_services::available_outputs();
                                    if !stop.load(Ordering::Acquire) {
                                        let _ = events.send(Event::OutputDevices(result));
                                    }
                                    ENUMERATING.store(false, Ordering::Release);
                                });
                            if result.is_err() {
                                ENUMERATING.store(false, Ordering::Release);
                            }
                        }
                    }
                    Request::RetryOutput if audio => {
                        backend.set_output_preference(&settings.output)?;
                    }
                    Request::Font(request, font_path) => {
                        let result = fs::read(&font_path).map_err(|e| e.to_string());
                        let _ = events.send(Event::Font(request, font_path, result));
                    }
                    Request::Shutdown => shutdown = true,
                    _ => {}
                }
                Ok(())
            })();
            if let Err(error) = result {
                let _ = events.send(Event::Error(error));
            }
            if shutdown {
                break;
            }
            if refresh_queue && window_open {
                let current = if playback.requested.is_empty() {
                    &playback.path
                } else {
                    &playback.requested
                };
                playback.publish_queue(&backend, &events, current);
            }
        }
        if let Some(watcher) = watcher.as_mut() {
            for folder in watcher.due() {
                if !pending_scans.contains(&folder) {
                    pending_scans.push_back(folder);
                }
            }
        }
        if checked_roots.elapsed() >= Duration::from_secs(5) {
            checked_roots = Instant::now();
            if let Ok(roots) = backend.library_roots() {
                let present: std::collections::HashSet<_> = roots
                    .iter()
                    .filter(|root| std::path::Path::new(root).is_dir())
                    .cloned()
                    .collect();
                if present != available_roots {
                    for root in present.difference(&available_roots) {
                        if !pending_scans.contains(root) && active_scan.as_ref() != Some(root) {
                            pending_scans.push_back(root.clone());
                        }
                    }
                    available_roots = present;
                    reconcile = true;
                }
            }
        }
        if reconcile {
            reconcile = false;
            let roots = backend.library_roots().unwrap_or_default();
            pending_scans.retain(|root| roots.contains(root));
            if let Some(watcher) = watcher.as_mut() {
                for error in watcher.sync(&roots) {
                    let _ = events.send(Event::Error(error));
                }
            }
            {
                if playback.navigation.is_compact() {
                    if let Some(query) = playback.navigation.context_query.as_ref() {
                        if let Ok(ids) = backend.context_ids(query) {
                            let current = if playback.path.is_empty() {
                                &session.path
                            } else {
                                &playback.path
                            };
                            let current_id = backend.id_for_path(current).ok().flatten();
                            playback.navigation.prune_compact(ids, current_id, |path| {
                                backend.id_for_path(path).ok().flatten().is_some()
                            });
                        }
                    }
                } else {
                    // Prune paths retained by a legacy session without loading
                    // the full catalog into the playback state.
                    let paths: std::collections::HashSet<_> = playback
                        .navigation
                        .order
                        .iter()
                        .chain(playback.navigation.manual.iter())
                        .chain(playback.navigation.history.iter())
                        .chain(playback.navigation.removed.iter())
                        .chain(playback.navigation.played.iter())
                        .cloned()
                        .collect();
                    let allowed = paths
                        .into_iter()
                        .filter(|path| backend.id_for_path(path).ok().flatten().is_some())
                        .collect();
                    playback.navigation.prune(&allowed);
                }
                if !playback.preloaded.is_empty() {
                    let mut planned = playback.navigation.clone();
                    let next = planned.next_available(
                        &playback.path,
                        false,
                        true,
                        |id| backend.path_for_id(id).ok().flatten(),
                        |path| std::path::Path::new(path).is_file(),
                    );
                    if next.as_deref() == Some(&playback.preloaded)
                        && backend
                            .id_for_path(&playback.preloaded)
                            .ok()
                            .flatten()
                            .is_some()
                    {
                        playback.planned_navigation = Some(planned);
                    } else {
                        let _ = cancel_preload(
                            &mut playback.preloaded,
                            &mut playback.planned_navigation,
                            || {
                                if audio {
                                    backend.playback_command(PlaybackCommand::ClearQueued)
                                } else {
                                    Ok(())
                                }
                            },
                        );
                    }
                }
                if !playback.path.is_empty()
                    && backend.id_for_path(&playback.path).ok().flatten().is_none()
                {
                    if audio {
                        let _ = backend.playback_command(PlaybackCommand::Stop);
                    }
                    playback.stopping_removed = playback.path.clone();
                    playback.path.clear();
                    playback.requested.clear();
                    playback.pending_session = None;
                    playback.preloaded.clear();
                    playback.planned_navigation = None;
                    revision.fetch_add(1, Ordering::Relaxed);
                    let _ = events.send(Event::Now(Track::default()));
                }
                let rows = playback
                    .navigation
                    .upcoming_limited(
                        &playback.path,
                        crate::navigation::QUEUE_PREVIEW_ROWS,
                        |id| backend.path_for_id(id).ok().flatten(),
                        |path| backend.id_for_path(path).ok().flatten(),
                    )
                    .into_iter()
                    .filter_map(|p| backend.track(&p).ok())
                    .collect();
                let _ = events.send(Event::Queue(rows));
                library_change_pending = true;
            }
        }
        match backend.snapshot() {
            Ok(mut snapshot) => {
                if !snapshot.path.is_empty() {
                    startup_restore = None;
                }
                if snapshot.output_revision != playback.output_revision {
                    playback.output_revision = snapshot.output_revision;
                    playback.preloaded.clear();
                    playback.planned_navigation = None;
                }
                // Audio commands are asynchronous: preserve the user's requested
                // volume while restoration or decoding is still in progress.
                if audio {
                    snapshot.volume = session.volume;
                }
                if !playback.stopping_removed.is_empty() {
                    if snapshot.path == playback.stopping_removed {
                        snapshot.path.clear();
                        snapshot.playing = false;
                        snapshot.position_ms = 0;
                        snapshot.duration_ms = 0;
                        snapshot.ended = playback.ended;
                    } else {
                        playback.stopping_removed.clear();
                    }
                }
                let had_pending_track = !playback.requested.is_empty();
                for error in playback
                    .collect_errors(&snapshot, |path| backend.id_for_path(path).ok().flatten())
                {
                    let _ = events.send(Event::Error(error));
                }
                if had_pending_track
                    && playback.requested.is_empty()
                    && window_open
                    && snapshot.path == playback.path
                {
                    playback.publish_queue(&backend, &events, &playback.path);
                }
                let started_track = snapshot.track_generation != playback.track_generation;
                playback.track_generation = snapshot.track_generation;
                if snapshot.path.is_empty()
                    || (started_track && snapshot.path == playback.requested)
                {
                    playback.stop_requested = false;
                }
                if started_track && snapshot.path == playback.requested {
                    playback.requested.clear();
                    playback.pending_session = None;
                }
                playback.observed_position = snapshot.position_ms;
                if snapshot.transitioned != playback.transitioned {
                    playback.transitioned = snapshot.transitioned;
                    if snapshot.path == playback.preloaded {
                        if let Some(planned) = playback.planned_navigation.take() {
                            playback.navigation = planned;
                        }
                    }
                    playback.planned_navigation = None;
                    playback.preloaded.clear();
                }
                if snapshot.path != playback.path {
                    playback.path = snapshot.path.clone();
                    let was_manual = playback.navigation.manual.contains(&playback.path);
                    playback.navigation.record(&playback.path);
                    if let Some(id) = backend.id_for_path(&playback.path).ok().flatten() {
                        playback.navigation.mark_id(id, was_manual);
                    }
                    if !playback.path.is_empty() {
                        let at = revision.fetch_add(1, Ordering::Relaxed) + 1;
                        if let Ok(track) = backend.track(&playback.path) {
                            let _ = events.send(Event::Now(track));
                        }
                        if window_open {
                            analysis_jobs.submit((at, playback.path.clone(), false));
                            if audio {
                                lyrics_jobs.submit((at, playback.path.clone(), false));
                            }
                            playback.publish_queue(&backend, &events, &playback.path);
                        }
                    } else {
                        revision.fetch_add(1, Ordering::Relaxed);
                        let _ = events.send(Event::Now(Track::default()));
                    }
                }
                let end_changed = snapshot.ended != playback.ended;
                playback.ended = snapshot.ended;
                if end_changed
                    && snapshot.ended_generation == snapshot.track_generation
                    && !snapshot.path.is_empty()
                    && !snapshot.playing
                    && playback.requested.is_empty()
                    && !playback.stop_requested
                {
                    let mut planned = playback.navigation.clone();
                    if let Some(next) = planned.next_available(
                        &playback.path,
                        false,
                        true,
                        |id| backend.path_for_id(id).ok().flatten(),
                        |path| std::path::Path::new(path).is_file(),
                    ) {
                        let was_manual = planned.manual.contains(&next);
                        if let Err(error) = playback.submit_play(planned, next, |target| {
                            backend.playback_command(PlaybackCommand::Advance(target.into()))
                        }) {
                            let _ = events.send(Event::Error(error));
                        } else if let Some(id) =
                            backend.id_for_path(&playback.requested).ok().flatten()
                        {
                            playback.navigation.mark_id(id, was_manual);
                        }
                    }
                }
                if audio
                    && settings.gapless
                    && snapshot.playing
                    && snapshot.duration_ms > 0
                    && snapshot.duration_ms.saturating_sub(snapshot.position_ms) <= 5000
                    && playback.preloaded.is_empty()
                {
                    let mut planned = playback.navigation.clone();
                    if let Some(next) = planned.next_available(
                        &playback.path,
                        false,
                        true,
                        |id| backend.path_for_id(id).ok().flatten(),
                        |path| std::path::Path::new(path).is_file(),
                    ) {
                        if backend
                            .playback_command(PlaybackCommand::QueueNext((&next).into()))
                            .is_ok()
                        {
                            playback.preloaded = next;
                            playback.planned_navigation = Some(planned);
                        }
                    }
                }
                let finished_scan = !snapshot.scanning && active_scan.take().is_some();
                if snapshot.revision != last_revision {
                    last_revision = snapshot.revision;
                    library_change_pending = true;
                }
                if library_change_pending && !snapshot.scanning {
                    library_change_pending = false;
                    let _ =
                        events.send(Event::Statistics(backend.statistics().unwrap_or_default()));
                    if finished_scan {
                        let _ = events.send(Event::LibraryScanned);
                    }
                    if !initial_statistics {
                        let _ = events.send(Event::LibraryChanged);
                    }
                    initial_statistics = false;
                }
                if !snapshot.scanning && pending_source_removals == 0 {
                    if finished_scan {
                        reconcile = true;
                    }
                    if let Some(folder) = pending_scans.pop_front() {
                        if let Err(error) = backend.start_scan(&folder) {
                            let _ = events.send(Event::Error(error));
                        } else {
                            active_scan = Some(folder);
                            if let Some(watcher) = watcher.as_mut() {
                                let roots = backend.library_roots().unwrap_or_default();
                                for error in watcher.sync(&roots) {
                                    let _ = events.send(Event::Error(error));
                                }
                            }
                        }
                    }
                }
                if saved.elapsed() >= Duration::from_secs(2) {
                    if audio {
                        let (path, position, navigation) =
                            playback.session_checkpoint(&snapshot, startup_restore.as_ref());
                        match session_writer.save(
                            &directory.join("slint-session.json"),
                            path,
                            position,
                            snapshot.volume,
                            navigation,
                        ) {
                            Ok(()) => session_save_failed = false,
                            Err(error) => {
                                if !session_save_failed {
                                    let _ = events.send(Event::Error(format!(
                                        "Could not save playback session: {error}"
                                    )));
                                }
                                session_save_failed = true;
                            }
                        }
                    }
                    saved = Instant::now();
                }
                if collection_path != snapshot.path
                    || collection_query != playback.navigation.context_query
                    || collection_cleared != playback.navigation.order_cleared
                {
                    collection_path = snapshot.path.clone();
                    collection_query = playback.navigation.context_query.clone();
                    collection_cleared = playback.navigation.order_cleared;
                    let active = backend
                        .id_for_path(&snapshot.path)
                        .ok()
                        .flatten()
                        .and_then(|id| playback.navigation.collection_for_id(id))
                        .cloned();
                    let _ = events.send(Event::PlaybackCollection(active));
                }
                let _ = events.send(Event::Playback(snapshot));
            }
            Err(error) => {
                let _ = events.send(Event::Error(error));
            }
        }
    }
    // Persist queued preferences without starting audio/device work during shutdown.
    let (volume, pending_settings) = shutdown_state(&requests, session.volume);
    if let Some(value) = pending_settings {
        if let Err(error) = write_json(&directory.join("slint-settings.json"), &value) {
            eprintln!("Could not save settings on shutdown: {error}");
        }
    }
    if audio {
        if let Ok(snapshot) = backend.snapshot() {
            let (path, position, navigation) =
                playback.session_checkpoint(&snapshot, startup_restore.as_ref());
            let session = Session {
                path: path.into(),
                position,
                volume,
                navigation: navigation.clone(),
            };
            if let Err(error) = write_json(&directory.join("slint-session.json"), &session) {
                eprintln!("Could not save playback session on shutdown: {error}");
            }
        }
    }
    backend.cancel_scan();
    backend.shutdown();
}

fn requeue_interrupted_scan(
    active: &mut Option<String>,
    pending: &mut std::collections::VecDeque<String>,
) {
    if let Some(root) = active.take() {
        if !pending.contains(&root) {
            pending.push_back(root);
        }
    }
}
