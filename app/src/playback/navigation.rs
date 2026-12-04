use orca_services::types::Query;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

/// The queue panel intentionally renders only a small window. The underlying
/// manual queue is not capped so adding a collection never silently loses its
/// later tracks.
pub(crate) const QUEUE_PREVIEW_ROWS: usize = 21;

#[derive(Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Navigation {
    pub order: Vec<String>,
    /// Song IDs retain the collection order without duplicating file paths.
    pub order_ids: Arc<Vec<i64>>,
    pub context_query: Option<Query>,
    pub order_cursor: Option<usize>,
    pub removed_ids: HashSet<i64>,
    consumed_manual_ids: HashSet<i64>,
    pub played_ids: HashSet<i64>,
    pub order_cleared: bool,
    pub manual: Vec<String>,
    pub removed: HashSet<String>,
    pub played: HashSet<String>,
    pub history: Vec<String>,
    pub cursor: Option<usize>,
    pub shuffle: bool,
    pub repeat: u8,
    seed: u64,
}
impl Navigation {
    /// A queued track outside the source collection must not light its play button.
    pub fn collection_for_id(&self, id: i64) -> Option<&Query> {
        if self.order_cleared || !self.order_ids.contains(&id) {
            return None;
        }
        self.context_query
            .as_ref()
            .filter(|query| !query.kind.is_empty())
    }
    pub fn compact_context(&mut self, ids: Vec<i64>, query: Query, current_id: i64, current: &str) {
        self.order.clear();
        self.order_ids = Arc::new(ids);
        self.context_query = Some(query);
        self.order_cursor = self.order_ids.iter().position(|id| *id == current_id);
        self.removed_ids.clear();
        self.consumed_manual_ids.clear();
        self.played_ids.clear();
        self.order_cleared = false;
        self.removed.clear();
        self.played.clear();
        self.history.clear();
        self.cursor = None;
        self.record(current);
        self.mark_id(current_id, false);
    }
    pub fn mark_id(&mut self, id: i64, was_manual: bool) {
        if self.is_compact() {
            if was_manual && self.order_ids.contains(&id) {
                self.consumed_manual_ids.insert(id);
            } else if !self.consumed_manual_ids.contains(&id) {
                self.order_cursor = self
                    .order_cursor
                    .filter(|at| self.order_ids.get(*at) == Some(&id))
                    .or_else(|| self.order_ids.iter().position(|value| *value == id))
                    .or(self.order_cursor);
            }
            self.played_ids.insert(id);
        }
    }
    pub fn is_compact(&self) -> bool {
        self.context_query.is_some() || !self.order_ids.is_empty()
    }
    pub fn migrate_legacy(
        &mut self,
        ids: Vec<i64>,
        current_id: Option<i64>,
        removed_ids: HashSet<i64>,
        played_ids: HashSet<i64>,
    ) {
        self.order.clear();
        self.order_ids = Arc::new(ids);
        self.order_cursor =
            current_id.and_then(|id| self.order_ids.iter().position(|value| *value == id));
        self.removed_ids = removed_ids;
        self.played_ids = played_ids;
        self.removed.clear();
        self.played.clear();
    }
    pub fn next_compact(
        &mut self,
        current: &str,
        backwards: bool,
        automatic: bool,
        resolve: impl FnMut(i64) -> Option<String>,
    ) -> Option<String> {
        self.next_available(current, backwards, automatic, resolve, |_| true)
    }
    pub fn next_available(
        &mut self,
        current: &str,
        backwards: bool,
        automatic: bool,
        mut resolve: impl FnMut(i64) -> Option<String>,
        mut available: impl FnMut(&str) -> bool,
    ) -> Option<String> {
        if !self.is_compact() {
            return self.next_legacy(current, backwards, automatic, available);
        }
        if automatic && self.repeat == 2 && !current.is_empty() && available(current) {
            return Some(current.into());
        }
        if !backwards {
            if let Some(path) = self
                .manual
                .iter()
                .find(|path| path.as_str() != current && available(path))
            {
                return Some(path.clone());
            }
        }
        if self.order_cleared && !backwards {
            return None;
        }
        if self.shuffle {
            if let Some(cursor) = self.cursor.filter(|&cursor| cursor < self.history.len()) {
                let target = if backwards {
                    (0..cursor).rev().find(|at| {
                        !self.removed.contains(&self.history[*at]) && available(&self.history[*at])
                    })
                } else {
                    (cursor + 1..self.history.len()).find(|at| {
                        !self.removed.contains(&self.history[*at]) && available(&self.history[*at])
                    })
                };
                if let Some(at) = target {
                    self.cursor = Some(at);
                    return Some(self.history[at].clone());
                }
            }
            if backwards {
                return None;
            }
            for pass in 0..2 {
                if pass == 1 && self.repeat == 0 {
                    return None;
                }
                let mut candidates: Vec<_> = self
                    .order_ids
                    .iter()
                    .copied()
                    .enumerate()
                    .filter(|&(_, id)| {
                        !self.removed_ids.contains(&id)
                            && (pass == 1 || !self.played_ids.contains(&id))
                    })
                    .collect();
                while !candidates.is_empty() {
                    self.seed = self.seed.wrapping_add(0x9e3779b97f4a7c15);
                    let mut value = self.seed;
                    value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
                    value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
                    let index = ((value ^ (value >> 31)) % candidates.len() as u64) as usize;
                    let (at, id) = candidates.swap_remove(index);
                    let Some(path) = resolve(id) else { continue };
                    if path == current
                        || self.manual.contains(&path)
                        || self.removed.contains(&path)
                        || !available(&path)
                    {
                        continue;
                    }
                    if pass == 1 {
                        self.played_ids.clear();
                        self.consumed_manual_ids.clear();
                    }
                    self.order_cursor = Some(at);
                    return Some(path);
                }
            }
            return (self.repeat == 1 && !current.is_empty() && available(current))
                .then(|| current.into());
        }
        if self.order_cleared {
            return None;
        }
        let len = self.order_ids.len();
        let cursor = self.order_cursor.filter(|&at| at < len);
        if backwards
            && cursor.and_then(|at| resolve(self.order_ids[at])).as_deref() != Some(current)
        {
            let at = self
                .cursor
                .and_then(|at| self.history.get(..at))?
                .iter()
                .rposition(|path| {
                    path.as_str() != current && !self.removed.contains(path) && available(path)
                })?;
            self.cursor = Some(at);
            return self.history.get(at).cloned();
        }
        let cursor = cursor.unwrap_or(len);
        for step in 1..=len {
            let wrapped = !backwards && cursor != len && cursor + step >= len;
            let at = if backwards {
                if step > cursor && self.repeat != 1 {
                    break;
                }
                (cursor + len - step % len) % len
            } else {
                if cursor != len && cursor + step >= len && self.repeat != 1 {
                    break;
                }
                if cursor == len {
                    step - 1
                } else {
                    (cursor + step) % len
                }
            };
            let id = self.order_ids[at];
            if self.removed_ids.contains(&id)
                || (!backwards && !wrapped && self.consumed_manual_ids.contains(&id))
            {
                continue;
            }
            let Some(path) = resolve(id) else { continue };
            if self.removed.contains(&path) || self.manual.contains(&path) || !available(&path) {
                continue;
            }
            if wrapped {
                self.consumed_manual_ids.clear();
            }
            self.order_cursor = Some(at);
            return Some(path);
        }
        None
    }
    pub fn upcoming_limited(
        &self,
        current: &str,
        limit: usize,
        mut resolve: impl FnMut(i64) -> Option<String>,
        mut lookup: impl FnMut(&str) -> Option<i64>,
    ) -> Vec<String> {
        if current.is_empty() || self.repeat == 2 {
            return (!current.is_empty())
                .then(|| current.to_owned())
                .into_iter()
                .chain(
                    self.manual
                        .iter()
                        .filter(|path| path.as_str() != current)
                        .cloned(),
                )
                .take(limit)
                .collect();
        }
        if self.shuffle {
            if limit == 0 {
                return Vec::new();
            }
            let mut planned = self.clone();
            let mut result = vec![current.to_owned()];
            let mut path = current.to_owned();
            while result.len() < limit {
                let Some(next) = planned.next_compact(&path, false, false, &mut resolve) else {
                    break;
                };
                if result.contains(&next) {
                    break;
                }
                let was_manual = planned.manual.contains(&next);
                planned.record(&next);
                if planned.is_compact() {
                    if let Some(id) = lookup(&next) {
                        planned.mark_id(id, was_manual);
                    }
                }
                result.push(next.clone());
                path = next;
            }
            return result;
        }
        if !self.is_compact() {
            return self.upcoming(current).into_iter().take(limit).collect();
        }
        if limit == 0 {
            return Vec::new();
        }
        let mut result = vec![current.to_owned()];
        for path in &self.manual {
            if result.len() >= limit {
                return result;
            }
            if path != current && !result.contains(path) {
                result.push(path.clone());
            }
        }
        if self.order_cleared {
            return result;
        }
        let len = self.order_ids.len();
        let cursor = self.order_cursor.filter(|&at| at < len).unwrap_or(len);
        for step in 1..=len {
            if result.len() >= limit {
                break;
            }
            if cursor != len && (step == len || (cursor + step >= len && self.repeat != 1)) {
                break;
            }
            let at = if cursor == len {
                step - 1
            } else {
                (cursor + step) % len
            };
            let id = self.order_ids[at];
            let wrapped = cursor != len && cursor + step >= len;
            if self.removed_ids.contains(&id)
                || (!wrapped && self.consumed_manual_ids.contains(&id))
            {
                continue;
            }
            if let Some(path) = resolve(id) {
                if !self.removed.contains(&path) && !result.contains(&path) {
                    result.push(path);
                }
            }
        }
        result
    }
    pub fn neighbors_compact(
        &self,
        current: &str,
        mut resolve: impl FnMut(i64) -> Option<String>,
    ) -> Vec<String> {
        if !self.is_compact() {
            return self.neighbors(current);
        }
        let mut result = Vec::with_capacity(2);
        for backwards in [false, true] {
            let mut planned = self.clone();
            if let Some(path) = planned.next_compact(current, backwards, !backwards, &mut resolve) {
                if path != current && !result.contains(&path) {
                    result.push(path);
                }
            }
        }
        result
    }
    pub fn remove_compact(&mut self, current: &str, path: &str, id: Option<i64>) {
        self.remove(current, path);
        if path != current {
            if let Some(id) = id {
                self.removed_ids.insert(id);
            }
        }
    }
    pub fn clear_compact(&mut self, current: &str) {
        if self.is_compact() {
            self.order_cleared = true;
            self.manual.clear();
        } else {
            self.clear(current);
        }
    }
    pub fn reorder_compact(
        &mut self,
        current: &str,
        source: &str,
        target: &str,
        resolve: impl FnMut(i64) -> Option<String>,
        mut lookup: impl FnMut(&str) -> Option<i64>,
    ) {
        if !self.is_compact() {
            self.reorder(current, source, target);
            return;
        }
        if source == current || source == target {
            return;
        }
        // Materialize only the visible queue window. Moved tracks become an
        // explicit front queue; the collection order remains compact. Keep
        // the rest of a long manual queue intact rather than dropping it.
        let mut queue = self.upcoming_limited(current, QUEUE_PREVIEW_ROWS, resolve, &mut lookup);
        if !queue.iter().any(|path| path == source) || !queue.iter().any(|path| path == target) {
            return;
        }
        let moving_down = queue.iter().position(|path| path == source)
            < queue.iter().position(|path| path == target);
        queue.retain(|path| path != current && path != source);
        let at = if target == current {
            0
        } else {
            let Some(at) = queue.iter().position(|path| path == target) else {
                return;
            };
            at + usize::from(moving_down)
        };
        queue.insert(at, source.into());
        let visible: HashSet<_> = queue.iter().cloned().collect();
        queue.extend(
            self.manual
                .iter()
                .filter(|path| !visible.contains(path.as_str()))
                .cloned(),
        );
        self.manual = queue;
    }
    pub fn can_expand_search(&self, query: &Query) -> bool {
        !self.order_cleared
            && query.search.is_empty()
            && self.context_query.as_ref().is_some_and(|context| {
                !context.search.is_empty()
                    && context.kind == query.kind
                    && context.key == query.key
                    && context.secondary == query.secondary
            })
    }

    pub fn expand_search(&mut self, query: Query, ids: Vec<i64>, current_id: Option<i64>) {
        self.replace_compact_order(ids, current_id);
        self.context_query = Some(query);
    }

    pub fn reanchor(&mut self, current: &str, current_id: Option<i64>) {
        self.cursor = self.history.iter().rposition(|path| path == current);
        if let Some(index) = current_id.and_then(|id| self.order_ids.iter().position(|v| *v == id))
        {
            self.order_cursor = Some(index);
        }
    }

    fn replace_compact_order(&mut self, ids: Vec<i64>, current_id: Option<i64>) {
        let previous = self.order_cursor.and_then(|at| self.order_ids.get(..=at));
        self.order_cursor = current_id
            .and_then(|id| ids.iter().position(|value| *value == id))
            .or_else(|| {
                let previous = previous?;
                let positions: std::collections::HashMap<_, _> = ids
                    .iter()
                    .enumerate()
                    .map(|(index, id)| (id, index))
                    .collect();
                previous
                    .iter()
                    .rev()
                    .find_map(|id| positions.get(id).copied())
            });
        self.order_ids = Arc::new(ids);
    }

    pub fn prune_compact(
        &mut self,
        ids: Vec<i64>,
        current_id: Option<i64>,
        mut exists: impl FnMut(&str) -> bool,
    ) {
        let allowed: HashSet<_> = ids.iter().copied().collect();
        self.replace_compact_order(ids, current_id);
        self.removed_ids.retain(|id| allowed.contains(id));
        self.consumed_manual_ids.retain(|id| allowed.contains(id));
        self.played_ids.retain(|id| allowed.contains(id));
        self.manual.retain(|path| exists(path));
        self.removed.retain(|path| exists(path));
        self.played.retain(|path| exists(path));
        let current = self.cursor.and_then(|at| self.history.get(at)).cloned();
        self.history.retain(|path| exists(path));
        self.cursor = current
            .and_then(|path| self.history.iter().rposition(|entry| entry == &path))
            .or_else(|| self.history.len().checked_sub(1));
    }
    #[cfg(test)]
    pub fn context(&mut self, paths: Vec<String>, current: &str) {
        self.order = paths;
        self.order_ids = Arc::new(Vec::new());
        self.context_query = None;
        self.order_cursor = None;
        self.removed_ids.clear();
        self.consumed_manual_ids.clear();
        self.played_ids.clear();
        self.order_cleared = false;
        self.removed.clear();
        self.played.clear();
        self.history.clear();
        self.cursor = None;
        self.record(current);
    }
    pub fn record(&mut self, path: &str) {
        if path.is_empty() {
            return;
        }
        self.cursor = self.cursor.filter(|&cursor| cursor < self.history.len());
        if self.manual.iter().any(|queued| queued == path) {
            // Keep the insertion point after consuming an explicit queue entry,
            // including tracks that came from outside the active collection.
            let previous = self
                .cursor
                .and_then(|i| self.history.get(i))
                .cloned()
                .unwrap_or_default();
            if !self.is_compact() {
                self.order = self.playable(&previous);
            }
        }
        if !self.is_compact() {
            self.played.insert(path.into());
        }
        self.manual.retain(|p| p != path);
        if self
            .cursor
            .and_then(|i| self.history.get(i))
            .map(String::as_str)
            == Some(path)
        {
            return;
        }
        if let Some(i) = self.cursor {
            self.history.truncate(i + 1);
        }
        self.history.push(path.into());
        self.cursor = self.history.len().checked_sub(1);
    }
    pub fn playable(&self, current: &str) -> Vec<String> {
        let mut paths: Vec<_> = self
            .order
            .iter()
            .filter(|p| {
                (!self.removed.contains(*p) || p.as_str() == current) && !self.manual.contains(*p)
            })
            .cloned()
            .collect();
        let after = paths
            .iter()
            .position(|p| p == current)
            .map(|i| i + 1)
            .unwrap_or(0);
        let mut insertion = after;
        for manual in &self.manual {
            let at = insertion.min(paths.len());
            paths.insert(at, manual.clone());
            insertion = at + 1;
        }
        paths
    }
    pub fn upcoming(&self, current: &str) -> Vec<String> {
        if self.shuffle || self.repeat == 2 || current.is_empty() {
            return self.upcoming_limited(
                current,
                self.order.len() + self.manual.len() + 1,
                |_| None,
                |_| None,
            );
        }
        let paths = self.playable(current);
        let at = paths.iter().position(|p| p == current).unwrap_or(0);
        let mut next = paths[at..].to_vec();
        if self.repeat == 1 {
            next.extend_from_slice(&paths[..at]);
        }
        next
    }
    pub fn next(&mut self, current: &str, backwards: bool, automatic: bool) -> Option<String> {
        self.next_legacy(current, backwards, automatic, |_| true)
    }
    fn next_legacy(
        &mut self,
        current: &str,
        backwards: bool,
        automatic: bool,
        mut available: impl FnMut(&str) -> bool,
    ) -> Option<String> {
        if automatic && self.repeat == 2 && !current.is_empty() && available(current) {
            return Some(current.into());
        }
        // Explicit queue entries take precedence for both Next and natural endings.
        if !backwards {
            if let Some(path) = self
                .manual
                .iter()
                .find(|p| p.as_str() != current && available(p))
            {
                return Some(path.clone());
            }
        }
        if self.shuffle {
            if let Some(cursor) = self.cursor.filter(|&cursor| cursor < self.history.len()) {
                let target = if backwards {
                    (0..cursor).rev().find(|at| {
                        !self.removed.contains(&self.history[*at]) && available(&self.history[*at])
                    })
                } else {
                    (cursor + 1..self.history.len()).find(|at| {
                        !self.removed.contains(&self.history[*at]) && available(&self.history[*at])
                    })
                };
                if let Some(at) = target {
                    self.cursor = Some(at);
                    return Some(self.history[at].clone());
                }
            }
            if backwards {
                return None;
            }
        }
        let paths = self.playable(current);
        if self.shuffle {
            let mut pool: Vec<_> = paths
                .iter()
                .filter(|p| !self.played.contains(*p) && available(p))
                .cloned()
                .collect();
            if pool.is_empty() && self.repeat != 0 {
                self.played.clear();
                self.played.insert(current.into());
                pool = paths
                    .iter()
                    .filter(|p| p.as_str() != current && available(p))
                    .cloned()
                    .collect();
            }
            if pool.is_empty() {
                return (self.repeat == 1
                    && paths.iter().any(|p| p == current)
                    && available(current))
                .then(|| current.to_string());
            }
            self.seed = self.seed.wrapping_add(0x9e3779b97f4a7c15);
            let mut value = self.seed;
            value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
            return Some(pool[((value ^ (value >> 31)) as usize) % pool.len()].clone());
        }
        let at = paths.iter().position(|p| p == current)?;
        if backwards {
            paths[..at]
                .iter()
                .rev()
                .chain(paths[at..].iter().rev().take(if self.repeat == 1 {
                    paths.len() - at
                } else {
                    0
                }))
                .find(|path| available(path))
                .cloned()
        } else {
            paths[at + 1..]
                .iter()
                .chain(
                    paths[..=at]
                        .iter()
                        .take(if self.repeat == 1 { at + 1 } else { 0 }),
                )
                .find(|path| available(path))
                .cloned()
        }
    }
    /// Predict neighbors without consuming shuffle state or playback history.
    pub fn neighbors(&self, current: &str) -> Vec<String> {
        let mut neighbors = Vec::with_capacity(2);
        for backwards in [false, true] {
            let mut planned = self.clone();
            if let Some(path) = planned.next(current, backwards, !backwards) {
                if path != current && !neighbors.contains(&path) {
                    neighbors.push(path);
                }
            }
        }
        neighbors
    }
    pub fn prune(&mut self, allowed: &HashSet<String>) {
        let current = self.cursor.and_then(|i| self.history.get(i)).cloned();
        self.order.retain(|p| allowed.contains(p));
        self.manual.retain(|p| allowed.contains(p));
        self.removed.retain(|p| allowed.contains(p));
        self.played.retain(|p| allowed.contains(p));
        self.history.retain(|p| allowed.contains(p));
        self.cursor = current
            .and_then(|p| self.history.iter().rposition(|v| v == &p))
            .or_else(|| self.history.len().checked_sub(1));
    }
    pub fn remove(&mut self, current: &str, path: &str) {
        if path != current {
            self.removed.insert(path.into());
            self.manual.retain(|p| p != path);
        }
    }
    pub fn clear(&mut self, current: &str) {
        for path in &self.order {
            if path != current {
                self.removed.insert(path.clone());
            }
        }
        self.manual.clear();
        if let Some(cursor) = self.cursor {
            self.history.truncate(cursor.saturating_add(1));
        }
    }
    pub fn reorder(&mut self, current: &str, source: &str, target: &str) {
        if source == current || source == target {
            return;
        }
        let mut paths = self.playable(current);
        if !paths.iter().any(|p| p == source) || !paths.iter().any(|p| p == target) {
            return;
        }
        let moving_down = paths.iter().position(|path| path == source)
            < paths.iter().position(|path| path == target);
        paths.retain(|p| p != source);
        if let Some(at) = paths.iter().position(|p| p == target) {
            paths.insert(
                at + usize::from(target == current || moving_down),
                source.into(),
            );
        }
        self.order = paths;
        self.manual.clear();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn manual_queue_is_visible_without_a_current_track_and_during_repeat_one() {
        let mut navigation = Navigation {
            shuffle: true,
            ..Default::default()
        };
        navigation.manual.push("manual".into());
        assert_eq!(
            navigation.upcoming_limited("", 21, |_| None, |_| None),
            ["manual"]
        );
        navigation.compact_context(vec![1], Query::default(), 1, "first");
        navigation.repeat = 2;
        assert_eq!(
            navigation.upcoming_limited("first", 21, |_| None, |_| None),
            ["first", "manual"]
        );
    }

    #[test]
    fn repeat_all_keeps_collection_tracks_after_a_queue_move() {
        let resolve = |id| Some(format!("song-{id}"));
        let lookup = |path: &str| path.strip_prefix("song-")?.parse().ok();
        let mut navigation = Navigation::default();
        navigation.compact_context(vec![1, 2, 3, 4], Query::default(), 1, "song-1");
        navigation.repeat = 1;
        navigation.reorder_compact("song-1", "song-4", "song-2", resolve, lookup);
        let mut current = "song-1".to_owned();
        for expected in [
            "song-4", "song-2", "song-3", "song-1", "song-2", "song-3", "song-4",
        ] {
            let next = navigation
                .next_compact(&current, false, true, resolve)
                .unwrap();
            assert_eq!(next, expected);
            let manual = navigation.manual.contains(&next);
            navigation.record(&next);
            navigation.mark_id(lookup(&next).unwrap(), manual);
            navigation.mark_id(lookup(&next).unwrap(), false);
            current = next;
        }
    }

    #[test]
    fn next_skips_missing_manual_and_collection_tracks() {
        let resolve = |id| Some(format!("song-{id}"));
        let available = |path: &str| !matches!(path, "song-2" | "missing");
        let mut navigation = Navigation::default();
        navigation.compact_context(vec![1, 2, 3], Query::default(), 1, "song-1");
        navigation.manual.push("missing".into());
        assert_eq!(
            navigation
                .next_available("song-1", false, false, resolve, available)
                .as_deref(),
            Some("song-3")
        );
    }
    #[test]
    fn compact_navigation_handles_external_queue_history_and_removed_anchors() {
        let mut navigation = Navigation::default();
        let resolve = |id| Some(format!("song-{id}"));
        navigation.compact_context(vec![1, 2, 3], Query::default(), 2, "song-2");
        navigation.manual.push("manual".into());
        assert_eq!(
            navigation
                .next_compact("song-2", false, false, resolve)
                .as_deref(),
            Some("manual")
        );
        navigation.record("manual");
        assert_eq!(
            navigation
                .next_compact("manual", true, false, resolve)
                .as_deref(),
            Some("song-2")
        );
        navigation.prune_compact(vec![1, 3], Some(2), |_| true);
        assert_eq!(
            navigation
                .next_compact("song-2", false, true, resolve)
                .as_deref(),
            Some("song-3")
        );
        navigation.shuffle = true;
        navigation.cursor = Some(100);
        assert!(navigation
            .next_compact("song-3", true, false, resolve)
            .is_none());
    }
    #[test]
    fn collection_button_tracks_its_context_and_ignores_external_queue_tracks() {
        let mut navigation = Navigation::default();
        navigation.compact_context(
            vec![1, 2],
            Query {
                kind: "albums".into(),
                key: "Album".into(),
                secondary: "Band".into(),
                ..Default::default()
            },
            1,
            "first",
        );
        assert_eq!(navigation.collection_for_id(2).unwrap().key, "Album");
        assert!(navigation.collection_for_id(9).is_none());
        navigation.clear_compact("first");
        assert!(navigation.collection_for_id(1).is_none());
    }

    use super::*;
    #[test]
    fn queued_external_tracks_resume_the_original_context_after_consumption() {
        let mut q = Navigation::default();
        q.context(vec!["a".into(), "b".into(), "c".into()], "a");
        q.manual
            .extend(["external-one".into(), "external-two".into()]);
        for (current, expected) in [
            ("a", "external-one"),
            ("external-one", "external-two"),
            ("external-two", "b"),
            ("b", "c"),
        ] {
            let next = q.next(current, false, true).unwrap();
            assert_eq!(next, expected);
            q.record(&next);
        }
        assert!(q.next("c", false, true).is_none());
    }
    #[test]
    fn explicit_queue_wins_over_shuffle_history_for_next_but_not_previous() {
        let mut q = Navigation::default();
        q.context(vec!["a".into(), "b".into(), "c".into()], "a");
        q.shuffle = true;
        q.record("b");
        q.next("b", true, false);
        q.record("a");
        q.manual.push("queued".into());
        assert_eq!(q.next("a", false, false).as_deref(), Some("queued"));
        assert_eq!(q.next("a", false, true).as_deref(), Some("queued"));
        q.repeat = 2;
        assert_eq!(q.next("a", false, true).as_deref(), Some("a"));
        assert_eq!(q.next("a", false, false).as_deref(), Some("queued"));
        q.record("queued");
        assert_eq!(q.next("queued", true, false).as_deref(), Some("a"));
    }
    #[test]
    fn repeat_all_replays_a_single_song_context_even_when_shuffle_is_enabled() {
        let mut q = Navigation::default();
        q.context(vec!["only-song".into()], "only-song");
        q.shuffle = true;
        assert!(q.next("only-song", false, true).is_none());
        q.repeat = 1;
        assert_eq!(
            q.next("only-song", false, true).as_deref(),
            Some("only-song")
        );
        q.repeat = 2;
        assert_eq!(
            q.next("only-song", false, true).as_deref(),
            Some("only-song")
        );
    }
    #[test]
    fn context_ends_without_entering_another_collection_unless_repeat_or_queue_requests_it() {
        for kind in ["artist", "album", "genre", "playlist"] {
            let mut q = Navigation::default();
            q.context(
                vec![format!("{kind}-first"), format!("{kind}-last")],
                &format!("{kind}-first"),
            );
            let last = q.next(&format!("{kind}-first"), false, true).unwrap();
            q.record(&last);
            assert!(q.next(&last, false, true).is_none());
            q.repeat = 1;
            assert_eq!(q.next(&last, false, true), Some(format!("{kind}-first")));
            q.repeat = 2;
            assert_eq!(q.next(&last, false, true), Some(last.clone()));
            q.repeat = 0;
            q.manual.push("explicitly-queued-other-artist".into());
            assert_eq!(
                q.next(&last, false, true).as_deref(),
                Some("explicitly-queued-other-artist")
            );
        }
    }
    #[test]
    fn artwork_neighbors_predict_shuffle_without_changing_the_next_choice() {
        let mut q = Navigation::default();
        q.context(vec!["a".into(), "b".into(), "c".into()], "a");
        q.shuffle = true;
        let neighbors = q.neighbors("a");
        assert_eq!(neighbors, q.neighbors("a"));
        let next = q.next("a", false, true).unwrap();
        assert_eq!(neighbors.first(), Some(&next));
        q.record(&next);
        assert!(q.neighbors(&next).contains(&"a".to_string()));
        q.clear(&next);
        assert!(q.neighbors(&next).is_empty());
    }
    #[test]
    fn shuffle_previous_and_next_retrace_history() {
        let mut q = Navigation::default();
        q.context(vec!["a".into(), "b".into(), "c".into()], "a");
        q.shuffle = true;
        let next = q.next("a", false, false).unwrap();
        q.record(&next);
        assert_eq!(q.next(&next, true, false).as_deref(), Some("a"));
        q.record("a");
        assert_eq!(q.next("a", false, false), Some(next));
    }

    #[test]
    fn clearing_a_shuffled_queue_discards_forward_history() {
        let mut queue = Navigation::default();
        queue.compact_context(vec![1, 2, 3], Query::default(), 1, "one");
        queue.shuffle = true;
        queue.record("two");
        queue.record("three");
        let resolve = |id| {
            ["one", "two", "three"]
                .get((id - 1) as usize)
                .map(ToString::to_string)
        };
        assert_eq!(
            queue.next_compact("three", true, false, resolve).as_deref(),
            Some("two")
        );
        queue.clear_compact("two");
        assert_eq!(
            queue.upcoming_limited("two", 20, resolve, |_| None),
            ["two"]
        );
        assert!(queue.next_compact("two", false, true, resolve).is_none());
        assert_eq!(
            queue.next_compact("two", true, false, resolve).as_deref(),
            Some("one")
        );
    }

    #[test]
    fn clearing_search_expands_shuffle_without_resetting_progress_or_manual_tracks() {
        let query = Query::default();
        let mut navigation = Navigation::default();
        navigation.compact_context(
            vec![1, 2],
            Query {
                search: "mind".into(),
                ..query.clone()
            },
            1,
            "song-1",
        );
        navigation.shuffle = true;
        navigation.record("song-2");
        navigation.mark_id(2, false);
        navigation.manual.push("queued".into());
        assert!(navigation.can_expand_search(&query));
        navigation.expand_search(query.clone(), vec![1, 2, 3], Some(2));
        assert!(!navigation.can_expand_search(&query));
        let resolve = |id| Some(format!("song-{id}"));
        assert_eq!(
            navigation.upcoming_limited("song-2", 10, resolve, |_| None),
            ["song-2", "queued", "song-3"]
        );
        assert_eq!(
            navigation
                .next_compact("song-2", false, true, resolve)
                .as_deref(),
            Some("queued")
        );
        navigation.record("queued");
        assert_eq!(
            navigation
                .next_compact("queued", false, true, resolve)
                .as_deref(),
            Some("song-3")
        );
    }
    #[test]
    fn reorder_preserves_current_and_clear_leaves_only_current() {
        let mut q = Navigation::default();
        q.context(vec!["a".into(), "b".into(), "c".into()], "a");
        q.reorder("a", "c", "b");
        assert_eq!(q.upcoming("a"), ["a", "c", "b"]);
        q.reorder("a", "c", "b");
        assert_eq!(q.upcoming("a"), ["a", "b", "c"]);
        q.clear("a");
        assert_eq!(q.upcoming("a"), ["a"]);
    }
    #[test]
    fn manual_tracks_already_before_current_are_inserted_immediately_after_it() {
        let mut q = Navigation::default();
        q.context(vec!["a".into(), "b".into(), "c".into()], "b");
        q.manual.push("a".into());
        assert_eq!(q.playable("b"), ["b", "a", "c"]);
    }
    #[test]
    fn removed_tracks_are_skipped_when_retracing_shuffle_history() {
        let mut q = Navigation::default();
        q.context(vec!["a".into(), "b".into(), "c".into()], "a");
        q.shuffle = true;
        q.record("b");
        q.record("c");
        q.remove("c", "b");
        assert_eq!(q.next("c", true, false).as_deref(), Some("a"));
    }
    #[test]
    fn pruning_removed_library_paths_preserves_valid_history_and_queue() {
        let mut navigation = Navigation::default();
        navigation.context(vec!["a".into(), "b".into(), "c".into()], "a");
        navigation.record("b");
        navigation.record("c");
        navigation.manual = vec!["missing".into(), "a".into()];
        navigation.prune(&HashSet::from(["a".into(), "c".into()]));
        assert_eq!(navigation.history, ["a", "c"]);
        assert_eq!(navigation.manual, ["a"]);
        navigation.shuffle = true;
        assert_eq!(navigation.next("c", true, false).as_deref(), Some("a"));
        navigation.prune(&HashSet::new());
        assert!(navigation.order.is_empty());
        assert!(navigation.manual.is_empty());
        assert!(navigation.history.is_empty());
        assert!(navigation.cursor.is_none());
    }
    #[test]
    fn large_context_keeps_queue_and_saved_session_bounded() {
        let mut navigation = Navigation::default();
        navigation.compact_context(
            (1..=100_000).collect(),
            Query::default(),
            50_000,
            "song-50000",
        );
        assert!(navigation.order.is_empty());
        assert_eq!(
            navigation
                .upcoming_limited(
                    "song-50000",
                    20,
                    |id| Some(format!("song-{id}")),
                    |path| path.strip_prefix("song-")?.parse().ok()
                )
                .len(),
            20
        );
        let next =
            navigation.next_compact("song-50000", false, false, |id| Some(format!("song-{id}")));
        assert_eq!(next.as_deref(), Some("song-50001"));
        assert_eq!(
            navigation
                .next_compact("song-50001", true, false, |id| Some(format!("song-{id}")))
                .as_deref(),
            Some("song-50000")
        );
        let encoded = serde_json::to_vec(&navigation).unwrap();
        assert!(
            encoded.len() < 900_000,
            "compact context grew to {} bytes",
            encoded.len()
        );
        let restored: Navigation = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(restored.order_ids.len(), 100_000);
    }

    #[test]
    fn compact_queue_removal_and_reorder_keep_the_current_position() {
        let mut navigation = Navigation::default();
        navigation.compact_context(vec![1, 2, 3, 4], Query::default(), 1, "song-1");
        navigation.reorder_compact(
            "song-1",
            "song-3",
            "song-2",
            |id| Some(format!("song-{id}")),
            |path| path.strip_prefix("song-").and_then(|id| id.parse().ok()),
        );
        assert_eq!(navigation.order_cursor, Some(0));
        assert_eq!(
            navigation.upcoming_limited(
                "song-1",
                20,
                |id| Some(format!("song-{id}")),
                |path| path.strip_prefix("song-")?.parse().ok()
            ),
            ["song-1", "song-3", "song-2", "song-4"]
        );
        navigation.reorder_compact(
            "song-1",
            "song-3",
            "song-4",
            |id| Some(format!("song-{id}")),
            |path| path.strip_prefix("song-").and_then(|id| id.parse().ok()),
        );
        assert_eq!(
            navigation.upcoming_limited(
                "song-1",
                20,
                |id| Some(format!("song-{id}")),
                |path| path.strip_prefix("song-")?.parse().ok()
            ),
            ["song-1", "song-2", "song-4", "song-3"]
        );
        navigation.reorder_compact(
            "song-1",
            "song-3",
            "song-2",
            |id| Some(format!("song-{id}")),
            |path| path.strip_prefix("song-").and_then(|id| id.parse().ok()),
        );
        navigation.remove_compact("song-1", "song-2", Some(2));
        assert_eq!(
            navigation.upcoming_limited(
                "song-1",
                20,
                |id| Some(format!("song-{id}")),
                |path| path.strip_prefix("song-")?.parse().ok()
            ),
            ["song-1", "song-3", "song-4"]
        );
        navigation.clear_compact("song-1");
        assert_eq!(
            navigation.upcoming_limited(
                "song-1",
                20,
                |id| Some(format!("song-{id}")),
                |path| path.strip_prefix("song-")?.parse().ok()
            ),
            ["song-1"]
        );
    }

    #[test]
    fn compact_queue_reorder_keeps_manual_tracks_outside_the_preview() {
        let mut navigation = Navigation::default();
        navigation.compact_context(vec![1, 2, 3, 4], Query::default(), 1, "song-1");
        navigation.manual = (10..=40).map(|id| format!("manual-{id}")).collect();

        navigation.reorder_compact(
            "song-1",
            "manual-11",
            "manual-10",
            |id| Some(format!("song-{id}")),
            |_| None,
        );

        assert_eq!(navigation.manual.len(), 31);
        assert_eq!(navigation.manual[0], "manual-11");
        assert_eq!(navigation.manual[1], "manual-10");
        assert_eq!(
            navigation.manual.last().map(String::as_str),
            Some("manual-40")
        );
    }

    #[test]
    fn shuffled_queue_matches_playback_without_consuming_state() {
        let resolve = |id| Some(format!("song-{id}"));
        let lookup = |path: &str| path.strip_prefix("song-")?.parse().ok();
        for compact in [false, true] {
            for manual in [false, true] {
                for repeat in [0, 1] {
                    for seed in 0..8 {
                        let mut navigation = Navigation::default();
                        if compact {
                            navigation.compact_context(
                                (1..=6).collect(),
                                Query::default(),
                                1,
                                "song-1",
                            );
                        } else {
                            navigation.context(
                                (1..=6).map(|id| format!("song-{id}")).collect(),
                                "song-1",
                            );
                        }
                        navigation.shuffle = true;
                        navigation.repeat = repeat;
                        navigation.seed = seed;
                        if manual {
                            navigation.manual = vec!["song-5".into(), "song-99".into()];
                        }
                        let before = navigation.clone();
                        let preview = navigation.upcoming_limited("song-1", 20, resolve, lookup);
                        assert!(navigation == before, "queue preview mutated playback state");
                        assert_eq!(
                            navigation.upcoming_limited("song-1", 20, resolve, lookup),
                            preview
                        );
                        let mut current = "song-1".to_owned();
                        for expected in preview.iter().skip(1) {
                            let next = navigation
                                .next_compact(&current, false, false, resolve)
                                .unwrap();
                            assert_eq!(
                                &next, expected,
                                "queue differs from the next playback choice"
                            );
                            let was_manual = navigation.manual.contains(&next);
                            navigation.record(&next);
                            navigation.mark_id(lookup(&next).unwrap(), was_manual);
                            current = next;
                        }
                        assert!(preview.len() >= 6);
                    }
                }
            }
        }
    }
}
