//! Prioritize visible artwork requests and bound pending decoder work.
use super::*;

impl ArtworkCache {
    pub(super) fn prefetch_key(&mut self, key: Key) {
        if key.path.is_empty()
            || self.entries.contains_key(&key)
            || self.pending.contains(&key)
            || self.deferred.contains(&key)
            || self.prefetch.contains(&key)
        {
            return;
        }
        if self.prefetch.len() >= 64 {
            if let Some(old) = self.prefetch.pop_front() {
                self.wanted.lock().unwrap().remove(&old);
            }
        }
        self.wanted.lock().unwrap().insert(key.clone());
        self.prefetch.push_back(key);
    }
    pub(super) fn request_key(&mut self, key: Key) -> Image {
        self.request_key_inner(key, false)
    }
    pub(super) fn request_key_inner(&mut self, key: Key, priority: bool) -> Image {
        self.clock += 1;
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.used = self.clock;
            return entry.image.clone();
        }
        if let Some(at) = self.prefetch.iter().position(|item| item == &key) {
            self.prefetch.remove(at);
        }
        self.wanted.lock().unwrap().insert(key.clone());
        if priority && !self.pending.contains(&key) {
            if let Some(index) = self.deferred.iter().position(|item| item == &key) {
                self.deferred.remove(index);
            }
            if let Some(old) = self.priority.lock().unwrap().replace(key.clone()) {
                self.pending.remove(&old);
                self.wanted.lock().unwrap().remove(&old);
            }
            self.pending.insert(key);
            // Wake an idle decoder immediately; a full queue already wakes it.
            let _ = self.tx.try_send(Self::wake_key());
            return Image::default();
        }
        if !self.pending.contains(&key) {
            if let Some(index) = self.deferred.iter().position(|item| item == &key) {
                self.deferred.remove(index);
            }
            // Keep recently requested delegates when scrolling outruns decoding.
            // Deferred keys hold only paths, never decoded pixel buffers.
            if self.deferred.len() >= 128 {
                if let Some(old) = self.deferred.pop_front() {
                    self.wanted.lock().unwrap().remove(&old);
                }
            }
            self.deferred.push_back(key);
            self.schedule();
        }
        Image::default()
    }
    pub fn defer_scrolling(&mut self, deferred: bool, immediate: &[&str]) {
        self.scroll_deferred = deferred;
        if deferred {
            self.immediate_paths
                .retain(|path| immediate.contains(&path.as_str()));
            for path in immediate.iter().filter(|path| !path.is_empty()) {
                if !self.immediate_paths.contains(*path) {
                    self.immediate_paths.insert((*path).to_owned());
                }
            }
        } else {
            self.immediate_paths.clear();
        }
        self.schedule();
    }
    pub(super) fn schedule(&mut self) {
        // Speculative work starts only after all visible/priority work completes.
        if !self.scroll_deferred && self.pending.is_empty() && self.deferred.is_empty() {
            if let Some(key) = self.prefetch.pop_front() {
                self.deferred.push_back(key);
            }
        }
        while self.pending.len() < 12 {
            let key = if self.scroll_deferred {
                let immediate = self
                    .deferred
                    .iter()
                    .rposition(|key| self.immediate_paths.contains(&key.path));
                let Some(index) = immediate else {
                    break;
                };
                self.deferred.remove(index).unwrap()
            } else {
                let Some(key) = self.deferred.pop_back() else {
                    break;
                };
                key
            };
            match self.tx.try_send(key.clone()) {
                Ok(()) => {
                    self.pending.insert(key);
                }
                Err(mpsc::TrySendError::Full(_)) => {
                    self.deferred.push_back(key);
                    break;
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    self.deferred.clear();
                    break;
                }
            }
        }
    }
}
