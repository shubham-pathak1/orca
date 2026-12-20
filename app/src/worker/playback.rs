//! Playback mutation policy lives with navigation and pending gapless plans.
use super::state::{CatalogState, PendingSession, PlaybackState};
use crate::{
    navigation::Navigation,
    playback_flow::{cancel_preload, submit_play},
    protocol::{CollectionAction, Event, PlayerAction, QueueAction},
};
use orca_services::types::{PlaybackCommand, Query, Snapshot};
use orca_services::Backend;
use std::sync::mpsc::Sender;
impl PlaybackState {
    pub(super) fn submit_play(
        &mut self,
        planned: Navigation,
        target: String,
        play: impl FnOnce(&str, u64) -> Result<(), String>,
    ) -> Result<(), String> {
        let id = self.request_id.wrapping_add(1).max(1);
        let previous_plan = (!self.requested.is_empty()).then(|| {
            (
                self.request_id,
                PendingSession {
                    path: self.requested.clone(),
                    position: 0,
                    navigation: self.navigation.clone(),
                },
            )
        });
        let previous = self.pending_session.is_none().then(|| PendingSession {
            path: self.path.clone(),
            position: self.observed_position,
            navigation: self.navigation.clone(),
        });
        submit_play(
            &mut self.navigation,
            &mut self.requested,
            planned,
            target,
            |path| play(path, id),
        )?;
        if let Some(plan) = previous_plan {
            self.pending_plans.push(plan);
        }
        self.request_id = id;
        if let Some(previous) = previous {
            self.pending_session = Some(previous);
        }
        Ok(())
    }

    pub(super) fn session_checkpoint<'a>(
        &'a self,
        snapshot: &'a Snapshot,
        startup_restore: Option<&'a (String, u64)>,
    ) -> (&'a str, u64, &'a Navigation) {
        let just_started = self.request_started(snapshot);
        if let Some((_, plan)) = self
            .pending_plans
            .iter()
            .find(|(id, _)| *id == snapshot.track_request_id)
        {
            if snapshot.path == plan.path {
                return (&plan.path, snapshot.position_ms, &plan.navigation);
            }
        }
        if let Some(pending) = self.pending_session.as_ref().filter(|_| !just_started) {
            let position = if snapshot.path == pending.path {
                snapshot.position_ms
            } else {
                pending.position
            };
            let (path, position) = if pending.path.is_empty() {
                startup_restore.map_or((pending.path.as_str(), position), |(path, position)| {
                    (path.as_str(), *position)
                })
            } else {
                (pending.path.as_str(), position)
            };
            return (path, position, &pending.navigation);
        }
        let (path, position) = if snapshot.path.is_empty() {
            startup_restore.map_or(
                (snapshot.path.as_str(), snapshot.position_ms),
                |(path, position)| (path.as_str(), *position),
            )
        } else {
            (snapshot.path.as_str(), snapshot.position_ms)
        };
        let navigation = if snapshot.transitioned != self.transitioned && path == self.preloaded {
            self.planned_navigation.as_ref().unwrap_or(&self.navigation)
        } else {
            &self.navigation
        };
        (path, position, navigation)
    }

    pub(super) fn request_started(&self, snapshot: &Snapshot) -> bool {
        !self.requested.is_empty()
            && snapshot.track_request_id == self.request_id
            && snapshot.path == self.requested
            && snapshot.track_generation != self.track_generation
    }

    pub(super) fn observe_intermediate(&mut self, snapshot: &Snapshot) {
        let Some(index) = self
            .pending_plans
            .iter()
            .position(|(id, plan)| *id == snapshot.track_request_id && plan.path == snapshot.path)
        else {
            return;
        };
        let (_, mut plan) = self.pending_plans.remove(index);
        self.pending_plans.drain(..index);
        plan.position = snapshot.position_ms;
        self.pending_session = Some(plan);
    }

    pub(super) fn publish_queue(&self, backend: &Backend, events: &Sender<Event>, current: &str) {
        let tracks = self
            .navigation
            .upcoming_limited(
                &self.path,
                crate::navigation::QUEUE_PREVIEW_ROWS,
                |id| backend.path_for_id(id).ok().flatten(),
                |path| backend.id_for_path(path).ok().flatten(),
            )
            .into_iter()
            .filter_map(|path| backend.track(&path).ok())
            .collect();
        let _ = events.send(Event::Queue(tracks));
        let neighbors = self
            .navigation
            .neighbors_compact(current, |id| backend.path_for_id(id).ok().flatten())
            .into_iter()
            .filter_map(|path| backend.track(&path).ok())
            .collect();
        let _ = events.send(Event::Neighbors(current.into(), neighbors));
    }

    pub(super) fn collect_errors(
        &mut self,
        snapshot: &Snapshot,
        id_for_path: impl FnOnce(&str) -> Option<i64>,
    ) -> Vec<String> {
        let errors = self.errors.collect(snapshot);
        if !self.requested.is_empty()
            && snapshot.error_request_id == self.request_id
            && !self.request_started(snapshot)
            && errors.iter().any(|error| {
                error.starts_with("playback:play:")
                    || error.starts_with("playback:restore:")
                    || ((error.starts_with("output:") || error.starts_with("playback:output:"))
                        && snapshot.output.sample_rate == 0
                        && !snapshot.output.switching)
            })
        {
            self.requested.clear();
            if let Some((_, plan)) = self
                .pending_plans
                .iter()
                .rev()
                .find(|(id, _)| *id == snapshot.track_request_id)
            {
                self.navigation = plan.navigation.clone();
                self.pending_session = None;
            } else if let Some(previous) = self.pending_session.take() {
                self.navigation = previous.navigation;
            }
            self.pending_plans.clear();
            if !snapshot.path.is_empty() {
                self.navigation
                    .reanchor(&snapshot.path, id_for_path(&snapshot.path));
            }
        }
        errors
    }

    pub(super) fn expand_cleared_search(
        &mut self,
        backend: &Backend,
        audio: bool,
        catalog: &CatalogState,
        latest_generation: u64,
    ) -> Result<bool, String> {
        if catalog.generation != latest_generation
            || catalog.ids.is_empty()
            || (catalog.kind != "songs" && catalog.query.kind.is_empty())
            || !self.navigation.can_expand_search(&catalog.query)
        {
            return Ok(false);
        }
        let current = if self.requested.is_empty() {
            &self.path
        } else {
            &self.requested
        };
        let current_id = backend.id_for_path(current)?;
        cancel_preload(&mut self.preloaded, &mut self.planned_navigation, || {
            if audio {
                backend.playback_command(PlaybackCommand::ClearQueued)
            } else {
                Ok(())
            }
        })?;
        self.navigation
            .expand_search(catalog.query.clone(), catalog.ids.clone(), current_id);
        Ok(true)
    }

    pub(super) fn play(
        &mut self,
        backend: &Backend,
        audio: bool,
        target: String,
        from_queue: bool,
        play_query: Query,
    ) -> Result<(), String> {
        if target.is_empty() || !audio {
            return Ok(());
        }
        let mut planned = self.navigation.clone();
        if !from_queue {
            let ids = backend.context_ids(&play_query)?;
            let id = backend
                .id_for_path(&target)?
                .ok_or("Song is no longer in the library")?;
            planned.compact_context(ids, play_query, id, &target);
        }
        let was_manual = planned.manual.iter().any(|path| path == &target);
        self.submit_play(planned, target, |target, id| {
            backend.playback_command(PlaybackCommand::TrackedPlay {
                path: target.into(),
                id,
                advance: false,
            })
        })?;
        if let Some(id) = backend.id_for_path(&self.requested)? {
            self.navigation.mark_id(id, was_manual);
        }
        self.preloaded.clear();
        self.planned_navigation = None;
        Ok(())
    }
    pub(super) fn collection(
        &mut self,
        backend: &Backend,
        audio: bool,
        action: CollectionAction,
        collection: Query,
    ) -> Result<(), String> {
        match action {
            CollectionAction::Play | CollectionAction::Toggle if audio => {
                if action == CollectionAction::Toggle {
                    let snapshot = backend.snapshot()?;
                    let active = backend
                        .id_for_path(&snapshot.path)?
                        .and_then(|id| self.navigation.collection_for_id(id));
                    if active.is_some_and(|query| {
                        query.kind == collection.kind
                            && query.key == collection.key
                            && query.secondary == collection.secondary
                    }) && (snapshot.duration_ms == 0
                        || snapshot.position_ms < snapshot.duration_ms)
                    {
                        return backend.playback_command(if snapshot.playing {
                            PlaybackCommand::Pause
                        } else {
                            PlaybackCommand::Resume
                        });
                    }
                }
                let ids = backend.context_ids(&collection)?;
                if let Some(id) = ids.first().copied() {
                    let Some(target) = backend.path_for_id(id)? else {
                        return Ok(());
                    };
                    let mut planned = self.navigation.clone();
                    planned.compact_context(ids, collection, id, &target);
                    self.submit_play(planned, target, |target, id| {
                        backend.playback_command(PlaybackCommand::TrackedPlay {
                            path: target.into(),
                            id,
                            advance: false,
                        })
                    })?;
                    self.navigation.mark_id(id, false);
                    self.preloaded.clear();
                    self.planned_navigation = None;
                }
            }
            CollectionAction::AddToQueue => {
                let mut all = collection;
                all.search.clear();
                let targets = backend.context_entries(&all)?;
                cancel_preload(&mut self.preloaded, &mut self.planned_navigation, || {
                    if audio {
                        backend.playback_command(PlaybackCommand::ClearQueued)
                    } else {
                        Ok(())
                    }
                })?;
                self.edit_queues(|navigation, current| {
                    navigation.append_collection(current, &targets);
                });
            }
            _ => {}
        }
        Ok(())
    }
    pub(super) fn command(
        &mut self,
        backend: &Backend,
        events: &Sender<Event>,
        audio: bool,
        action: PlayerAction,
    ) -> Result<(), String> {
        match action {
            PlayerAction::Toggle if audio => {
                let snapshot = backend.snapshot()?;
                backend.playback_command(if snapshot.playing {
                    PlaybackCommand::Pause
                } else {
                    PlaybackCommand::Resume
                })?;
            }
            PlayerAction::Shuffle => {
                cancel_preload(&mut self.preloaded, &mut self.planned_navigation, || {
                    if audio {
                        backend.playback_command(PlaybackCommand::ClearQueued)
                    } else {
                        Ok(())
                    }
                })?;
                let shuffle = !self.navigation.shuffle;
                self.edit_queues(|navigation, _| navigation.shuffle = shuffle);
                let _ = events.send(Event::Modes(
                    self.navigation.shuffle,
                    self.navigation.repeat,
                ));
            }
            PlayerAction::Repeat => {
                cancel_preload(&mut self.preloaded, &mut self.planned_navigation, || {
                    if audio {
                        backend.playback_command(PlaybackCommand::ClearQueued)
                    } else {
                        Ok(())
                    }
                })?;
                let repeat = (self.navigation.repeat + 1) % 3;
                self.edit_queues(|navigation, _| navigation.repeat = repeat);
                let _ = events.send(Event::Modes(
                    self.navigation.shuffle,
                    self.navigation.repeat,
                ));
            }
            action @ (PlayerAction::Next | PlayerAction::Previous) if audio => {
                let current = if self.requested.is_empty() {
                    &self.path
                } else {
                    &self.requested
                };
                let mut planned = self.navigation.clone();
                if let Some(next) = planned.next_available(
                    current,
                    action == PlayerAction::Previous,
                    false,
                    |id| backend.path_for_id(id).ok().flatten(),
                    |path| std::path::Path::new(path).is_file(),
                ) {
                    let was_manual = planned.manual.contains(&next);
                    self.submit_play(planned, next, |target, id| {
                        backend.playback_command(PlaybackCommand::TrackedPlay {
                            path: target.into(),
                            id,
                            advance: false,
                        })
                    })?;
                    if let Some(id) = backend.id_for_path(&self.requested)? {
                        self.navigation.mark_id(id, was_manual);
                    }
                    self.preloaded.clear();
                    self.planned_navigation = None;
                }
            }
            PlayerAction::QueuePreview => {}
            PlayerAction::Pause if audio => backend.playback_command(PlaybackCommand::Pause)?,
            PlayerAction::Resume if audio => backend.playback_command(PlaybackCommand::Resume)?,
            PlayerAction::Stop if audio => backend.playback_command(PlaybackCommand::Stop)?,
            PlayerAction::Letter(_) => {}
            _ => {}
        }
        Ok(())
    }
    pub(super) fn queue(
        &mut self,
        backend: &Backend,
        audio: bool,
        action: QueueAction,
    ) -> Result<(), String> {
        if !matches!(action, QueueAction::Play(_)) {
            cancel_preload(&mut self.preloaded, &mut self.planned_navigation, || {
                if audio {
                    backend.playback_command(PlaybackCommand::ClearQueued)
                } else {
                    Ok(())
                }
            })?;
        }
        match action {
            QueueAction::Add(source) => {
                self.add_queue_entry(backend, source)?;
            }
            QueueAction::Remove(source) => {
                let id = backend.id_for_path(&source)?;
                self.edit_queues(|navigation, current| {
                    navigation.remove_compact(current, &source, id)
                });
            }
            QueueAction::Clear => self.edit_queues(Navigation::clear_compact),
            QueueAction::Move { source, target } => self.edit_queues(|navigation, current| {
                navigation.reorder_compact(
                    current,
                    &source,
                    &target,
                    |id| backend.path_for_id(id).ok().flatten(),
                    |path| backend.id_for_path(path).ok().flatten(),
                )
            }),
            QueueAction::Play(source) if audio => {
                let planned = self.navigation.clone();
                let was_manual = planned.manual.contains(&source);
                self.submit_play(planned, source, |target, id| {
                    backend.playback_command(PlaybackCommand::TrackedPlay {
                        path: target.into(),
                        id,
                        advance: false,
                    })
                })?;
                if let Some(id) = backend.id_for_path(&self.requested)? {
                    self.navigation.mark_id(id, was_manual);
                }
                self.preloaded.clear();
                self.planned_navigation = None;
            }
            _ => {}
        }
        Ok(())
    }

    fn add_queue_entry(&mut self, backend: &Backend, path: String) -> Result<(), String> {
        let id = backend.id_for_path(&path)?;
        self.edit_queues(|navigation, _| {
            if let Some(id) = id {
                navigation.removed_ids.remove(&id);
            }
            navigation.removed.remove(&path);
            navigation.manual.retain(|entry| entry != &path);
            navigation.manual.push(path.clone());
        });
        Ok(())
    }

    fn edit_queues(&mut self, mut edit: impl FnMut(&mut Navigation, &str)) {
        let current = if self.requested.is_empty() {
            &self.path
        } else {
            &self.requested
        };
        edit(&mut self.navigation, current);
        for (_, plan) in &mut self.pending_plans {
            edit(&mut plan.navigation, &plan.path);
        }
        if let Some(previous) = &mut self.pending_session {
            edit(&mut previous.navigation, &previous.path);
        }
    }
}
