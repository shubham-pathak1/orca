mod actions;
pub(super) use actions::{
    verify_controller, verify_queue_remove_and_audio_details, verify_seek_previews,
    verify_tables_and_collection_play,
};

use super::*;

pub(super) fn verify(case: &mut UiCase) {
    let ui = &case.ui;
    let window = &case.window;

    let pixels = &mut case.pixels;
    let songs = &case.songs;
    // Already-loaded grid rows exercise native scrolling without image-decoding noise.
    let fixture = |color: [u8; 4]| {
        slint::Image::from_rgba8(
            slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                &color.repeat(100 * 100),
                100,
                100,
            ),
        )
    };
    let colored_rows: Vec<slint::ModelRc<Song>> = (0..6)
        .map(|index| {
            Rc::new(VecModel::from(vec![
                Song {
                    path: format!("scroll-{index}").into(),
                    title: format!("Row {index}").into(),
                    cover: fixture(if index == 0 {
                        [220, 0, 0, 255]
                    } else {
                        [0, 0, 220, 255]
                    }),
                    ..Default::default()
                };
                6
            ]))
            .into()
        })
        .collect();
    ui.library().set_columns(6);
    ui.library()
        .set_song_grid(Rc::new(VecModel::from(colored_rows)).into());
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    assert!(pixels[150 * 1280 + 100].r > 150);
    let unselected = pixels.clone();
    let previous_track = ui.player().get_now();
    ui.player().set_now(Song {
        path: "scroll-0".into(),
        ..previous_track.clone()
    });
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    assert!(
        (84..260)
            .flat_map(|y| (76..250).map(move |x| y * 1280 + x))
            .filter(|&index| pixels[index] != unselected[index])
            .count()
            > 100,
        "the loaded song must have a visible selection frame in the library grid"
    );
    screenshot(pixels, "selected-song-grid-smoke");
    ui.player().set_now(previous_track);
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    let red_height = |pixels: &[slint::Rgb8Pixel]| {
        (100..600)
            .filter(|&y| {
                let pixel = pixels[y * 1280 + 100];
                pixel.r > 150 && pixel.b < 80
            })
            .count()
    };
    let initial_red = red_height(pixels);
    slint::platform::update_timers_and_animations();
    window.dispatch_event(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(100.0, 150.0),
        delta_x: 0.0,
        delta_y: -50.0,
    });
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    let final_red = red_height(pixels);
    assert_eq!(
        initial_red - final_red,
        50,
        "public phase-less pointer input must preserve its distance through the native grid"
    );
    for delta in [-1.8, -2.2] {
        slint::platform::update_timers_and_animations();
        window.dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(100.0, 150.0),
            delta_x: 0.0,
            delta_y: delta,
        });
        window.draw_if_needed(|renderer| {
            renderer.render(pixels, 1280);
        });
    }
    // Public PointerScrolled dispatches Slint's direct/cancelled phase. Real
    // Winit wheel/gesture phases and their physics are handled by the backend.
    std::thread::sleep(Duration::from_millis(220));
    slint::platform::update_timers_and_animations();
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    let precise_red = red_height(pixels);
    assert!(
        (3..=5).contains(&(final_red - precise_red)),
        "small wheel inputs must preserve their complete distance"
    );
    let precise_settled = pixels.clone();
    std::thread::sleep(Duration::from_millis(110));
    slint::platform::update_timers_and_animations();
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    assert_eq!(
        *pixels, precise_settled,
        "fine input must not leave a trailing animation"
    );
    let start = ui.library().get_artwork_scroll_position();
    let mut previous = start;
    for delta in [-50.0, -80.0, -100.0, -35.0] {
        slint::platform::update_timers_and_animations();
        window.dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(100.0, 150.0),
            delta_x: 0.0,
            delta_y: delta,
        });
        std::thread::sleep(Duration::from_millis(12));
        slint::platform::update_timers_and_animations();
        window.draw_if_needed(|renderer| {
            renderer.render(pixels, 1280);
        });
        let position = ui.library().get_artwork_scroll_position();
        assert!(
            position <= previous + 0.5,
            "continuous downward input must not jump backward while rows recycle"
        );
        previous = position;
    }
    std::thread::sleep(Duration::from_millis(220));
    slint::platform::update_timers_and_animations();
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    assert!(
        (ui.library().get_artwork_scroll_position() - (start - 265.0)).abs() < 2.0,
        "native input routing must preserve total wheel distance across recycled rows"
    );
    slint::platform::update_timers_and_animations();
    window.dispatch_event(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(100.0, 150.0),
        delta_x: 0.0,
        delta_y: -900.0,
    });
    std::thread::sleep(Duration::from_millis(220));
    slint::platform::update_timers_and_animations();
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    assert!(
        pixels[150 * 1280 + 100].b > 150,
        "large native wheel movement must reach the following grid rows"
    );
    let settled = pixels.clone();
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(17));
        slint::platform::update_timers_and_animations();
        window.draw_if_needed(|renderer| {
            renderer.render(pixels, 1280);
        });
    }
    assert_eq!(
        *pixels, settled,
        "grid must not continue animating after wheel input stops"
    );
    let selected = Rc::new(RefCell::new(Vec::new()));
    let observed = selected.clone();
    ui.player()
        .on_play(move |path| observed.borrow_mut().push(path.to_string()));
    ui.library().set_jump_index(0);
    ui.library()
        .set_jump_revision(ui.library().get_jump_revision() + 1);
    ui.window().request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    let position = slint::LogicalPosition::new(100.0, 150.0);
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    ui.library().set_jump_index(12);
    ui.library()
        .set_jump_revision(ui.library().get_jump_revision() + 1);
    ui.window().request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    assert_eq!(ui.library().get_library_scroll_index(), 12);
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    assert!(
        selected.borrow().is_empty(),
        "recycling a pressed card must not play its replacement: {:?}",
        selected.borrow()
    );
    click(window, 100.0, 150.0);
    assert_eq!(&*selected.borrow(), &["scroll-2"]);
    let played = case.played.clone();
    ui.player().on_play(move |_| played.set(played.get() + 1));
    let mut initial = vec![songs.row_data(0).unwrap()];
    initial.resize(6, Song::default());
    ui.library().set_song_grid(
        Rc::new(VecModel::from(
            vec![Rc::new(VecModel::from(initial)).into()],
        ))
        .into(),
    );
    ui.library().set_jump_index(0);
    ui.library()
        .set_jump_revision(ui.library().get_jump_revision() + 1);
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    // Catalog overviews share wheel handling and virtualized rows, including
    // compact artist and playlist entries.
    for view in ["artists", "albums", "genres", "playlists"] {
        ui.shell().set_view(view.into());
        ui.library().set_group_columns(6);
        ui.library().set_group_grid(
            Rc::new(VecModel::from(
                (0..30)
                    .map(|row| {
                        Rc::new(VecModel::from(
                            (0..6)
                                .map(|cell| CatalogGroup {
                                    key: format!("{view}-{row}-{cell}").into(),
                                    title: format!("Group {row}").into(),
                                    subtitle: format!("Details {row}").into(),
                                    cover: fixture(if row < 3 {
                                        [220, 0, 0, 255]
                                    } else {
                                        [0, 0, 220, 255]
                                    }),
                                    ..Default::default()
                                })
                                .collect::<Vec<_>>(),
                        ))
                        .into()
                    })
                    .collect::<Vec<slint::ModelRc<CatalogGroup>>>(),
            ))
            .into(),
        );
        window.draw_if_needed(|renderer| {
            renderer.render(pixels, 1280);
        });
        let before = pixels.clone();
        slint::platform::update_timers_and_animations();
        window.dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(100.0, 150.0),
            delta_x: 0.0,
            delta_y: -600.0,
        });
        window.draw_if_needed(|renderer| {
            renderer.render(pixels, 1280);
        });
        assert_ne!(
            *pixels, before,
            "{view} overview must respond to wheel scrolling"
        );
        let scrolled_pixel = pixels[150 * 1280 + 100];
        let previous_scroll = ui.library().get_catalog_scroll_y();
        assert!(
            previous_scroll < 0.0,
            "{view} should record its scroll position"
        );
        ui.library().set_detail_key(format!("{view}-0-0").into());
        window.draw_if_needed(|renderer| {
            renderer.render(pixels, 1280);
        });
        ui.library().set_detail_key("".into());
        window.draw_if_needed(|renderer| {
            renderer.render(pixels, 1280);
        });
        ui.library().set_catalog_scroll_target(previous_scroll);
        ui.library().set_catalog_scroll_restore_revision(
            ui.library()
                .get_catalog_scroll_restore_revision()
                .wrapping_add(1),
        );
        window.draw_if_needed(|renderer| {
            renderer.render(pixels, 1280);
        });
        std::thread::sleep(Duration::from_millis(20));
        slint::platform::update_timers_and_animations();
        window.draw_if_needed(|renderer| {
            renderer.render(pixels, 1280);
        });
        screenshot(pixels, &format!("catalog-return-{view}"));
        assert!(
            (ui.library().get_catalog_scroll_y() - previous_scroll).abs() < 1.0,
            "{view} should return to the previous scroll position: before {previous_scroll}, after {}",
            ui.library().get_catalog_scroll_y()
        );
        assert_eq!(
            pixels[150 * 1280 + 100],
            scrolled_pixel,
            "{view} should show the same row after returning"
        );
    }
    let saved_songs = ui.library().get_songs();
    let saved_grid = ui.library().get_song_grid();
    let saved_groups = ui.library().get_group_grid();
    ui.shell().set_view("songs".into());
    ui.preferences().set_grid(true);
    ui.library().set_library_view_restore(false);
    let library: Vec<Song> = (0..600)
        .map(|index| Song {
            path: format!("position-{index}").into(),
            title: format!("Song {index}").into(),
            ..Default::default()
        })
        .collect();
    ui.library()
        .set_songs(Rc::new(VecModel::from(library.clone())).into());
    ui.library().set_song_grid(
        Rc::new(VecModel::from(
            library
                .chunks(6)
                .map(|chunk| Rc::new(VecModel::from(chunk.to_vec())).into())
                .collect::<Vec<slint::ModelRc<Song>>>(),
        ))
        .into(),
    );
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    std::thread::sleep(Duration::from_millis(20));
    slint::platform::update_timers_and_animations();
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    ui.library().set_jump_index(180);
    ui.library()
        .set_jump_revision(ui.library().get_jump_revision().wrapping_add(1));
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    std::thread::sleep(Duration::from_millis(20));
    slint::platform::update_timers_and_animations();
    window.draw_if_needed(|renderer| {
        renderer.render(pixels, 1280);
    });
    let anchor = ui.library().get_library_scroll_index();
    screenshot(pixels, "library-anchor-before-switch");
    assert!(
        anchor >= 174,
        "grid should record a song anchor after jumping, got {anchor}"
    );
    for grid in [false, true] {
        ui.library().set_library_view_restore(true);
        ui.preferences().set_grid(grid);
        window.draw_if_needed(|renderer| {
            renderer.render(pixels, 1280);
        });
        std::thread::sleep(Duration::from_millis(25));
        slint::platform::update_timers_and_animations();
        window.draw_if_needed(|renderer| {
            renderer.render(pixels, 1280);
        });
        assert!(
            (ui.library().get_library_scroll_index() - anchor).abs() < 6,
            "switching list/grid must preserve the visible song range"
        );
        if !grid {
            assert!(
                (ui.library().get_song_first() - anchor).abs() <= 2,
                "the rendered list viewport must restore near the grid's song anchor"
            );
        }
        screenshot(
            pixels,
            if grid {
                "library-position-restored-grid"
            } else {
                "library-position-restored-list"
            },
        );
    }
    ui.library().set_songs(Default::default());
    ui.library().set_song_grid(Default::default());
    ui.library().set_group_grid(Default::default());
    ui.library().set_search("missing result".into());
    for view in ["songs", "artists", "albums", "genres", "playlists"] {
        ui.shell().set_view(view.into());
        ui.library().set_catalog_loading(true);
        window.draw_if_needed(|renderer| {
            renderer.render(pixels, 1280);
        });
        let pending = pixels.clone();
        ui.library().set_catalog_loading(false);
        window.draw_if_needed(|renderer| {
            renderer.render(pixels, 1280);
        });
        let changed = (200..650)
            .flat_map(|y| (200..1000).map(move |x| y * 1280 + x))
            .filter(|&index| pixels[index] != pending[index])
            .count();
        assert!(
            changed > 100,
            "{view} must show an empty-search message only after loading finishes"
        );
        screenshot(pixels, &format!("empty-search-{view}"));
    }
    ui.library().set_search("".into());
    ui.library().set_songs(saved_songs);
    ui.library().set_song_grid(saved_grid);
    ui.library().set_group_grid(saved_groups);
    ui.shell().set_view("songs".into());
}
