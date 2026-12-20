//! AppWorker-owned state; unrelated catalog changes cannot mutate playback plans.
use crate::{navigation::Navigation, playback_flow::PlaybackErrors};
use orca_services::types::Query;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

/// A cancelled generation stays cancelled even if automatic artwork is re-enabled.
#[derive(Default)]
pub(super) struct AutomaticArtworkControl {
    token: Mutex<Option<Arc<AtomicBool>>>,
}

impl AutomaticArtworkControl {
    pub(super) fn set_enabled(&self, enabled: bool, stop: &AtomicBool) {
        let mut token = self.token.lock().unwrap();
        if enabled && !stop.load(Ordering::Acquire) {
            if token.is_none() {
                *token = Some(Arc::new(AtomicBool::new(false)));
            }
        } else if let Some(previous) = token.take() {
            previous.store(true, Ordering::Release);
        }
    }

    pub(super) fn current(&self) -> Option<Arc<AtomicBool>> {
        self.token.lock().unwrap().clone()
    }
}
pub(super) struct PendingSession {
    pub path: String,
    pub position: u64,
    pub navigation: Navigation,
}

#[derive(Default)]
pub(super) struct PlaybackState {
    pub navigation: Navigation,
    pub path: String,
    pub requested: String,
    pub request_id: u64,
    pub pending_plans: Vec<(u64, PendingSession)>,
    pub pending_session: Option<PendingSession>,
    pub observed_position: u64,
    pub preloaded: String,
    pub planned_navigation: Option<Navigation>,
    pub ended: u64,
    pub track_generation: u64,
    pub stop_requested: bool,
    pub transitioned: u64,
    pub output_revision: u64,
    pub errors: PlaybackErrors,
    pub stopping_removed: String,
}
pub(super) struct CatalogState {
    pub query: Query,
    pub generation: u64,
    pub kind: String,
    pub ids: Vec<i64>,
}
impl Default for CatalogState {
    fn default() -> Self {
        Self {
            query: Query::default(),
            generation: 0,
            kind: "songs".into(),
            ids: Vec::new(),
        }
    }
}
