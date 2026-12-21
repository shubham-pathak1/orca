use orca_services::types::Query;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

mod compact;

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
