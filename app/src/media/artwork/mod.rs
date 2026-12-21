mod decode;
mod gradient;
mod requests;
mod scheduler;
use decode::decode_cancellable;

const BACKDROP_EDGE: u32 = 512;
const BACKDROP_SOURCE_EDGE: u32 = 86;

use slint::{Image, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum BackdropStyle {
    Artwork,
    DimmedArtwork,
    SoftArtwork,
    Gradient,
}
impl BackdropStyle {
    pub fn from_setting(value: &str) -> Option<Self> {
        match value {
            "soft-artwork" => Some(Self::SoftArtwork),
            "dimmed-artwork" => Some(Self::DimmedArtwork),
            "gradient" => Some(Self::Gradient),
            _ => None,
        }
    }
}

fn backdrop_panel_scale(width: u32, height: u32) -> f32 {
    (BACKDROP_EDGE as f32 / width.max(height).max(1) as f32).min(1.0)
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Key {
    pub path: String,
    pub tiles: Vec<String>,
    pub edge: u32,
    pub height: u32,
    pub radius: u32,
    pub backdrop: Option<BackdropStyle>,
    pub blend: Option<BackgroundBlend>,
    pub revision: u64,
}
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BackgroundBlend {
    pub base: [u8; 3],
    pub image_alpha: u8,
    pub veil_alpha: u8,
}
impl BackgroundBlend {
    pub fn library(light: bool) -> Self {
        Self {
            base: if light { [252, 251, 247] } else { [9, 10, 12] },
            image_alpha: if light { 20 } else { 61 },
            veil_alpha: 204,
        }
    }
    pub fn apply(self, color: [u8; 3]) -> [u8; 3] {
        std::array::from_fn(|channel| {
            let base = self.base[channel] as u16;
            let alpha = self.image_alpha as u16;
            let under = color[channel] as u16 * alpha / 255 + base * (255 - alpha) / 255;
            let veil = self.veil_alpha as u16;
            (base * veil / 255 + under * (255 - veil) / 255) as u8
        })
    }
}
pub struct Decoded {
    pub key: Key,
    pub cancelled: bool,
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
    pub accent: [u8; 3],
}
enum Pixels {
    Rgb(SharedPixelBuffer<Rgb8Pixel>),
    Rgba(SharedPixelBuffer<Rgba8Pixel>),
}
impl Pixels {
    fn into_image(self) -> Image {
        match self {
            Self::Rgb(pixels) => Image::from_rgb8(pixels),
            Self::Rgba(pixels) => Image::from_rgba8(pixels),
        }
    }
}
struct Ready {
    key: Key,
    cancelled: bool,
    pixels: Option<Pixels>,
    bytes: usize,
    accent: [u8; 3],
}
impl Ready {
    fn from_decoded(decoded: Decoded, limit: usize) -> Self {
        let opaque = !decoded.cancelled
            && !decoded.bytes.is_empty()
            && decoded.bytes.len() / 4 * 3 <= limit
            && decoded
                .bytes
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 255);
        let bytes = if opaque {
            decoded.bytes.len() / 4 * 3
        } else {
            decoded.bytes.len()
        };
        let pixels = (!decoded.cancelled && bytes > 0 && bytes <= limit).then(|| {
            if opaque {
                let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(decoded.width, decoded.height);
                for (source, target) in decoded
                    .bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(pixels.make_mut_bytes().as_chunks_mut::<3>().0.iter_mut())
                {
                    target.copy_from_slice(&source[..3]);
                }
                Pixels::Rgb(pixels)
            } else {
                Pixels::Rgba(SharedPixelBuffer::clone_from_slice(
                    &decoded.bytes,
                    decoded.width,
                    decoded.height,
                ))
            }
        });
        Self {
            key: decoded.key,
            cancelled: decoded.cancelled,
            bytes: if pixels.is_some() { bytes } else { 0 },
            pixels,
            accent: decoded.accent,
        }
    }
}
struct Entry {
    image: Image,
    bytes: usize,
    used: u64,
}
#[derive(Default)]
struct ReadyWake {
    pending: AtomicBool,
    handler: Mutex<Option<Box<dyn Fn() + Send>>>,
}
impl ReadyWake {
    fn notify(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            if let Some(handler) = self.handler.lock().unwrap().as_ref() {
                handler();
            }
        }
    }
}

// Track metadata retains artwork paths. Visible delegates hold image handles;
// the cache separately bounds retained buffers and queues nearby prefetch work.
pub struct ArtworkCache {
    entries: HashMap<Key, Entry>,
    library_key: Option<Key>,
    failures: HashMap<String, usize>,
    palettes: HashMap<String, ([u8; 3], usize)>,
    pending: HashSet<Key>,
    deferred: VecDeque<Key>,
    prefetch: VecDeque<Key>,
    protected: HashSet<String>,
    scroll_deferred: bool,
    immediate_paths: HashSet<String>,
    tx: mpsc::SyncSender<Key>,
    rx: mpsc::Receiver<Ready>,
    clock: u64,
    bytes: usize,
    limit: usize,
    revision: u64,
    wanted: Arc<Mutex<HashSet<Key>>>,
    priority: Arc<Mutex<Option<Key>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    ready_wake: Arc<ReadyWake>,
}
impl ArtworkCache {
    pub fn new(limit: usize) -> Self {
        let (tx, jobs) = mpsc::sync_channel::<Key>(8);
        let (results, rx) = mpsc::sync_channel(8);
        let stop = Arc::new(AtomicBool::new(false));
        let wanted = Arc::new(Mutex::new(HashSet::<Key>::new()));
        let priority = Arc::new(Mutex::new(None::<Key>));
        let ready_wake = Arc::new(ReadyWake::default());
        let worker_wake = ready_wake.clone();
        let cancelled = stop.clone();
        let worker_wanted = wanted.clone();
        let worker_priority = priority.clone();
        let worker = thread::spawn(move || {
            while !cancelled.load(Ordering::Relaxed) {
                let urgent = worker_priority.lock().unwrap().take();
                let key = if let Some(key) = urgent {
                    key
                } else {
                    match jobs.recv() {
                        Ok(key) => key,
                        Err(_) => return,
                    }
                };
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                let mut decoded = decode_cancellable(key, |key| {
                    !cancelled.load(Ordering::Relaxed)
                        && worker_wanted.lock().unwrap().contains(key)
                });
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                if !worker_wanted.lock().unwrap().contains(&decoded.key) {
                    decoded.cancelled = true;
                    decoded.bytes.clear();
                }
                // Allocate/copy the renderer buffer here, never on the UI thread.
                let mut result = Ready::from_decoded(decoded, limit);
                loop {
                    match results.try_send(result) {
                        Ok(()) => {
                            worker_wake.notify();
                            break;
                        }
                        Err(mpsc::TrySendError::Disconnected(_)) => return,
                        Err(mpsc::TrySendError::Full(value)) => result = value,
                    }
                    if cancelled.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        });
        Self {
            entries: HashMap::new(),
            library_key: None,
            failures: HashMap::new(),
            palettes: HashMap::new(),
            pending: HashSet::new(),
            deferred: VecDeque::new(),
            prefetch: VecDeque::new(),
            protected: HashSet::new(),
            scroll_deferred: false,
            immediate_paths: HashSet::new(),
            tx,
            rx,
            clock: 0,
            bytes: 0,
            limit,
            revision: 0,
            wanted,
            priority,
            stop,
            worker: Some(worker),
            ready_wake,
        }
    }
    pub fn on_ready(&mut self, handler: impl Fn() + Send + 'static) {
        *self.ready_wake.handler.lock().unwrap() = Some(Box::new(handler));
        self.ready_wake.pending.store(false, Ordering::Release);
    }
    pub fn clear_ready_handler(&mut self) {
        *self.ready_wake.handler.lock().unwrap() = None;
    }
    #[cfg(test)]
    pub fn requested_count(&self) -> usize {
        self.pending.len() + self.deferred.len() + self.entries.len()
    }
    pub fn failed(&self, path: &str) -> bool {
        self.failures.contains_key(path)
    }
    fn remove_entry(&mut self, key: &Key) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes -= entry.bytes;
            if entry.bytes > 0 && key.backdrop.is_none() {
                if let Some((_, count)) = self.palettes.get_mut(&key.path) {
                    *count -= 1;
                    if *count == 0 {
                        self.palettes.remove(&key.path);
                    }
                }
            }
            if entry.bytes == 0 && key.backdrop.is_none() {
                if let Some(count) = self.failures.get_mut(&key.path) {
                    *count -= 1;
                    if *count == 0 {
                        self.failures.remove(&key.path);
                    }
                }
            }
        }
    }
    pub fn drain(&mut self) -> Vec<Key> {
        self.ready_wake.pending.store(false, Ordering::Release);
        let mut changed = Vec::new();
        while let Ok(decoded) = self.rx.try_recv() {
            self.pending.remove(&decoded.key);
            let wanted = self.wanted.lock().unwrap().remove(&decoded.key);
            if decoded.key.revision != self.revision {
                continue;
            }
            if decoded.cancelled || !wanted {
                // Notify a delegate that returned while the cancellation was
                // in flight, so it can request this cover again.
                changed.push(decoded.key);
                continue;
            }
            let bytes = decoded.bytes;
            while self.bytes + bytes > self.limit || self.entries.len() >= 512 {
                let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(key, entry)| {
                        (
                            u8::from(
                                self.protected.contains(&key.path)
                                    || key.tiles.iter().any(|p| self.protected.contains(p)),
                            ),
                            u8::from(key.backdrop.is_none() && key.edge <= 96),
                            entry.used,
                        )
                    })
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                self.remove_entry(&oldest);
            }
            let image = decoded.pixels.map(Pixels::into_image).unwrap_or_default();
            self.clock += 1;
            changed.push(decoded.key.clone());
            self.remove_entry(&decoded.key);
            if bytes == 0 && decoded.key.backdrop.is_none() {
                *self.failures.entry(decoded.key.path.clone()).or_default() += 1;
            }
            if bytes > 0 && decoded.key.backdrop.is_none() {
                self.palettes
                    .entry(decoded.key.path.clone())
                    .and_modify(|(_, count)| *count += 1)
                    .or_insert((decoded.accent, 1));
            }
            self.entries.insert(
                decoded.key,
                Entry {
                    image,
                    bytes,
                    used: self.clock,
                },
            );
            self.bytes += bytes;
        }
        self.schedule();
        changed
    }
    fn wake_key() -> Key {
        Key {
            path: String::new(),
            tiles: vec![],
            edge: 0,
            height: 0,
            radius: 0,
            backdrop: None,
            blend: None,
            revision: u64::MAX,
        }
    }
    fn stop_worker(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Close the queue to wake the decoder without idle polling.
        let (disconnected, _) = mpsc::sync_channel(0);
        drop(std::mem::replace(&mut self.tx, disconnected));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
    pub fn clear(&mut self) {
        self.priority.lock().unwrap().take();
        self.wanted.lock().unwrap().clear();
        self.entries.clear();
        self.failures.clear();
        self.palettes.clear();
        self.pending.clear();
        self.deferred.clear();
        self.prefetch.clear();
        self.protected.clear();
        self.bytes = 0;
        self.revision = self.revision.wrapping_add(1);
    }
    pub fn accent(&self, path: &str) -> Option<[u8; 3]> {
        self.palettes.get(path).map(|(accent, _)| *accent)
    }
}
impl Drop for ArtworkCache {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

#[cfg(test)]
mod tests;
