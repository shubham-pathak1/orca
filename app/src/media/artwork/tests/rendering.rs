use super::*;

#[test]
fn prepared_artwork_preserves_pixels_and_accounts_for_its_storage() {
    let key = Key {
        path: "prepared".into(),
        tiles: vec![],
        edge: 2,
        height: 1,
        radius: 0,
        backdrop: None,
        blend: None,
        revision: 0,
    };
    let decoded = |bytes| Decoded {
        key: key.clone(),
        cancelled: false,
        width: 2,
        height: 1,
        bytes,
        accent: [0; 3],
    };
    for (bytes, stored) in [
        (vec![12, 34, 56, 255, 200, 180, 160, 255], 6),
        (vec![12, 34, 56, 128, 200, 180, 160, 0], 8),
    ] {
        let ready = Ready::from_decoded(decoded(bytes.clone()), stored);
        assert_eq!(ready.bytes, stored);
        let image = ready.pixels.unwrap().into_image();
        assert_eq!(image.to_rgba8().unwrap().as_bytes(), bytes);
        let rejected = Ready::from_decoded(decoded(bytes), stored - 1);
        assert_eq!(rejected.bytes, 0);
        assert!(rejected.pixels.is_none());
    }
}
#[test]
fn three_cover_collage_has_a_full_height_left_tile_and_two_right_tiles() {
    let directory =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/slint/collage-test");
    std::fs::create_dir_all(&directory).unwrap();
    let colors = [[220, 0, 0, 255], [0, 220, 0, 255], [0, 0, 220, 255]];
    let paths: Vec<_> = colors
        .iter()
        .enumerate()
        .map(|(index, color)| {
            let path = directory.join(format!("tile-{index}.png"));
            image::RgbaImage::from_pixel(16, 16, image::Rgba(*color))
                .save(&path)
                .unwrap();
            path.to_string_lossy().into_owned()
        })
        .collect();
    let image = compose(&paths, 101).to_rgba8();
    assert_eq!(image.dimensions(), (101, 75));
    assert_eq!(image.get_pixel(10, 10).0, colors[0]);
    assert_eq!(image.get_pixel(10, 65).0, colors[0]);
    assert_eq!(image.get_pixel(90, 10).0, colors[1]);
    assert_eq!(image.get_pixel(90, 65).0, colors[2]);
    assert_eq!(image.get_pixel(50, 10).0, [16, 16, 16, 255]);
}
#[test]
fn grid_and_genre_covers_round_after_cropping_to_the_display_shape() {
    let directory =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/slint/artwork-test");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("grid-corners.png");
    image::RgbaImage::from_pixel(80, 120, image::Rgba([220, 120, 80, 255]))
        .save(&path)
        .unwrap();
    let path = path.to_string_lossy().into_owned();
    let cache = ArtworkCache::new(1024 * 1024);
    for (landscape, tiles) in [
        (false, vec![]),
        (true, vec![]),
        (true, vec![path.clone(), path.clone()]),
    ] {
        let decoded = decode(cache.grid_key(&path, &tiles, 192, landscape));
        assert_eq!(
            (decoded.width, decoded.height),
            (192, if landscape { 144 } else { 192 })
        );
        for (x, y) in [
            (0, 0),
            (191, 0),
            (0, decoded.height - 1),
            (191, decoded.height - 1),
        ] {
            assert_eq!(
                decoded.bytes[((y * decoded.width + x) * 4 + 3) as usize],
                0,
                "all displayed corners must be transparent"
            );
        }
        assert_eq!(
            decoded.bytes[((decoded.height / 2 * decoded.width + 48) * 4 + 3) as usize],
            255,
            "rounding must preserve the cover interior"
        );
    }
}
#[test]
fn rounded_and_circular_covers_keep_their_centers_and_transparent_corners() {
    let mut rounded = image::RgbaImage::from_pixel(100, 100, image::Rgba([220, 120, 80, 255]));
    round_corners(&mut rounded, 8);
    assert_eq!(rounded.get_pixel(0, 0).0[3], 0);
    assert_eq!(rounded.get_pixel(50, 50).0, [220, 120, 80, 255]);
    assert_eq!(rounded.get_pixel(50, 0).0[3], 255);
    let mut circular = image::RgbaImage::from_pixel(100, 100, image::Rgba([220, 120, 80, 255]));
    round_corners(&mut circular, 50);
    assert_eq!(circular.get_pixel(0, 0).0[3], 0);
    assert_eq!(circular.get_pixel(50, 50).0[3], 255);
    assert_eq!(circular.get_pixel(10, 10).0[3], 0);
    assert!(circular
        .pixels()
        .any(|pixel| pixel.0[3] > 0 && pixel.0[3] < 255));
}

#[test]
fn bad_files_produce_an_empty_result_instead_of_panicking() {
    let decoded = decode(Key {
        path: "nonexistent.png".into(),
        tiles: vec![],
        edge: 192,
        height: 0,
        radius: 0,
        backdrop: None,
        blend: None,
        revision: 0,
    });
    assert!(decoded.bytes.is_empty());
}
#[test]
fn portrait_covers_fill_the_display_square_without_another_upscale() {
    let directory =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/slint/artwork-test");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("portrait.png");
    image::RgbaImage::from_pixel(80, 160, image::Rgba([100, 120, 140, 255]))
        .save(&path)
        .unwrap();
    let decoded = decode(Key {
        path: path.to_string_lossy().into(),
        tiles: vec![],
        edge: 64,
        height: 0,
        radius: 0,
        backdrop: None,
        blend: None,
        revision: 0,
    });
    assert_eq!((decoded.width, decoded.height), (64, 64));
}
#[test]
fn background_wash_stays_small_and_smooth() {
    let directory =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/slint/artwork-test");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("gradient.png");
    let source = image::RgbaImage::from_fn(160, 160, |x, _| {
        image::Rgba([(x * 255 / 159) as u8, 0, 0, 255])
    });
    source.save(&path).unwrap();
    let decoded = decode(Key {
        path: path.to_string_lossy().into_owned(),
        tiles: vec![],
        edge: 160,
        height: 0,
        radius: 0,
        backdrop: Some(BackdropStyle::Artwork),
        blend: None,
        revision: 0,
    });
    assert_eq!((decoded.width, decoded.height), (512, 512));
    let row = &decoded.bytes[256 * 512 * 4..257 * 512 * 4];
    assert!(row
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[0])
        .collect::<Vec<_>>()
        .windows(2)
        .all(|p| p[0].abs_diff(p[1]) <= 3));
    assert_eq!(decoded.bytes.len(), 4 * 512 * 512);
}
#[test]
fn full_player_shading_is_opaque_and_continuous_across_the_center() {
    let directory =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/slint/artwork-test");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("full-blur.png");
    image::RgbaImage::from_pixel(160, 160, image::Rgba([200, 140, 100, 255]))
        .save(&path)
        .unwrap();
    let decoded = decode(Key {
        path: path.to_string_lossy().into_owned(),
        tiles: vec![],
        edge: 1024,
        height: 576,
        radius: 0,
        backdrop: BackdropStyle::from_setting("dimmed-artwork"),
        blend: None,
        revision: 0,
    });
    assert_eq!((decoded.width, decoded.height), (1024, 576));
    let row = &decoded.bytes[288 * 1024 * 4..289 * 1024 * 4];
    assert!(row.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    assert_eq!(&row[..4], &[26, 22, 19, 255]);
    assert_eq!(&row[512 * 4..513 * 4], &[59, 43, 34, 255]);
    assert!(row
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[0])
        .collect::<Vec<_>>()
        .windows(2)
        .all(|p| p[0].abs_diff(p[1]) <= 1));
    assert!(
        row[512 * 4] > row[0],
        "center ambience should remain more visible than the edges"
    );

    let soft = decode(Key {
        path: path.to_string_lossy().into_owned(),
        tiles: vec![],
        edge: 512,
        height: 288,
        radius: 0,
        backdrop: BackdropStyle::from_setting("soft-artwork"),
        blend: None,
        revision: 0,
    });
    assert_eq!((soft.width, soft.height), (512, 288));
    let top = &soft.bytes[..512 * 4];
    let bottom = &soft.bytes[287 * 512 * 4..];
    assert!(top
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| *p == [132, 92, 66, 255]));
    assert!(bottom
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| *p == [72, 50, 36, 255]));
}

#[test]
fn library_background_generation_stops_between_rows_when_cancelled() {
    let directory =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/slint/artwork-test");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("cancel-background.png");
    image::RgbImage::from_pixel(2, 2, image::Rgb([40, 80, 120]))
        .save(&path)
        .unwrap();
    let mut checkpoints = 0;
    let result = super::decode::decode_cancellable(
        Key {
            path: path.to_string_lossy().into_owned(),
            tiles: vec![],
            edge: 160,
            height: 0,
            radius: 0,
            backdrop: Some(BackdropStyle::Artwork),
            blend: Some(BackgroundBlend::library(false)),
            revision: 0,
        },
        |_| {
            checkpoints += 1;
            checkpoints < 4
        },
    );
    assert!(result.cancelled);
    assert!(result.bytes.is_empty());
    assert_eq!(checkpoints, 4);
}

#[test]
fn decorative_background_requests_stay_small_at_large_display_sizes() {
    let mut cache = ArtworkCache::new(4 * 1024 * 1024);
    cache.stop_worker();
    let (tx, jobs) = mpsc::sync_channel(8);
    cache.tx = tx;
    cache.panel_backdrop("background", 7680, 4320, 0, BackdropStyle::Artwork);
    let requested = jobs.try_recv().unwrap();
    assert_eq!((requested.edge, requested.height), (512, 288));
    cache.prefetch_backdrop("prefetched", 7680, 4320, 0, BackdropStyle::Artwork);
    let prefetched = cache.prefetch.back().unwrap();
    assert_eq!((prefetched.edge, prefetched.height), (512, 288));
    for setting in ["dimmed-artwork", "soft-artwork"] {
        let style = BackdropStyle::from_setting(setting).unwrap();
        for (width, height, expected) in [(7680, 4320, (512, 288)), (4320, 7680, (288, 512))] {
            cache.panel_backdrop(setting, width, height, 0, style);
            let requested = jobs.try_recv().unwrap();
            assert_eq!((requested.edge, requested.height), expected);
            cache.prefetch_backdrop(&format!("{setting}-prefetch"), width, height, 0, style);
            let prefetched = cache.prefetch.back().unwrap();
            assert_eq!((prefetched.edge, prefetched.height), expected);
        }
    }
    cache.player_cover("foreground", 512, 0);
    let foreground = cache.priority.lock().unwrap().clone().unwrap();
    assert_eq!((foreground.edge, foreground.height), (512, 512));
}

#[test]
fn optimized_cover_masks_match_original_alpha_at_small_and_large_sizes() {
    for edge in [3, 16, 63, 144, 180, 256] {
        for radius in [1, 3, 8, edge / 2] {
            let source = image::RgbaImage::from_fn(edge, edge, |x, y| {
                image::Rgba([30, 60, 90, (x * 17 + y * 31) as u8])
            });
            let mut expected = source.clone();
            let radius = radius.min(edge / 2);
            let r = radius as f32;
            for y in 0..radius {
                for x in 0..radius {
                    let dx = r - (x as f32 + 0.5);
                    let dy = r - (y as f32 + 0.5);
                    let coverage = (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                    for (px, py) in [
                        (x, y),
                        (edge - 1 - x, y),
                        (x, edge - 1 - y),
                        (edge - 1 - x, edge - 1 - y),
                    ] {
                        let pixel = expected.get_pixel_mut(px, py);
                        pixel.0[3] = (pixel.0[3] as f32 * coverage).round() as u8;
                    }
                }
            }
            let mut actual = source;
            round_corners(&mut actual, radius);
            assert_eq!(
                actual, expected,
                "mask changed at edge={edge} radius={radius}"
            );
        }
    }
}
