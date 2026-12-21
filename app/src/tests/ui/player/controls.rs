use super::*;

pub(in crate::tests::ui) fn verify_auto_hide(case: &mut UiCase) {
    case.ui.preferences().set_full_artwork(true);
    case.ui.player().set_full_player(true);
    case.ui.player().set_playing(true);
    case.ui.preferences().set_auto_hide_player_controls(true);
    case.ui.shell().set_keyboard_navigation(false);
    case.ui.lyrics().set_lyrics_open(false);
    case.ui.player().set_queue_open(false);
    case.ui.dialogs().set_playlist_picker_open(false);
    case.ui.player().set_player_interacting(false);
    case.window.draw_if_needed(|renderer| {
        renderer.render(&mut case.pixels, 1280);
    });
    let visible_cover_size = case.ui.player().get_player_cover_size();
    case.window.dispatch_event(WindowEvent::PointerMoved {
        position: slint::LogicalPosition::new(30.0, 400.0),
    });
    assert!(!case.ui.player().get_player_idle());
    std::thread::sleep(Duration::from_millis(3100));
    slint::platform::update_timers_and_animations();
    assert!(
        case.ui.player().get_player_idle(),
        "full player must become idle after three seconds"
    );
    std::thread::sleep(Duration::from_millis(180));
    slint::platform::update_timers_and_animations();
    case.window.draw_if_needed(|renderer| {
        renderer.render(&mut case.pixels, 1280);
    });
    assert!(
        case.ui.player().get_player_cover_size() > visible_cover_size,
        "idle artwork should grow when controls release their layout space"
    );
    case.window.dispatch_event(WindowEvent::PointerMoved {
        position: slint::LogicalPosition::new(35.0, 401.0),
    });
    assert!(
        !case.ui.player().get_player_idle(),
        "pointer movement must reveal controls"
    );
    case.ui.preferences().set_auto_hide_player_controls(false);
    case.ui.player().set_playing(false);
    case.ui.player().set_full_player(false);
}

pub(in crate::tests::ui) fn verify_controller(ui: &OrcaWindow) {
    let (tx, rx) = std::sync::mpsc::channel();
    let player = Rc::new(crate::playback::state::PlayerModels::new());
    *player.lines.borrow_mut() =
        crate::lyrics::parse("[00:01.00]First line\n[00:02.00]Second line");
    controllers::player::install(ui, tx, player.clone());

    ui.player().set_now(Song {
        path: "seek-fixture.wav".into(),
        ..Default::default()
    });
    ui.player().set_duration(3000.0);
    ui.player().invoke_seek(f32::NAN);
    assert!(rx.try_recv().is_err());
    assert!(player.preview.borrow().is_none());
    ui.player().invoke_seek(9000.0);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Request::Seek { path, position_ms } if path == "seek-fixture.wav" && position_ms == 3000.0
    ));
    assert_eq!(ui.player().get_position(), 3000.0);
    assert_eq!(ui.lyrics().get_active_line(), 1);
    ui.player().invoke_seek(-50.0);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Request::Seek { path, position_ms } if path == "seek-fixture.wav" && position_ms == 0.0
    ));
    assert_eq!(ui.player().get_position(), 0.0);
    ui.player().set_output_unprocessed(false);
    ui.player().invoke_volume_changed(f32::INFINITY);
    assert!(rx.try_recv().is_err());
    ui.player().invoke_volume_changed(2.0);
    assert!(matches!(rx.try_recv().unwrap(),Request::Volume(value) if value==1.0));
    ui.player().set_output_unprocessed(true);
    ui.player().invoke_volume_changed(0.5);
    assert!(matches!(rx.try_recv().unwrap(), Request::Volume(value) if value==0.5));
    ui.player().set_output_active_unprocessed(true);
    ui.player().invoke_volume_changed(0.25);
    assert!(rx.try_recv().is_err());
    ui.player().set_output_active_unprocessed(false);
    ui.player().set_output_unprocessed(false);
}

#[test]
fn active_player_buttons_share_size_and_vertical_center() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(OffscreenPlatform(window.clone()))).unwrap();
    let ui = OrcaWindow::new().unwrap();
    ui.preferences().set_full_artwork(false);
    ui.preferences().set_full_player_background("off".into());
    ui.preferences().set_show_liked_songs(true);
    ui.preferences().set_auto_hide_player_controls(false);
    ui.player().set_now(Song {
        id: 1,
        path: "controls.wav".into(),
        title: "Controls".into(),
        ..Default::default()
    });
    ui.player()
        .set_player_accent(slint::Color::from_rgb_u8(20, 220, 80));
    ui.player().set_full_player(true);
    ui.player().set_liked(true);
    ui.player().set_shuffle(true);
    ui.player().set_repeat(1);
    ui.dialogs().set_playlist_picker_open(true);
    ui.show().unwrap();
    for dpr in [1.0_f32, 1.25, 1.5] {
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: dpr });
        ui.shell().set_display_dpr(dpr);
        for (width, height) in [(1000, 640), (1280, 820), (1920, 1080)] {
            let w = (width as f32 * dpr) as usize;
            let h = (height as f32 * dpr) as usize;
            window.set_size(slint::PhysicalSize::new(w as u32, h as u32));
            for lyrics in [false, true] {
                ui.lyrics().set_lyrics_open(lyrics);
                let mut pixels = vec![slint::Rgb8Pixel::default(); w * h];
                window.request_redraw();
                window.draw_if_needed(|renderer| {
                    renderer.render(&mut pixels, w);
                });
                let green = |p: slint::Rgb8Pixel| p.r == 20 && p.g == 220 && p.b == 80;
                let mut boxes = Vec::new();
                let mut start = None;
                for x in 0..=w {
                    let marked =
                        x < w && (h / 3..h).filter(|&y| green(pixels[y * w + x])).count() > 5;
                    if marked {
                        start.get_or_insert(x);
                    } else if let Some(left) = start.take() {
                        if x - left < (14.0 * dpr) as usize {
                            continue;
                        }
                        let ys: Vec<_> = (h / 3..h)
                            .filter(|&y| (left..x).any(|column| green(pixels[y * w + column])))
                            .collect();
                        boxes.push((x - left, *ys.first().unwrap(), *ys.last().unwrap()));
                    }
                }
                assert_eq!(boxes.len(),4,"four active controls at {width}x{height}, dpr={dpr}, lyrics={lyrics}: {boxes:?}");
                let reference = boxes[0];
                for item in &boxes[1..] {
                    assert!(
                        item.0.abs_diff(reference.0) <= 1,
                        "active tile widths differ: {boxes:?}"
                    );
                    assert!(
                        (item.1 + item.2).abs_diff(reference.1 + reference.2) <= 2,
                        "active controls are vertically offset: {boxes:?}"
                    );
                }
            }
        }
    }
    ui.hide().unwrap();
}
