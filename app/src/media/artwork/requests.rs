//! Build artwork keys for visible covers, backgrounds and prefetch requests.
use super::*;

impl ArtworkCache {
    pub fn get(&mut self, path: &str, edge: u32, backdrop: bool) -> Image {
        self.request(path, &[], edge, backdrop)
    }
    pub fn library_background(&mut self, path: &str, light: bool) -> Image {
        if path.is_empty() {
            self.release_library_background();
            return Image::default();
        }
        let key = Key {
            path: path.into(),
            tiles: vec![],
            edge: BACKDROP_EDGE,
            height: 0,
            radius: 0,
            backdrop: Some(BackdropStyle::Artwork),
            blend: Some(BackgroundBlend::library(light)),
            revision: self.revision,
        };
        if self.library_key.as_ref() != Some(&key) {
            self.release_library_background();
            self.library_key = Some(key.clone());
        }
        self.request_key(key)
    }
    fn release_library_background(&mut self) {
        if let Some(old) = self.library_key.take() {
            self.wanted.lock().unwrap().remove(&old);
            self.deferred.retain(|key| key != &old);
            self.prefetch.retain(|key| key != &old);
            self.remove_entry(&old);
        }
    }
    pub fn player_cover(&mut self, path: &str, edge: u32, radius: u32) -> Image {
        if path.is_empty() {
            return Image::default();
        }
        // Height distinguishes the high-quality full-player variant from grid covers.
        self.request_key_inner(
            Key {
                path: path.into(),
                tiles: vec![],
                edge: edge.clamp(8, 1024),
                height: edge.clamp(8, 1024),
                radius,
                backdrop: None,
                blend: None,
                revision: self.revision,
            },
            true,
        )
    }
    #[cfg(test)]
    pub fn exact(&mut self, path: &str, edge: u32) -> Image {
        if path.is_empty() {
            return Image::default();
        }
        self.request_key(Key {
            path: path.into(),
            tiles: vec![],
            edge: edge.clamp(8, 1024),
            height: 0,
            radius: 0,
            backdrop: None,
            blend: None,
            revision: self.revision,
        })
    }
    /// Cancel queued work for delegates that left the viewport. A running decode
    /// may finish, but its obsolete result will not allocate a GUI image.
    pub fn retain_requests(&mut self, paths: &HashSet<String>) {
        let relevant = |key: &Key| {
            paths.contains(&key.path) || key.tiles.iter().any(|path| paths.contains(path))
        };
        self.deferred.retain(relevant);
        self.prefetch.retain(relevant);
        self.wanted.lock().unwrap().retain(relevant);
        if &self.protected != paths {
            self.protected.clone_from(paths);
        }
    }
    pub(super) fn grid_key(&self, path: &str, tiles: &[String], edge: u32, landscape: bool) -> Key {
        // Match the physical cover size so Slint does not resize a bucketed bitmap again.
        let edge = edge.clamp(8, 1024);
        Key {
            path: if tiles.len() > 1 {
                "genre-collage".into()
            } else {
                path.into()
            },
            tiles: if tiles.len() > 1 {
                tiles[..tiles.len().min(4)].to_vec()
            } else {
                vec![]
            },
            edge,
            height: if landscape { edge * 3 / 4 } else { 0 },
            radius: (edge / 64).clamp(1, 8),
            backdrop: None,
            blend: None,
            revision: self.revision,
        }
    }
    pub fn grid_cover(
        &mut self,
        path: &str,
        tiles: &[String],
        edge: u32,
        landscape: bool,
    ) -> Image {
        if path.is_empty() && tiles.len() <= 1 {
            return Image::default();
        }
        self.request_key(self.grid_key(path, tiles, edge, landscape))
    }
    pub fn prefetch_grid_cover(&mut self, path: &str, edge: u32, landscape: bool) {
        if !path.is_empty() {
            self.prefetch_key(self.grid_key(path, &[], edge, landscape));
        }
    }
    fn request(&mut self, path: &str, tiles: &[String], edge: u32, backdrop: bool) -> Image {
        if path.is_empty() {
            return Image::default();
        }
        let key = Key {
            path: path.into(),
            tiles: tiles.to_vec(),
            edge: edge.clamp(8, 1024).div_ceil(8) * 8,
            height: 0,
            radius: if backdrop {
                0
            } else {
                (edge / 32).clamp(1, 12)
            },
            backdrop: backdrop.then_some(BackdropStyle::Artwork),
            blend: None,
            revision: self.revision,
        };
        self.request_key(key)
    }
    pub fn rounded(&mut self, path: &str, edge: u32, radius: u32) -> Image {
        if path.is_empty() {
            return Image::default();
        }
        self.request_key(self.cover_key(path, edge, radius, false))
    }
    pub(super) fn cover_key(&self, path: &str, edge: u32, radius: u32, player: bool) -> Key {
        let circle = !player && radius > 0 && radius >= edge / 2 && edge > 0;
        let edge = edge.clamp(8, 1024);
        Key {
            path: path.into(),
            tiles: vec![],
            edge,
            height: if player { edge } else { 0 },
            radius: if circle { edge / 2 } else { radius },
            backdrop: None,
            blend: None,
            revision: self.revision,
        }
    }
    pub fn panel_backdrop(
        &mut self,
        path: &str,
        width: u32,
        height: u32,
        radius: u32,
        style: BackdropStyle,
    ) -> Image {
        if path.is_empty() {
            return Image::default();
        }
        let factor = backdrop_panel_scale(width, height);
        self.request_key(Key {
            path: path.into(),
            tiles: vec![],
            edge: (width as f32 * factor).max(8.0) as u32,
            height: (height as f32 * factor).max(8.0) as u32,
            radius: (radius as f32 * factor) as u32,
            backdrop: Some(style),
            blend: None,
            revision: self.revision,
        })
    }
    /// Reuse an existing image while the original is decoded, without loading
    /// another file or briefly displaying the previous song's cover.
    pub fn cached_cover(&mut self, paths: &[&str]) -> Image {
        let key = self
            .entries
            .iter()
            .filter(|(key, entry)| {
                key.backdrop.is_none() && entry.bytes > 0 && paths.contains(&key.path.as_str())
            })
            .max_by_key(|(key, _)| key.edge)
            .map(|(key, _)| key.clone());
        if let Some(key) = key {
            self.clock += 1;
            let entry = self.entries.get_mut(&key).unwrap();
            entry.used = self.clock;
            entry.image.clone()
        } else {
            Image::default()
        }
    }
    pub fn prefetch_cover(&mut self, path: &str, edge: u32, radius: u32, player: bool) {
        self.prefetch_key(self.cover_key(path, edge, radius, player));
    }
    pub fn prefetch_backdrop(
        &mut self,
        path: &str,
        width: u32,
        height: u32,
        radius: u32,
        style: BackdropStyle,
    ) {
        let factor = backdrop_panel_scale(width, height);
        let edge = (width as f32 * factor).max(8.0) as u32;
        let height = (height as f32 * factor).max(8.0) as u32;
        if edge as usize * height as usize * 4 > self.limit / 3 {
            return;
        }
        self.prefetch_key(Key {
            path: path.into(),
            tiles: vec![],
            edge,
            height,
            radius: (radius as f32 * factor) as u32,
            backdrop: Some(style),
            blend: None,
            revision: self.revision,
        });
    }
}
