//! Run the service request loop and coordinate catalog, playback and scan state.
use super::observation::PlaybackObservation;
use super::scanning::ScanCoordinator;
use super::state::{AutomaticArtworkControl, CatalogState, PlaybackState};
use super::{catalog_letter_index, metadata, playlists, shutdown_state};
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
    let mut session_save_failed = false;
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
        if let Err(error) = backend.playback_command(PlaybackCommand::Equalizer(settings.equalizer))
        {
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
    let mut scans = ScanCoordinator::new(&backend, &events);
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
                            playback.pending_plans.clear();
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
                    Request::Folder(folder) => scans.enqueue(folder),
                    Request::FolderPreview {
                        root,
                        current,
                        adding,
                        revision,
                    } => scans.preview_folder(
                        &mut backend,
                        &events,
                        root,
                        current,
                        adding,
                        revision,
                    )?,
                    Request::AddFolder(root, rules) => {
                        let root = backend.add_folder_with_rules(&root, &rules)?;
                        scans.source_edited(root);
                    }
                    Request::SetFolderRule {
                        root,
                        path,
                        mode,
                        revision,
                    } => {
                        scans.set_folder_rule(&mut backend, &events, root, path, mode, revision)?
                    }
                    Request::Reconcile => {
                        scans.request_reconcile();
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
                        scans.source_changed();
                    }
                    Request::CollectionDraft(value) => {
                        let _ = events.send(Event::CollectionDraft(value));
                    }
                    Request::Refresh => {
                        scans.request_reconcile();
                        for folder in backend.library_roots()? {
                            scans.enqueue(folder);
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
                                // A rejected enqueue also emits a completion.
                                scans.source_removal_started();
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
                                .map(|id| i32::try_from(*id))
                                .collect::<Result<Vec<_>, _>>()
                                .unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        let _ =
                            events.send(Event::PlaylistRangeLoaded(catalog.generation, token, ids));
                    }
                    Request::PlaylistChoices(song_id) => {
                        playlists::choices(&backend, &events, song_id)?
                    }
                    Request::LikedStatus(song_id) => {
                        playlists::liked_status(&backend, &events, song_id)?
                    }
                    Request::ToggleLiked(song_id) => {
                        playlists::toggle_liked(&backend, &events, song_id, &mut scans)?
                    }
                    Request::Playlist(edit) => {
                        playlists::edit(&backend, &events, edit, &mut scans)?
                    }
                    Request::Equalizer(equalizer) if audio => {
                        backend.playback_command(PlaybackCommand::Equalizer(equalizer))?;
                    }
                    Request::Equalizer(_) => {}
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
                        if audio && settings.equalizer != value.equalizer {
                            if let Err(error) = backend
                                .playback_command(PlaybackCommand::Equalizer(value.equalizer))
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
        scans.poll_sources(&backend);
        if scans.take_reconcile(&backend, &events) {
            playback.reconcile_library(&backend, &session.path, audio, &revision, &events);
            scans.library_changed();
        }
        match backend.snapshot() {
            Ok(mut snapshot) => {
                if !snapshot.path.is_empty() {
                    startup_restore = None;
                }
                // Keep the requested volume while audio commands are still in flight.
                if audio {
                    snapshot.volume = session.volume;
                }
                playback.observe(
                    &mut snapshot,
                    PlaybackObservation {
                        backend: &backend,
                        events: &events,
                        revision: &revision,
                        analysis_jobs: &analysis_jobs,
                        lyrics_jobs: &lyrics_jobs,
                        audio,
                        window_open,
                        gapless: settings.gapless,
                    },
                );
                scans.observe(&mut backend, &snapshot, &events);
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
