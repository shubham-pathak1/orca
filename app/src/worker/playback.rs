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
        play: impl FnOnce(&str) -> Result<(), String>,
    ) -> Result<(), String> {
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
            play,
        )?;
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
        let just_started =
            snapshot.path == self.requested && snapshot.track_generation != self.track_generation;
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
            && (snapshot.path != self.requested
                || snapshot.track_generation == self.track_generation)
            && errors.iter().any(|error| {
                error.starts_with("playback:play:")
                    || error.starts_with("playback:restore:")
                    || (error.starts_with("output:")
                        && snapshot.output.sample_rate == 0
                        && !snapshot.output.switching)
            })
        {
            self.requested.clear();
            if let Some(previous) = self.pending_session.take() {
                self.navigation = previous.navigation;
            }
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
        self.submit_play(planned, target, |target| {
            backend.playback_command(PlaybackCommand::Play((target).into()))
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
                    self.submit_play(planned, target, |target| {
                        backend.playback_command(PlaybackCommand::Play((target).into()))
                    })?;
                    self.navigation.mark_id(id, false);
                    self.preloaded.clear();
                    self.planned_navigation = None;
                }
            }
            CollectionAction::AddToQueue => {
                let mut all = collection;
                all.search.clear();
                let targets = backend.context_paths_limited(&all, 64)?;
                cancel_preload(&mut self.preloaded, &mut self.planned_navigation, || {
                    if audio {
                        backend.playback_command(PlaybackCommand::ClearQueued)
                    } else {
                        Ok(())
                    }
                })?;
                for target in targets {
                    if !self.can_add_queue_entry(&target) {
                        break;
                    }
                    if target != self.path && !self.navigation.manual.contains(&target) {
                        self.add_queue_entry(backend, target)?;
                    }
                }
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
                    self.submit_play(planned, next, |target| {
                        backend.playback_command(PlaybackCommand::Play((target).into()))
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
                if !self.can_add_queue_entry(&source) {
                    return Err("Queue is full (20 songs)".into());
                }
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
                self.submit_play(planned, source, |target| {
                    backend.playback_command(PlaybackCommand::Play((target).into()))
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

    fn can_add_queue_entry(&self, path: &str) -> bool {
        let has_room = |navigation: &Navigation| {
            navigation.manual.len() < crate::navigation::MANUAL_QUEUE_CAPACITY
                || navigation.manual.iter().any(|entry| entry == path)
        };
        has_room(&self.navigation)
            && self
                .pending_session
                .as_ref()
                .is_none_or(|pending| has_room(&pending.navigation))
    }

    fn edit_queues(&mut self, mut edit: impl FnMut(&mut Navigation, &str)) {
        edit(&mut self.navigation, &self.path);
        if let Some(previous) = &mut self.pending_session {
            edit(&mut previous.navigation, &previous.path);
        }
    }
}
