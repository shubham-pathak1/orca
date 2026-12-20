//! Run cancellable media, artwork and operation jobs outside the UI thread.
use crate::jobs::LatestReceiver;
use crate::{operation_dispatch, protocol::Event};
use orca_services::{
    new_backend,
    operation_types::{OperationError, OperationRequest},
    PlaybackLyrics,
};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, Sender},
        Arc,
    },
    thread,
    time::Duration,
};
// Whole-library fetching is disabled pending provider cooldown and retry rework.
const BULK_ARTWORK_ENABLED: bool = false;

pub(super) struct BackgroundWorkers {
    pub romanization_generation: Arc<AtomicU64>,
    pub romanization_rx:
        LatestReceiver<(u64, Vec<String>, orca_services::types::RomanizationPolicy)>,
    pub bulk_cancel: Arc<AtomicBool>,
    pub artwork_rx: LatestReceiver<orca_services::operation_types::ArtworkDemand>,
    pub directory: PathBuf,
    pub stop: Arc<AtomicBool>,
    pub events: Sender<Event>,
    pub auto_artwork_cancel: Arc<super::state::AutomaticArtworkControl>,
    pub analysis_generation: Arc<AtomicU64>,
    pub operation_rx: Receiver<OperationRequest>,
    pub analysis_rx: LatestReceiver<(u64, String, bool)>,
    pub lyrics_rx: LatestReceiver<(u64, String, bool)>,
}
pub(super) fn spawn_background_workers(workers: BackgroundWorkers) -> Vec<thread::JoinHandle<()>> {
    let BackgroundWorkers {
        romanization_generation,
        romanization_rx,
        bulk_cancel,
        artwork_rx,
        directory,
        stop,
        events,
        auto_artwork_cancel,
        analysis_generation,
        operation_rx,
        analysis_rx,
        lyrics_rx,
    } = workers;
    let mut handles = Vec::new();
    {
        let cache = orca_services::RomanizationCache::new(&directory);
        let stop = stop.clone();
        let events = events.clone();
        handles.push(thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let Some((generation, lines, policy)) = romanization_rx.receive(&stop) else {
                    break;
                };
                let cancelled = || {
                    stop.load(Ordering::Relaxed)
                        || generation != romanization_generation.load(Ordering::Relaxed)
                };
                if lines.is_empty() || cancelled() {
                    continue;
                }
                if let Ok(result) = cache.get(&lines, &policy, cancelled) {
                    if !cancelled() {
                        let _ = events.send(Event::Romanized(generation, result));
                    }
                }
            }
        }));
    }

    {
        let directory = directory.clone();
        let stop = stop.clone();
        let events = events.clone();
        let auto_artwork_cancel = auto_artwork_cancel.clone();
        handles.push(thread::spawn(move || {
            let mut backend = None;
            let mut automatic_jobs = std::collections::VecDeque::new();
            let mut artwork_batch = operation_dispatch::AutomaticArtworkBatch::default();
            let mut bulk_running = false;
            let mut bulk_retry_at: Option<std::time::Instant> = None;
            let mut artwork_published = std::time::Instant::now();
            let mut latest_demand = None;
            let mut last_token: Option<Arc<AtomicBool>> = None;
            let mut attempted = std::collections::HashSet::new();
            let mut refill = false;
            while !stop.load(Ordering::Relaxed) {
                let update = artwork_rx.try_receive();
                let token = auto_artwork_cancel.current();
                let enabled = token.is_some();
                let changed = update.is_some()
                    || match (&token, &last_token) {
                        (Some(current), Some(previous)) => !Arc::ptr_eq(current, previous),
                        (None, None) => false,
                        _ => true,
                    };
                if let Some(demand) = update {
                    latest_demand = Some(demand);
                }
                last_token = token.clone();
                if changed {
                    attempted.clear();
                    refill = true;
                    automatic_jobs.clear();
                    // The debounced Settings message can arrive after the UI's
                    // first viewport snapshot. Keep it until enabling commits.
                    if let (true, Some(demand)) = (enabled, latest_demand.as_ref()) {
                        if backend.is_none() {
                            backend = new_backend(&directory.to_string_lossy(), false).ok();
                        }
                        if let Some(backend) = backend.as_ref() {
                            automatic_jobs = backend
                                .artwork_demand_jobs_excluding(demand, &attempted)
                                .unwrap_or_default()
                                .into();
                        }
                    }
                }
                if !enabled {
                    automatic_jobs.clear();
                }
                if enabled && refill && automatic_jobs.is_empty() {
                    refill = false;
                    if let (Some(backend), Some(demand)) =
                        (backend.as_ref(), latest_demand.as_ref())
                    {
                        automatic_jobs = backend
                            .artwork_demand_jobs_excluding(demand, &attempted)
                            .unwrap_or_default()
                            .into();
                    }
                }
                if (automatic_jobs.is_empty()
                    || artwork_published.elapsed() >= Duration::from_secs(3))
                    && artwork_batch.finish()
                {
                    let _ = events.send(Event::AutomaticArtworkUpdated);
                    artwork_published = std::time::Instant::now();
                }
                let (request, automatic) = match operation_rx.try_recv() {
                    Ok(request) => (request, false),
                    Err(_) if !automatic_jobs.is_empty() => {
                        (automatic_jobs.pop_front().unwrap(), true)
                    }
                    Err(_)
                        if BULK_ARTWORK_ENABLED
                            && bulk_running
                            && bulk_retry_at.is_none_or(|at| at <= std::time::Instant::now()) =>
                    {
                        let backend = backend.as_ref().unwrap();
                        match backend.artwork_bulk_step(&bulk_cancel) {
                            Ok((mut progress, changed)) => {
                                bulk_retry_at = progress.waiting.then(|| {
                                    std::time::Instant::now()
                                        + Duration::from_millis(progress.retry_after_ms.max(1))
                                });
                                bulk_running =
                                    !progress.complete && !bulk_cancel.load(Ordering::Relaxed);
                                progress.running = bulk_running;
                                if changed {
                                    let _ = events.send(Event::AutomaticArtworkUpdated);
                                }
                                let _ = events.send(Event::Operation(
                                    OperationRequest::ArtworkBulk(
                                        orca_services::operation_types::ArtworkBulkAction::Status,
                                    ),
                                    orca_services::operation_types::OperationResult::ArtworkBulk(
                                        progress,
                                    ),
                                ));
                            }
                            Err(error) => {
                                bulk_running = false;
                                let _ = events.send(Event::OperationFailed(
                                    OperationRequest::ArtworkBulk(
                                        orca_services::operation_types::ArtworkBulkAction::Pause,
                                    ),
                                    OperationError::Failed(error),
                                ));
                            }
                        }
                        continue;
                    }
                    Err(_) => match operation_rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(request) => (request, false),
                        Err(_) => continue,
                    },
                };
                if !BULK_ARTWORK_ENABLED && matches!(&request, OperationRequest::ArtworkBulk(_)) {
                    let _ = events.send(Event::OperationFailed(
                        request,
                        OperationError::Unavailable(
                            "Whole-library artwork fetching is disabled.".into(),
                        ),
                    ));
                    continue;
                }
                if backend.is_none() {
                    match new_backend(&directory.to_string_lossy(), false) {
                        Ok(value) => backend = Some(value),
                        Err(error) => {
                            let _ = events.send(Event::OperationFailed(
                                request,
                                OperationError::Unavailable(error),
                            ));
                            continue;
                        }
                    }
                }
                if automatic {
                    let Some(token) = token else { continue };
                    if token.load(Ordering::Acquire) || stop.load(Ordering::Acquire) {
                        continue;
                    }
                    let result = backend
                        .as_ref()
                        .unwrap()
                        .execute_cancellable(&request, &token);
                    if !stop.load(Ordering::Acquire) {
                        artwork_batch.record(&result);
                    }
                    if !stop.load(Ordering::Acquire) && !token.load(Ordering::Acquire) {
                        if let OperationRequest::FetchCoverAuto(fetch) = &request {
                            attempted.insert(orca_services::operation_types::CollectionIdentity {
                                kind: fetch.kind.clone(),
                                key: if fetch.kind
                                    == orca_services::operation_types::CollectionKind::Albums
                                {
                                    fetch.album.clone()
                                } else {
                                    fetch.key.clone()
                                },
                                secondary: fetch.artist.clone(),
                            });
                            refill = true;
                        }
                    }
                    continue;
                }
                if let OperationRequest::ArtworkBulk(action) = &request {
                    use orca_services::operation_types::{ArtworkBulkAction, OperationResult};
                    match backend.as_ref().unwrap().artwork_bulk_control(action) {
                        Ok(mut progress) => {
                            if !matches!(action, ArtworkBulkAction::Status) {
                                bulk_retry_at = None;
                            }
                            match action {
                                ArtworkBulkAction::Start | ArtworkBulkAction::Resume => {
                                    bulk_running = progress.started && !progress.complete;
                                    bulk_cancel.store(!bulk_running, Ordering::Relaxed);
                                }
                                ArtworkBulkAction::Pause => {
                                    bulk_running = false;
                                }
                                ArtworkBulkAction::Status => {}
                            }
                            progress.running = bulk_running;
                            progress.waiting = bulk_running
                                && bulk_retry_at.is_some_and(|at| at > std::time::Instant::now());
                            let _ = events.send(Event::Operation(
                                request,
                                OperationResult::ArtworkBulk(progress),
                            ));
                        }
                        Err(error) => {
                            let _ = events.send(Event::OperationFailed(
                                request,
                                OperationError::Failed(error),
                            ));
                        }
                    }
                    continue;
                }
                operation_dispatch::execute(backend.as_ref().unwrap(), &events, request, &stop);
            }
        }));
    }
    for (jobs, network) in [(analysis_rx, false), (lyrics_rx, true)] {
        let directory = directory.clone();
        let events = events.clone();
        let stop = stop.clone();
        let generation = analysis_generation.clone();
        handles.push(thread::spawn(move || {
            let mut backend = None;
            while !stop.load(Ordering::Relaxed) {
                let Some(job) = jobs.receive(&stop) else {
                    break;
                };
                let (revision, path, refresh) = job;
                if revision != generation.load(Ordering::Relaxed) {
                    continue;
                }
                if backend.is_none() {
                    match new_backend(&directory.to_string_lossy(), false) {
                        Ok(value) => backend = Some(value),
                        Err(error) => {
                            if network {
                                eprintln!(
                                    "Orca: lyrics worker could not open its backend: {error}"
                                );
                                if !stop.load(Ordering::Relaxed)
                                    && revision == generation.load(Ordering::Relaxed)
                                {
                                    let _ = events.send(Event::Lyrics(
                                        revision,
                                        String::new(),
                                        "Couldn't fetch lyrics. Please try again later.".into(),
                                        refresh,
                                    ));
                                }
                            } else {
                                let _ = events.send(Event::Error(error));
                            }
                            continue;
                        }
                    }
                }
                let backend = backend.as_ref().unwrap();
                if network {
                    let lyrics = backend.resolve_playback_lyrics(&path, refresh, &stop, || {
                        revision != generation.load(Ordering::Relaxed)
                    });
                    if !stop.load(Ordering::Relaxed)
                        && revision == generation.load(Ordering::Relaxed)
                    {
                        let (text, status) = match lyrics {
                            Ok(PlaybackLyrics::Text(text)) if !text.is_empty() => {
                                (text, String::new())
                            }
                            Ok(PlaybackLyrics::Text(_)) => {
                                (String::new(), "Lyrics not found.".into())
                            }
                            Ok(PlaybackLyrics::Cleared) => {
                                let _ = events.send(Event::LyricsCleared(revision));
                                continue;
                            }
                            Err(error)
                                if error == "Lyrics not found"
                                    || error == "No lyrics found for a matching recording" =>
                            {
                                (String::new(), "Lyrics not found.".into())
                            }
                            Err(_) => (
                                String::new(),
                                "Couldn't fetch lyrics. Please try again later.".into(),
                            ),
                        };
                        let _ = events.send(Event::Lyrics(revision, text, status, refresh));
                    }
                } else {
                    let text = backend.lyrics(&path).unwrap_or_default();
                    // An empty local result must not overwrite the network
                    // worker's final status if it finishes first.
                    if !text.is_empty()
                        && !stop.load(Ordering::Relaxed)
                        && revision == generation.load(Ordering::Relaxed)
                    {
                        let _ = events.send(Event::LocalLyrics(revision, text.clone()));
                    }
                    let peaks = backend
                        .waveform_cancellable(&path, 720, || {
                            stop.load(Ordering::Relaxed)
                                || revision != generation.load(Ordering::Relaxed)
                        })
                        .unwrap_or_default();
                    if !stop.load(Ordering::Relaxed)
                        && revision == generation.load(Ordering::Relaxed)
                    {
                        let _ = events.send(Event::Analysis(revision, path, text, peaks));
                    }
                }
            }
        }));
    }
    handles
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::latest_channel;
    use std::{fs, sync::mpsc};

    #[test]
    fn backend_open_failure_completes_lyrics_refresh() {
        let path = std::env::temp_dir().join(format!("orca-lyrics-backend-{}", std::process::id()));
        fs::write(&path, []).unwrap();
        let (events, results) = mpsc::channel();
        let (romanization, romanization_rx) = latest_channel();
        let (_artwork, artwork_rx) = latest_channel();
        let (_operations, operation_rx) = mpsc::channel();
        let (analysis, analysis_rx) = latest_channel();
        let (lyrics, lyrics_rx) = latest_channel();
        let stop = Arc::new(AtomicBool::new(false));
        let workers = spawn_background_workers(BackgroundWorkers {
            romanization_generation: Default::default(),
            romanization_rx,
            bulk_cancel: Default::default(),
            artwork_rx,
            directory: path.clone(),
            stop: stop.clone(),
            events,
            auto_artwork_cancel: Arc::new(crate::worker::state::AutomaticArtworkControl::default()),
            analysis_generation: Arc::new(AtomicU64::new(4)),
            operation_rx,
            analysis_rx,
            lyrics_rx,
        });
        lyrics.submit((4, "song.flac".into(), true));
        let result = results.recv_timeout(Duration::from_secs(3));
        stop.store(true, Ordering::Relaxed);
        romanization.wake();
        analysis.wake();
        lyrics.wake();
        for worker in workers {
            worker.join().unwrap();
        }
        fs::remove_file(path).unwrap();
        assert!(matches!(result, Ok(Event::Lyrics(4, text, status, true))
            if text.is_empty() && status == "Couldn't fetch lyrics. Please try again later."));
    }
}
