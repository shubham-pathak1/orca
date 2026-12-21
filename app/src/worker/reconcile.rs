//! Reconcile playback navigation with the scanned library.
use super::state::PlaybackState;
use crate::{playback_flow::cancel_preload, protocol::Event};
use orca_services::{
    types::{PlaybackCommand, Track},
    Backend,
};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc::Sender,
};

impl PlaybackState {
    pub(super) fn reconcile_library(
        &mut self,
        backend: &Backend,
        session_path: &str,
        audio: bool,
        revision: &AtomicU64,
        events: &Sender<Event>,
    ) {
        if self.navigation.is_compact() {
            if let Some(query) = self.navigation.context_query.as_ref() {
                if let Ok(ids) = backend.context_ids(query) {
                    let current = if self.path.is_empty() {
                        session_path
                    } else {
                        &self.path
                    };
                    let current_id = backend.id_for_path(current).ok().flatten();
                    self.navigation.prune_compact(ids, current_id, |path| {
                        backend.id_for_path(path).ok().flatten().is_some()
                    });
                }
            }
        } else {
            // Prune paths retained by a legacy session without loading
            // the full catalog into the playback state.
            let paths: std::collections::HashSet<_> = self
                .navigation
                .order
                .iter()
                .chain(self.navigation.manual.iter())
                .chain(self.navigation.history.iter())
                .chain(self.navigation.removed.iter())
                .chain(self.navigation.played.iter())
                .cloned()
                .collect();
            let allowed = paths
                .into_iter()
                .filter(|path| backend.id_for_path(path).ok().flatten().is_some())
                .collect();
            self.navigation.prune(&allowed);
        }
        if !self.preloaded.is_empty() {
            let mut planned = self.navigation.clone();
            let next = planned.next_available(
                &self.path,
                false,
                true,
                |id| backend.path_for_id(id).ok().flatten(),
                |path| std::path::Path::new(path).is_file(),
            );
            if next.as_deref() == Some(&self.preloaded)
                && backend
                    .id_for_path(&self.preloaded)
                    .ok()
                    .flatten()
                    .is_some()
            {
                self.planned_navigation = Some(planned);
            } else {
                let _ = cancel_preload(&mut self.preloaded, &mut self.planned_navigation, || {
                    if audio {
                        backend.playback_command(PlaybackCommand::ClearQueued)
                    } else {
                        Ok(())
                    }
                });
            }
        }
        if !self.path.is_empty() && backend.id_for_path(&self.path).ok().flatten().is_none() {
            if audio {
                let _ = backend.playback_command(PlaybackCommand::Stop);
            }
            self.stopping_removed = self.path.clone();
            self.path.clear();
            self.requested.clear();
            self.pending_session = None;
            self.pending_plans.clear();
            self.preloaded.clear();
            self.planned_navigation = None;
            revision.fetch_add(1, Ordering::Relaxed);
            let _ = events.send(Event::Now(Track::default()));
        }
        let rows = self
            .navigation
            .upcoming_limited(
                &self.path,
                crate::navigation::QUEUE_PREVIEW_ROWS,
                |id| backend.path_for_id(id).ok().flatten(),
                |path| backend.id_for_path(path).ok().flatten(),
            )
            .into_iter()
            .filter_map(|p| backend.track(&p).ok())
            .collect();
        let _ = events.send(Event::Queue(rows));
    }
}
