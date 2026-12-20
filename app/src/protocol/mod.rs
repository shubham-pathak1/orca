//! Messages crossing the UI/service thread boundary. No Slint handles or borrowed UI data.
mod actions;
pub use actions::{CollectionAction, PlayerAction, QueueAction};
pub use orca_services::operation_types::{OperationError, OperationRequest, OperationResult};
use orca_services::types::{Group, Query, Snapshot, Statistics, Track};
pub use orca_services::types::{MetadataAssetKind, MetadataDocument, MetadataRequest};
pub use orca_services::types::{PlaylistChange, PlaylistEdit};
use orca_services::FolderNode;
use serde::{Deserialize, Serialize};
pub enum Request {
    Browse(u64, Query, String),
    Page(u64, u32),
    Play(String, bool, Query),
    Collection(CollectionAction, Query),
    Command(PlayerAction),
    Seek {
        path: String,
        position_ms: f64,
    },
    Volume(f64),
    Equalizer(orca_services::types::EqualizerSettings),
    Folder(String),
    FolderPreview {
        root: String,
        current: String,
        adding: bool,
        revision: i32,
    },
    AddFolder(String, Vec<(String, String)>),
    SetFolderRule {
        root: String,
        path: String,
        mode: String,
        revision: i32,
    },
    Refresh,
    SuspendWindow,
    RestoreWindow,
    RefreshLyrics(String),
    Reconcile,
    ArtworkRefresh(u64, Vec<u32>),
    SourceChanged,
    CollectionDraft(String),
    Queue(QueueAction),
    Operation(OperationRequest),
    Metadata(MetadataRequest),
    Context(String, i32),
    Playlist(PlaylistEdit),
    PlaylistChoices(i64),
    PlaylistRange {
        query: Query,
        first: usize,
        last: usize,
        token: i32,
    },
    LikedStatus(i64),
    ToggleLiked(i64),
    Settings(Settings),
    OutputDevices,
    RetryOutput,
    Font(i32, String),
    Shutdown,
}
pub enum Event {
    Page(u64, u32, u32, Vec<Track>),
    PagesSkipped(u64, Vec<u32>),
    Groups(u64, Vec<Group>),
    Statistics(Statistics),
    FolderChildren {
        root: String,
        current: String,
        adding: bool,
        open: bool,
        revision: i32,
        nodes: Vec<FolderNode>,
    },
    Playback(Snapshot),
    PlaybackCollection(Option<Query>),
    OutputDevices(Result<Vec<orca_services::types::OutputDevice>, String>),
    Now(Track),
    GroupGone(u64, String, String, String),
    CollectionDraft(String),
    Queue(Vec<Track>),
    Neighbors(String, Vec<Track>),
    Modes(bool, u8),
    Analysis(u64, String, String, Vec<f32>),
    LocalLyrics(u64, String),
    Lyrics(u64, String, String, bool),
    LyricsCleared(u64),
    Romanized(u64, Vec<String>),
    Metadata(MetadataDocument, bool, i32),
    MetadataAsset {
        kind: MetadataAssetKind,
        target: String,
        generation: i32,
        revision: i32,
        result: Result<String, String>,
    },
    Context(i32, Result<Track, String>),
    Playlists(Vec<Group>),
    PlaylistChoices(i64, Vec<Group>, Vec<i64>),
    PlaylistFailed(String, bool),
    PlaylistRangeLoaded(u64, i32, Vec<i32>),
    LikedStatus(i64, bool),
    Jump(u64, u32),
    Operation(OperationRequest, OperationResult),
    CatalogDetail(u64, OperationRequest, OperationResult),
    CatalogError(u64, String),
    OperationFailed(OperationRequest, OperationError),
    MetadataSaved(String, i32, bool),
    MetadataFailed(i32, String),
    PlaylistChanged {
        change: PlaylistChange,
        id: Option<i64>,
    },
    AutomaticArtworkUpdated,
    Error(String),
    Ready,
    LibraryChanged,
    LibraryScanned,
    Font(i32, String, Result<Vec<u8>, String>),
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub light_theme: bool,
    pub browse_artwork: bool,
    pub compact_artwork: bool,
    pub full_artwork: bool,
    pub grid: bool,
    pub folder_grid: bool,
    pub sort: String,
    pub scale: f32,
    pub quality_info: bool,
    pub lyrics_left_aligned: bool,
    pub soft_lyric_sweep: bool,
    pub blur_unfocused_lyrics: bool,
    pub lyrics_blur_strength: u8,
    #[serde(alias = "romanize_lyrics")]
    pub romanization_mode: orca_services::types::RomanizationMode,
    pub romanization_languages: Vec<String>,
    pub show_tooltips: bool,
    pub show_liked_songs: bool,
    pub dynamic_accent: bool,
    pub blurred_background: bool,
    pub full_player_background: String,
    pub auto_hide_player_controls: bool,
    pub sidebar_pages: Vec<String>,
    pub gapless: bool,
    pub replaygain: bool,
    pub equalizer: orca_services::types::EqualizerSettings,
    pub output: orca_services::types::OutputPreference,
    pub auto_artwork: bool,
    pub icon_sidebar: bool,
    pub seek_style: String,
    pub font_family: String,
    pub font_path: String,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            light_theme: false,
            browse_artwork: true,
            compact_artwork: true,
            full_artwork: true,
            grid: true,
            folder_grid: true,
            sort: "artist".into(),
            scale: 1.0,
            quality_info: true,
            lyrics_left_aligned: false,
            soft_lyric_sweep: false,
            blur_unfocused_lyrics: false,
            lyrics_blur_strength: 30,
            romanization_mode: Default::default(),
            romanization_languages: Vec::new(),
            show_tooltips: true,
            show_liked_songs: true,
            dynamic_accent: true,
            blurred_background: false,
            full_player_background: String::new(),
            auto_hide_player_controls: false,
            sidebar_pages: [
                "songs",
                "artists",
                "albums",
                "genres",
                "playlists",
                "folders",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            gapless: true,
            replaygain: false,
            equalizer: Default::default(),
            output: Default::default(),
            auto_artwork: false,
            icon_sidebar: true,
            seek_style: "waveform".into(),
            font_family: "Plus Jakarta Sans".into(),
            font_path: String::new(),
        }
    }
}

#[cfg(test)]
mod settings_tests {
    use super::Settings;
    #[test]
    fn romanization_is_opt_in_and_survives_restart() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(
            settings.romanization_mode,
            orca_services::types::RomanizationMode::Off
        );
        settings.romanization_mode = orca_services::types::RomanizationMode::Selected;
        settings.romanization_languages = vec!["ja".into(), "ko".into()];
        let restored: Settings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.romanization_mode, settings.romanization_mode);
        assert_eq!(
            restored.romanization_languages,
            settings.romanization_languages
        );
        let legacy: Settings = serde_json::from_str(r#"{"romanize_lyrics":true}"#).unwrap();
        assert_eq!(
            legacy.romanization_mode,
            orca_services::types::RomanizationMode::All
        );
        let legacy: Settings = serde_json::from_str(r#"{"romanize_lyrics":false}"#).unwrap();
        assert_eq!(
            legacy.romanization_mode,
            orca_services::types::RomanizationMode::Off
        );
    }
    #[test]
    fn lyrics_blur_is_opt_in_and_strength_survives_restart() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert!(!settings.blur_unfocused_lyrics);
        assert_eq!(settings.lyrics_blur_strength, 30);
        settings.blur_unfocused_lyrics = true;
        settings.lyrics_blur_strength = 75;
        let restored: Settings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert!(restored.blur_unfocused_lyrics);
        assert_eq!(restored.lyrics_blur_strength, 75);
    }
    #[test]
    fn output_defaults_to_shared_and_retains_stable_device_id() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert!(settings.output.device_id.is_empty());
        assert!(!settings.output.exclusive);
        settings.output.device_id = "endpoint-with-stable-id".into();
        settings.output.exclusive = true;
        let restored: Settings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.output, settings.output);
    }

    #[test]
    fn tooltips_default_on_for_existing_profiles_and_persist_when_disabled() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert!(settings.show_tooltips);
        settings.show_tooltips = false;
        let restored: Settings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert!(!restored.show_tooltips);
    }

    #[test]
    fn lyrics_alignment_defaults_centered_and_survives_settings_round_trip() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert!(!settings.lyrics_left_aligned);
        settings.lyrics_left_aligned = true;
        let restored: Settings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert!(restored.lyrics_left_aligned);
    }

    #[test]
    fn replaygain_defaults_off_and_survives_settings_round_trip() {
        let legacy: Settings = serde_json::from_str("{}").unwrap();
        assert!(!legacy.replaygain);

        let mut enabled = legacy;
        enabled.replaygain = true;
        let restored: Settings =
            serde_json::from_str(&serde_json::to_string(&enabled).unwrap()).unwrap();
        assert!(restored.replaygain);
    }
}
