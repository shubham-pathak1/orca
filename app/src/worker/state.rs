//! AppWorker-owned state; unrelated catalog changes cannot mutate playback plans.
use crate::{navigation::Navigation, playback_flow::PlaybackErrors};
use orca_services::types::Query;
#[derive(Default)]
pub(super) struct PlaybackState {
    pub navigation: Navigation,
    pub path: String,
    pub requested: String,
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
