//! Capture and restore the desktop's navigation and native window placement.
use super::*;

pub(super) struct SavedView {
    view: SharedString,
    settings_tab: i32,
    search: SharedString,
    sort: SharedString,
    detail_key: SharedString,
    detail_secondary: SharedString,
    detail_title: SharedString,
    detail_sort: SharedString,
    song_scroll_index: i32,
    song_scroll_fraction: f32,
    catalog_scroll: f32,
    detail_scroll: f32,
    full_player: bool,
    lyrics_open: bool,
    queue_open: bool,
    pub(super) placement: WindowPlacement,
    pub(super) fullscreen: bool,
}

#[derive(Clone, Copy)]
pub(super) struct WindowPlacement {
    position: Option<PhysicalPosition>,
    size: PhysicalSize,
    pub(super) maximized: bool,
    #[cfg(windows)]
    pub(super) minimized_restore: Option<WINDOWPLACEMENT>,
}

impl WindowPlacement {
    pub(super) fn capture(window: &slint::Window) -> Self {
        #[cfg(windows)]
        if let Some(placement) = window
            .with_winit_window(|native| {
                (native.is_minimized() == Some(true)).then(|| {
                    let mut placement = WINDOWPLACEMENT {
                        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                        ..Default::default()
                    };
                    let restore = win32_handle(native)
                        .filter(
                            |&handle| unsafe { GetWindowPlacement(handle, &mut placement) } != 0,
                        )
                        .map(|_| restore_minimized_placement(placement));
                    Self {
                        position: None,
                        size: PhysicalSize::new(0, 0),
                        maximized: restore
                            .is_some_and(|placement| placement.showCmd == SW_SHOWMAXIMIZED as u32),
                        minimized_restore: restore,
                    }
                })
            })
            .flatten()
        {
            return placement;
        }
        Self {
            position: Some(window.position()),
            size: window.size(),
            maximized: window.is_maximized(),
            #[cfg(windows)]
            minimized_restore: None,
        }
    }

    pub(super) fn restore_bounds(self, window: &slint::Window) {
        if let Some(position) = self.position {
            window.set_position(position);
        }
        if !self.maximized && self.size.width > 0 && self.size.height > 0 {
            window.set_size(self.size);
        }
    }
}

#[cfg(windows)]
pub(super) fn win32_handle(window: &slint::winit_030::winit::window::Window) -> Option<HWND> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as HWND),
        _ => None,
    }
}

#[cfg(windows)]
pub(super) fn restore_minimized_placement(mut placement: WINDOWPLACEMENT) -> WINDOWPLACEMENT {
    // Keep the native workspace coordinates so Windows can account for the taskbar and monitor.
    placement.showCmd = if placement.flags & WPF_RESTORETOMAXIMIZED != 0 {
        SW_SHOWMAXIMIZED as u32
    } else {
        SW_SHOWNORMAL as u32
    };
    placement.flags = 0;
    placement
}

impl SavedView {
    pub(super) fn capture(ui: &OrcaWindow, fullscreen_origin: Option<WindowPlacement>) -> Self {
        let library = ui.library();
        let window = ui.window();
        Self {
            view: ui.shell().get_view(),
            settings_tab: ui.shell().get_settings_tab(),
            search: library.get_search(),
            sort: library.get_sort(),
            detail_key: library.get_detail_key(),
            detail_secondary: library.get_detail_secondary(),
            detail_title: library.get_detail_title(),
            detail_sort: library.get_detail_sort(),
            song_scroll_index: library.get_library_scroll_index(),
            song_scroll_fraction: library.get_library_scroll_fraction(),
            catalog_scroll: library.get_catalog_scroll_y(),
            detail_scroll: library.get_artwork_scroll_position(),
            full_player: ui.player().get_full_player(),
            lyrics_open: ui.lyrics().get_lyrics_open(),
            queue_open: ui.player().get_queue_open(),
            placement: fullscreen_origin
                .filter(|_| window.is_fullscreen())
                .unwrap_or_else(|| WindowPlacement::capture(window)),
            fullscreen: window.is_fullscreen(),
        }
    }

    pub(super) fn restore(&self, ui: &OrcaWindow) {
        let library = ui.library();
        ui.shell().set_view(self.view.clone());
        ui.shell().set_settings_tab(self.settings_tab);
        library.set_search(self.search.clone());
        library.set_sort(self.sort.clone());
        library.set_detail_key(self.detail_key.clone());
        library.set_detail_secondary(self.detail_secondary.clone());
        library.set_detail_title(self.detail_title.clone());
        library.set_detail_sort(self.detail_sort.clone());
        ui.player().set_full_player(self.full_player);
        ui.lyrics().set_lyrics_open(self.lyrics_open);
        ui.player().set_queue_open(self.queue_open);
        self.placement.restore_bounds(ui.window());
        if !self.fullscreen && !cfg!(windows) {
            ui.window().set_maximized(self.placement.maximized);
        }
        ui.window().set_fullscreen(self.fullscreen);
    }

    pub(super) fn restore_scroll(&self, ui: &OrcaWindow) {
        let library = ui.library();
        if !self.detail_key.is_empty() {
            library.set_detail_scroll_target(self.detail_scroll);
            library.set_library_view_restore(self.detail_scroll < 0.0);
        } else if self.view == "songs" {
            library.set_library_scroll_index(self.song_scroll_index);
            library.set_library_scroll_fraction(self.song_scroll_fraction);
            library.set_library_view_restore(
                self.song_scroll_index > 0 || self.song_scroll_fraction > 0.0,
            );
        } else if self.catalog_scroll < 0.0 {
            library.set_catalog_scroll_target(self.catalog_scroll);
            library.set_catalog_scroll_restore_pending(true);
        }
    }
}
