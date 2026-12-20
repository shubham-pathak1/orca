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
    pub(crate) fn append_collection(&mut self, current: &str, targets: &[(i64, String)]) {
        let mut known: HashSet<&str> = self.manual.iter().map(String::as_str).collect();
        let mut additions = Vec::new();
        for (id, path) in targets {
            if path == current || !known.insert(path.as_str()) {
                continue;
            }
            self.removed_ids.remove(id);
            self.removed.remove(path);
            additions.push(path.clone());
        }
        self.manual.extend(additions);
    }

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
mod tests;
