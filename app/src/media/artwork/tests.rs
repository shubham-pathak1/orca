mod rendering;
use super::decode::{compose, decode, round_corners};
use super::*;

#[test]
fn queue_and_decoded_memory_are_bounded() {
    let mut cache = ArtworkCache::new(1024);
    for index in 0..1000 {
        cache.get(&format!("missing-{index}.png"), 48, false);
    }
    assert!(cache.pending.len() <= 12);
    assert!(cache.deferred.len() <= 128);
    assert!(cache.wanted.lock().unwrap().len() <= 140);
    assert!(cache.bytes <= cache.limit);
}
#[test]
fn visible_requests_complete_even_when_the_worker_queue_is_full() {
    let mut cache = ArtworkCache::new(1024);
    for index in 0..60 {
        cache.get(&format!("visible-{index}.png"), 48, false);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut completed = HashSet::new();
    while !cache.pending.is_empty() || !cache.deferred.is_empty() {
        assert!(std::time::Instant::now() < deadline);
        completed.extend(cache.drain().into_iter().map(|key| key.path));
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(
        completed.len(),
        60,
        "delegates must not need a global refresh to retry"
    );
    assert_eq!(cache.entries.len(), 60);
    cache.get("deferred-before-clear.png", 48, false);
    cache.clear();
    assert!(cache.deferred.is_empty());
}
#[test]
fn completed_artwork_notifies_the_ui_without_polling_and_releases_its_handler() {
    let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/slint/artwork-wake-test");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("cover.png");
    image::RgbaImage::from_pixel(32, 32, image::Rgba([120, 180, 220, 255]))
        .save(&path)
        .unwrap();
    let path = path.to_string_lossy().into_owned();
    let mut cache = ArtworkCache::new(1024 * 1024);
    let (notifications, ready) = mpsc::channel();
    cache.on_ready(move || {
        let _ = notifications.send(());
    });
    cache.get(&path, 32, false);
    ready
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert_eq!(cache.drain()[0].path, path);
    assert_eq!(cache.get(&path, 32, false).size().width, 32);
    cache.clear_ready_handler();
    assert_eq!(
        ready.recv_timeout(std::time::Duration::from_secs(3)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}
#[test]
fn oversized_decoded_images_do_not_break_the_memory_budget() {
    let directory =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/slint/artwork-test");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("large.png");
    image::RgbaImage::from_pixel(48, 48, image::Rgba([100, 120, 140, 255]))
        .save(&path)
        .unwrap();
    let mut cache = ArtworkCache::new(1024);
    cache.get(&path.to_string_lossy(), 48, false);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !cache.pending.is_empty() {
        assert!(std::time::Instant::now() < deadline);
        cache.drain();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(cache.bytes, 0);
    assert!(cache.bytes <= cache.limit);
}

#[test]
fn changing_library_background_theme_releases_old_work_and_cached_pixels() {
    let directory =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/slint/artwork-test");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("resizing-background.png");
    image::RgbImage::from_pixel(2, 2, image::Rgb([80, 120, 160]))
        .save(&path)
        .unwrap();
    let path = path.to_string_lossy();
    let mut cache = ArtworkCache::new(30 * 1024 * 1024);
    cache.library_background(&path, false);
    let old = cache.library_key.clone().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !cache.entries.contains_key(&old) {
        assert!(std::time::Instant::now() < deadline);
        cache.drain();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(cache.bytes, 512 * 512 * 3);
    cache.library_background(&path, true);
    let pending = cache.library_key.clone().unwrap();
    assert_eq!((pending.edge, pending.height), (512, 0));
    assert!(!cache.entries.contains_key(&old));
    assert_eq!(cache.bytes, 0);
    cache.library_background(&path, false);
    assert!(!cache.wanted.lock().unwrap().contains(&pending));
    let fallback = cache.library_key.clone().unwrap();
    assert_eq!((fallback.edge, fallback.height), (512, 0));
    cache.library_background("", false);
    assert!(cache.library_key.is_none());
    assert!(!cache.wanted.lock().unwrap().contains(&fallback));
}

#[test]
fn obsolete_viewport_jobs_do_not_populate_the_cache_and_can_be_requested_again() {
    let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/slint/cancel-artwork-test");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("cover.png");
    image::RgbaImage::from_pixel(64, 64, image::Rgba([100, 120, 140, 255]))
        .save(&path)
        .unwrap();
    let path = path.to_string_lossy().into_owned();
    let mut cache = ArtworkCache::new(1024 * 1024);
    for edge in 100..180 {
        cache.exact(&path, edge);
    }
    cache.retain_requests(&HashSet::new());
    assert!(cache.deferred.is_empty());
    assert!(cache.wanted.lock().unwrap().is_empty());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !cache.pending.is_empty() {
        assert!(std::time::Instant::now() < deadline);
        cache.drain();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(cache.entries.is_empty());
    assert!(
        !cache.failed(&path),
        "cancellation must not become a missing-cover failure"
    );
    cache.exact(&path, 135);
    while cache.exact(&path, 135).size().width == 0 {
        assert!(std::time::Instant::now() < deadline);
        cache.drain();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(cache.exact(&path, 135).size().width, 135);
}
#[test]
fn obsolete_artwork_stops_between_decode_preparation_stages() {
    let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/slint/cancel-artwork-test");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("staged-cover.png");
    image::RgbaImage::from_pixel(256, 256, image::Rgba([220, 120, 80, 255]))
        .save(&path)
        .unwrap();
    let cache = ArtworkCache::new(1024 * 1024);
    let key = cache.grid_key(&path.to_string_lossy(), &[], 175, false);
    for cancel_at in 0..5 {
        let mut checks = 0;
        let decoded = decode_cancellable(key.clone(), |_| {
            let still_visible = checks < cancel_at;
            checks += 1;
            still_visible
        });
        assert!(decoded.cancelled);
        assert!(decoded.bytes.is_empty());
        assert_eq!((decoded.width, decoded.height), (0, 0));
    }
    let decoded = decode(key);
    assert!(!decoded.cancelled);
    assert_eq!((decoded.width, decoded.height), (175, 175));
}
#[test]
fn memory_pressure_preserves_small_thumbnails_before_large_covers() {
    let mut cache = ArtworkCache::new(50_000);
    let thumb = Key {
        path: "thumb".into(),
        tiles: vec![],
        edge: 28,
        height: 0,
        radius: 0,
        backdrop: None,
        blend: None,
        revision: 0,
    };
    let large = Key {
        path: "large".into(),
        edge: 100,
        ..thumb.clone()
    };
    for (used, key) in [thumb.clone(), large.clone()].into_iter().enumerate() {
        let bytes = (key.edge * key.edge * 4) as usize;
        cache.bytes += bytes;
        cache.entries.insert(
            key,
            Entry {
                image: Image::default(),
                bytes,
                used: used as u64,
            },
        );
    }
    let new = Key {
        path: "new".into(),
        ..large.clone()
    };
    cache.wanted.lock().unwrap().insert(new.clone());
    let (tx, rx) = mpsc::sync_channel(1);
    cache.rx = rx;
    tx.send(Ready::from_decoded(
        Decoded {
            key: new,
            cancelled: false,
            width: 100,
            height: 100,
            bytes: vec![255; 40_000],
            accent: [0; 3],
        },
        cache.limit,
    ))
    .unwrap();
    cache.drain();
    assert!(cache.entries.contains_key(&thumb));
    assert!(!cache.entries.contains_key(&large));
    assert!(cache.bytes <= cache.limit);
}
#[test]
fn speculative_requests_are_bounded_cancellable_and_wait_for_visible_work() {
    let mut cache = ArtworkCache::new(1024 * 1024);
    cache.stop_worker();
    let (tx, jobs) = mpsc::sync_channel(8);
    cache.tx = tx;
    for index in 0..100 {
        cache.prefetch_cover(&format!("nearby-{index}"), 28, 1, false);
    }
    assert_eq!(cache.prefetch.len(), 64);
    assert!(cache.pending.is_empty());
    cache.exact("visible", 160);
    assert_eq!(jobs.try_recv().unwrap().path, "visible");
    cache.schedule();
    assert!(
        jobs.try_recv().is_err(),
        "prefetch must wait for the visible decode"
    );
    cache.pending.clear();
    cache.schedule();
    assert!(jobs.try_recv().unwrap().path.starts_with("nearby-"));
    assert_eq!(
        cache.pending.len(),
        1,
        "only one speculative decode starts at a time"
    );
    cache.retain_requests(&HashSet::from(["visible".to_string()]));
    assert!(cache.prefetch.is_empty());
    cache.clear();
    assert!(cache.protected.is_empty());
}
#[test]
fn cache_pressure_preserves_visible_grid_covers_before_offscreen_thumbnails() {
    let mut cache = ArtworkCache::new(70_000);
    let template = Key {
        path: String::new(),
        tiles: vec![],
        edge: 100,
        height: 0,
        radius: 0,
        backdrop: None,
        blend: None,
        revision: 0,
    };
    let visible = Key {
        path: "visible".into(),
        ..template.clone()
    };
    let thumb = Key {
        path: "offscreen".into(),
        edge: 28,
        ..template.clone()
    };
    for key in [&visible, &thumb] {
        let bytes = (key.edge * key.edge * 4) as usize;
        cache.bytes += bytes;
        cache.entries.insert(
            key.clone(),
            Entry {
                image: Image::default(),
                bytes,
                used: 0,
            },
        );
    }
    cache.retain_requests(&HashSet::from(["visible".into(), "new".into()]));
    let key = Key {
        path: "new".into(),
        ..template
    };
    cache.wanted.lock().unwrap().insert(key.clone());
    let (tx, rx) = mpsc::sync_channel(1);
    cache.rx = rx;
    tx.send(Ready::from_decoded(
        Decoded {
            key,
            cancelled: false,
            width: 100,
            height: 100,
            bytes: vec![255; 40_000],
            accent: [0; 3],
        },
        cache.limit,
    ))
    .unwrap();
    cache.drain();
    assert!(cache.entries.contains_key(&visible));
    assert!(!cache.entries.contains_key(&thumb));
    assert_eq!(cache.bytes, 70_000);
}
#[test]
fn latest_player_cover_replaces_queued_priority_cover_and_clear_cancels_it() {
    let mut cache = ArtworkCache::new(1024 * 1024);
    // Stop consumption to inspect the single bounded priority slot.
    cache.stop_worker();
    cache.player_cover("first-original", 340, 6);
    cache.player_cover("second-original", 340, 6);
    assert_eq!(
        cache.priority.lock().unwrap().as_ref().unwrap().path,
        "second-original"
    );
    assert_eq!(cache.pending.len(), 1);
    assert_eq!(cache.wanted.lock().unwrap().len(), 1);
    assert!(cache.deferred.is_empty());
    cache.clear();
    assert!(cache.priority.lock().unwrap().is_none());
    assert!(cache.pending.is_empty());
    assert!(cache.wanted.lock().unwrap().is_empty());
}
#[test]
fn pending_player_cover_reuses_only_current_song_cached_artwork_without_new_jobs() {
    let mut cache = ArtworkCache::new(1024 * 1024);
    for (path, edge) in [
        ("current-thumb", 28),
        ("current-preview", 160),
        ("previous-song", 396),
    ] {
        let key = Key {
            path: path.into(),
            tiles: vec![],
            edge,
            height: 0,
            radius: 0,
            backdrop: None,
            blend: None,
            revision: 0,
        };
        let pixels = SharedPixelBuffer::<Rgba8Pixel>::new(edge, edge);
        let bytes = (edge * edge * 4) as usize;
        cache.bytes += bytes;
        cache.entries.insert(
            key,
            Entry {
                image: Image::from_rgba8(pixels),
                bytes,
                used: 0,
            },
        );
    }
    let requested = cache.requested_count();
    assert_eq!(
        cache
            .cached_cover(&["current-thumb", "current-preview"])
            .size()
            .width,
        160
    );
    assert_eq!(cache.cached_cover(&["unloaded-song"]).size().width, 0);
    assert_eq!(cache.requested_count(), requested);
}
#[test]
fn invalidation_prevents_old_jobs_from_repopulating_the_cache() {
    let mut cache = ArtworkCache::new(1024);
    cache.get("missing-old.png", 48, false);
    cache.clear();
    std::thread::sleep(std::time::Duration::from_millis(120));
    cache.drain();
    assert!(cache.entries.is_empty());
    assert!(cache.pending.is_empty());
}
#[test]
fn grid_images_match_display_size_and_prefetch_keys() {
    let mut cache = ArtworkCache::new(1024 * 1024);
    cache.stop_worker();
    let small = cache.grid_key("cover", &[], 177, false);
    assert_ne!(small, cache.grid_key("cover", &[], 192, false));
    assert_eq!(small.edge, 177);
    assert_ne!(small, cache.grid_key("cover", &[], 193, false));
    cache.prefetch_grid_cover("cover", 177, false);
    assert_eq!(cache.prefetch.front(), Some(&small));
    assert_ne!(small, cache.grid_key("cover", &[], 180, true));
    assert_ne!(
        cache.cover_key("artist", 177, 88, false),
        cache.cover_key("artist", 191, 95, false)
    );
    assert_eq!(cache.cover_key("artist", 177, 88, false).radius, 88);
    assert_eq!(cache.cover_key("list", 28, 1, false).edge, 28);
}

#[test]
fn rapid_scroll_keeps_cached_and_playing_covers_immediate_then_resumes_visible_work() {
    let mut cache = ArtworkCache::new(1024 * 1024);
    cache.stop_worker();
    let (tx, jobs) = mpsc::sync_channel(8);
    cache.tx = tx;
    let cached = cache.grid_key("cached", &[], 64, false);
    cache.entries.insert(
        cached,
        Entry {
            image: Image::from_rgba8(SharedPixelBuffer::clone_from_slice(&[255u8; 16], 2, 2)),
            bytes: 16,
            used: 0,
        },
    );
    cache.bytes = 16;
    cache.defer_scrolling(true, &["playing"]);
    assert_eq!(cache.grid_cover("cached", &[], 64, false).size().width, 2);
    cache.grid_cover("passed", &[], 64, false);
    cache.grid_cover("visible", &[], 64, false);
    cache.prefetch_grid_cover("nearby", 64, false);
    assert!(
        jobs.try_recv().is_err(),
        "rapid scrolling must not start browse decodes"
    );
    cache.grid_cover("playing", &[], 64, false);
    assert_eq!(jobs.try_recv().unwrap().path, "playing");
    cache.pending.clear();
    cache.retain_requests(&HashSet::from(["visible".into(), "playing".into()]));
    cache.defer_scrolling(false, &[]);
    assert_eq!(jobs.try_recv().unwrap().path, "visible");
    assert!(
        jobs.try_recv().is_err(),
        "obsolete and speculative covers must stay cancelled"
    );
}

#[test]
fn scrolling_waits_to_decode_visible_covers_and_keeps_prefetch_paused() {
    let mut cache = ArtworkCache::new(1024 * 1024);
    cache.stop_worker();
    let (tx, jobs) = mpsc::sync_channel(8);
    cache.tx = tx;
    cache.retain_requests(&HashSet::from(["visible".into()]));
    cache.defer_scrolling(true, &[]);
    cache.grid_cover("visible", &[], 64, false);
    cache.prefetch_grid_cover("nearby", 64, false);
    cache.schedule();
    assert!(
        jobs.try_recv().is_err(),
        "visible decodes must wait while scrolling"
    );
    cache.defer_scrolling(false, &[]);
    assert_eq!(jobs.try_recv().unwrap().path, "visible");
    assert!(
        jobs.try_recv().is_err(),
        "prefetch must wait for visible work"
    );
}

#[test]
fn palette_index_tracks_variants_eviction_and_clear() {
    let mut cache = ArtworkCache::new(1024 * 1024);
    cache.stop_worker();
    let (tx, rx) = mpsc::sync_channel(2);
    cache.rx = rx;
    for edge in [16, 32] {
        let key = cache.grid_key("palette", &[], edge, false);
        cache.wanted.lock().unwrap().insert(key.clone());
        tx.send(Ready::from_decoded(
            Decoded {
                key,
                cancelled: false,
                width: edge,
                height: edge,
                bytes: vec![255; (edge * edge * 4) as usize],
                accent: [20, 40, 60],
            },
            cache.limit,
        ))
        .unwrap();
    }
    cache.drain();
    assert_eq!(cache.accent("palette"), Some([20, 40, 60]));
    assert_eq!(cache.palettes["palette"].1, 2);
    cache.remove_entry(&cache.grid_key("palette", &[], 16, false));
    assert_eq!(cache.accent("palette"), Some([20, 40, 60]));
    cache.remove_entry(&cache.grid_key("palette", &[], 32, false));
    assert_eq!(cache.accent("palette"), None);
    cache.clear();
    assert!(cache.palettes.is_empty());
}
