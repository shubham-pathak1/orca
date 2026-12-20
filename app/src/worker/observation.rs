//! Reconcile audio snapshots, pending requests and gapless transitions.
use super::state::PlaybackState;
use crate::{jobs::LatestJob, protocol::Event};
use orca_services::{
    types::{PlaybackCommand, Snapshot, Track},
    Backend,
};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc::Sender,
};

pub(super) struct PlaybackObservation<'a> {
    pub backend: &'a Backend,
    pub events: &'a Sender<Event>,
    pub revision: &'a AtomicU64,
    pub analysis_jobs: &'a LatestJob<(u64, String, bool)>,
    pub lyrics_jobs: &'a LatestJob<(u64, String, bool)>,
    pub audio: bool,
    pub window_open: bool,
    pub gapless: bool,
}

impl PlaybackState {
    pub(super) fn observe(&mut self, snapshot: &mut Snapshot, context: PlaybackObservation<'_>) {
        let PlaybackObservation {
            backend,
            events,
            revision,
            analysis_jobs,
            lyrics_jobs,
            audio,
            window_open,
            gapless,
        } = context;
        if snapshot.output_revision != self.output_revision {
            self.output_revision = snapshot.output_revision;
            self.preloaded.clear();
            self.planned_navigation = None;
        }
        if !self.stopping_removed.is_empty() {
            if snapshot.path == self.stopping_removed {
                snapshot.path.clear();
                snapshot.playing = false;
                snapshot.position_ms = 0;
                snapshot.duration_ms = 0;
                snapshot.ended = self.ended;
            } else {
                self.stopping_removed.clear();
            }
        }
        let had_pending_track = !self.requested.is_empty();
        for error in self.collect_errors(snapshot, |path| backend.id_for_path(path).ok().flatten())
        {
            let _ = events.send(Event::Error(error));
        }
        if had_pending_track
            && self.requested.is_empty()
            && window_open
            && snapshot.path == self.path
        {
            self.publish_queue(backend, events, &self.path);
        }
        let started_track = snapshot.track_generation != self.track_generation;
        let requested_started = self.request_started(snapshot);
        self.track_generation = snapshot.track_generation;
        if snapshot.path.is_empty() || requested_started {
            self.stop_requested = false;
        }
        if requested_started {
            self.requested.clear();
            self.pending_session = None;
            self.pending_plans.clear();
        } else if started_track && !self.requested.is_empty() {
            self.observe_intermediate(snapshot);
        }
        self.observed_position = snapshot.position_ms;
        if snapshot.transitioned != self.transitioned {
            self.transitioned = snapshot.transitioned;
            if snapshot.path == self.preloaded {
                if let Some(planned) = self.planned_navigation.take() {
                    self.navigation = planned;
                }
            }
            self.planned_navigation = None;
            self.preloaded.clear();
        }
        if snapshot.path != self.path {
            self.path = snapshot.path.clone();
            if self.requested.is_empty() {
                let was_manual = self.navigation.manual.contains(&self.path);
                self.navigation.record(&self.path);
                if let Some(id) = backend.id_for_path(&self.path).ok().flatten() {
                    self.navigation.mark_id(id, was_manual);
                }
            }
            if !self.path.is_empty() {
                let at = revision.fetch_add(1, Ordering::Relaxed) + 1;
                if let Ok(track) = backend.track(&self.path) {
                    let _ = events.send(Event::Now(track));
                }
                if window_open {
                    analysis_jobs.submit((at, self.path.clone(), false));
                    if audio {
                        lyrics_jobs.submit((at, self.path.clone(), false));
                    }
                    self.publish_queue(backend, events, &self.path);
                }
            } else {
                revision.fetch_add(1, Ordering::Relaxed);
                let _ = events.send(Event::Now(Track::default()));
            }
        }
        let end_changed = snapshot.ended != self.ended;
        self.ended = snapshot.ended;
        if end_changed
            && snapshot.ended_generation == snapshot.track_generation
            && !snapshot.path.is_empty()
            && !snapshot.playing
            && self.requested.is_empty()
            && !self.stop_requested
        {
            let mut planned = self.navigation.clone();
            if let Some(next) = planned.next_available(
                &self.path,
                false,
                true,
                |id| backend.path_for_id(id).ok().flatten(),
                |path| std::path::Path::new(path).is_file(),
            ) {
                let was_manual = planned.manual.contains(&next);
                if let Err(error) = self.submit_play(planned, next, |target, id| {
                    backend.playback_command(PlaybackCommand::TrackedPlay {
                        path: target.into(),
                        id,
                        advance: true,
                    })
                }) {
                    let _ = events.send(Event::Error(error));
                } else if let Some(id) = backend.id_for_path(&self.requested).ok().flatten() {
                    self.navigation.mark_id(id, was_manual);
                }
            }
        }
        if audio
            && gapless
            && snapshot.playing
            && self.requested.is_empty()
            && !self.stop_requested
            && snapshot.duration_ms > 0
            && snapshot.duration_ms.saturating_sub(snapshot.position_ms) <= 5000
            && self.preloaded.is_empty()
        {
            let mut planned = self.navigation.clone();
            if let Some(next) = planned.next_available(
                &self.path,
                false,
                true,
                |id| backend.path_for_id(id).ok().flatten(),
                |path| std::path::Path::new(path).is_file(),
            ) {
                if backend
                    .playback_command(PlaybackCommand::QueueNext((&next).into()))
                    .is_ok()
                {
                    self.preloaded = next;
                    self.planned_navigation = Some(planned);
                }
            }
        }
    }
}
