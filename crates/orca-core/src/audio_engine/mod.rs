mod equalizer;
pub use equalizer::EqualizerSettings;
#[cfg(windows)]
mod integer_playback;
mod output_source;
#[cfg(test)]
mod signal_tests;
mod sources;
mod waveform;
mod worker;
pub use waveform::{compute_waveform_peaks, compute_waveform_peaks_cancellable};
pub use worker::{spawn_audio_thread, spawn_audio_thread_managed};

pub const MAX_WAVEFORM_BUCKETS: usize = 1000;

use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use crate::audio_output::devices as output_devices;
use crate::audio_output::{OutputConfig, OutputStatus};
use log::error;
use serde::{Deserialize, Serialize};

const VISUALIZER_BUFFER_SIZE: usize = 120;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PlaybackState {
    pub current_path: Option<String>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub is_playing: bool,
    pub volume: f32,
    #[serde(default)]
    pub track_generation: u64,
    #[serde(default)]
    pub track_request_id: u64,
    #[serde(default)]
    pub error_request_id: u64,
    #[serde(skip)]
    active_request_id: u64,
    #[serde(default)]
    pub ended_generation: u64,
    #[serde(default)]
    pub ended: u64,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub error_revision: u64,
    #[serde(default)]
    pub output: OutputStatus,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            current_path: None,
            position_ms: 0,
            duration_ms: 0,
            is_playing: false,
            volume: 1.0,
            track_generation: 0,
            track_request_id: 0,
            error_request_id: 0,
            active_request_id: 0,
            ended_generation: 0,
            ended: 0,
            error: String::new(),
            error_revision: 0,
            output: OutputStatus::default(),
        }
    }
}

impl PlaybackState {
    fn advance_track_generation(&mut self) {
        self.track_generation = self.track_generation.wrapping_add(1);
        self.track_request_id = self.active_request_id;
    }

    fn finish_track(&mut self) {
        self.is_playing = false;
        self.ended_generation = self.track_generation;
        self.ended = self.ended.wrapping_add(1);
    }
}

fn report_playback_error(
    state: &Arc<Mutex<PlaybackState>>,
    action: &str,
    detail: &str,
    stopped: bool,
) {
    error!("Audio Engine: {action} error: {detail}");
    if let Ok(mut state) = state.lock() {
        state.error = format!("playback:{action}:{detail}");
        state.error_revision = state.error_revision.wrapping_add(1);
        state.error_request_id = state.active_request_id;
        if stopped {
            state.is_playing = false;
        }
    }
}

pub struct VisualizerData {
    pub peaks: Arc<Mutex<std::collections::VecDeque<f32>>>,
}

impl Default for VisualizerData {
    fn default() -> Self {
        Self {
            peaks: Arc::new(Mutex::new(std::collections::VecDeque::from(
                vec![0.0; VISUALIZER_BUFFER_SIZE],
            ))),
        }
    }
}

pub enum AudioCommand {
    Play(String), // Clears the active and preloaded sinks.
    TrackedPlay {
        path: String,
        id: u64,
        advance: bool,
    },
    Advance(String),         // Automatic start after a natural track end.
    PlayQueued(String, u64), // Deferred exclusive-rate transition, guarded by source generation.
    LoadPaused(String, Duration),
    PlayCrossfade(String, Duration),
    Toggle,
    Pause,
    Resume,
    Seek(Duration),
    SeekTrack {
        path: String,
        position: Duration,
        clear_queued: bool,
    },
    Stop,
    Shutdown,
    SetVolume(f32),
    SetReplayGain(bool),
    SetEqualizer(EqualizerSettings),
    QueueNext(String),
    ClearQueued,
    SetOutput(OutputConfig),
    DefaultOutputChanged,
    UpdateMetadata(String, u64, u64),
}

impl AudioCommand {
    fn resolve_toggle(self, playing: bool) -> Self {
        match self {
            Self::Toggle if playing => Self::Pause,
            Self::Toggle => Self::Resume,
            command => command,
        }
    }

    fn begin_tracked(self, state: &Arc<Mutex<PlaybackState>>) -> Self {
        match self {
            Self::TrackedPlay { path, id, advance } => {
                state.lock().unwrap().active_request_id = id;
                if advance {
                    Self::Advance(path)
                } else {
                    Self::Play(path)
                }
            }
            command => command,
        }
    }
    fn is_stale_seek(&self, current_path: Option<&str>) -> bool {
        matches!(self, Self::SeekTrack { path, .. } if Some(path.as_str()) != current_path)
    }
}

#[cfg(test)]
mod error_reporting_tests {
    use super::*;
    #[test]
    fn toggles_are_resolved_against_the_worker_state() {
        assert!(matches!(
            AudioCommand::Toggle.resolve_toggle(true),
            AudioCommand::Pause
        ));
        assert!(matches!(
            AudioCommand::Toggle.resolve_toggle(false),
            AudioCommand::Resume
        ));
    }
    #[test]
    fn targeted_seek_expires_when_the_active_track_changes() {
        let seek = AudioCommand::SeekTrack {
            path: "first.flac".into(),
            position: Duration::from_secs(10),
            clear_queued: true,
        };
        assert!(!seek.is_stale_seek(Some("first.flac")));
        assert!(seek.is_stale_seek(Some("next.flac")));
        assert!(seek.is_stale_seek(None));
    }

    #[test]
    fn decode_failure_stops_playback_and_reports_repeated_attempts() {
        let state = Arc::new(Mutex::new(PlaybackState {
            is_playing: true,
            current_path: Some("previous.flac".into()),
            ..Default::default()
        }));
        report_playback_error(&state, "play", "invalid header", true);
        {
            let s = state.lock().unwrap();
            assert!(!s.is_playing);
            assert_eq!(s.error_revision, 1);
            assert_eq!(s.error, "playback:play:invalid header");
            assert_eq!(s.current_path.as_deref(), Some("previous.flac"));
        }
        report_playback_error(&state, "play", "invalid header", true);
        assert_eq!(state.lock().unwrap().error_revision, 2);
    }
    #[test]
    fn failed_seek_or_preload_keeps_current_playback_running() {
        let state = Arc::new(Mutex::new(PlaybackState {
            is_playing: true,
            ..Default::default()
        }));
        for action in ["seek", "queue"] {
            report_playback_error(&state, action, "unsupported", false);
            assert!(state.lock().unwrap().is_playing);
        }
    }
}

#[cfg(test)]
mod waveform_cancellation_tests {
    #[test]
    fn cancelled_analysis_does_not_open_audio_file() {
        assert!(
            super::compute_waveform_peaks_cancellable("absent.flac", 720, || true)
                .unwrap_err()
                .contains("cancelled")
        );
    }
}
