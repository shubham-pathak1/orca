//! Unprocessed playback owns a separate integer source and endpoint. The
//! processed Rodio mixer is stopped before entering this loop.
use super::{AudioCommand, PlaybackState};
use crate::{
    audio_output::{IntegerOutput, OutputConfig, OutputStatus},
    integer_audio::{
        stream::{StreamControl, TrackStart},
        IntegerDecoder, IntegerFormat,
    },
};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

struct Player {
    config: OutputConfig,
    output: Option<IntegerOutput>,
    source: Option<Arc<StreamControl>>,
    events: Option<mpsc::Receiver<TrackStart>>,
    format: Option<IntegerFormat>,
    path: Option<String>,
    next: Option<QueuedTrack>,
    position_ms: u64,
    started: Option<Instant>,
    playing: bool,
}

struct QueuedTrack {
    path: String,
    probe: Option<(IntegerFormat, mpsc::Receiver<String>)>,
}

pub(super) enum Exit {
    Shutdown,
    SetOutput(OutputConfig),
    RetryShared {
        config: OutputConfig,
        track: SharedTrack,
        pending: Option<AudioCommand>,
    },
}

pub(super) struct SharedTrack {
    pub path: String,
    pub position_ms: u64,
    pub playing: bool,
    pub error: String,
}

impl Player {
    fn position(&self) -> u64 {
        self.position_ms.saturating_add(
            self.started
                .map(|time| time.elapsed().as_millis() as u64)
                .unwrap_or_default(),
        )
    }
    fn start(
        &mut self,
        path: String,
        position_ms: u64,
        playing: bool,
        state: &Arc<Mutex<PlaybackState>>,
    ) -> Result<(), SharedTrack> {
        let mut decoder = IntegerDecoder::open(Path::new(&path)).map_err(|error| SharedTrack {
            path: path.clone(),
            position_ms,
            playing,
            error,
        })?;
        let format = decoder.format;
        let duration_ms = decoder.duration_ms();
        let position_ms = if duration_ms > 0 {
            position_ms.min(duration_ms)
        } else {
            position_ms
        };
        let retry = |error| SharedTrack {
            path: path.clone(),
            position_ms,
            playing,
            error,
        };
        if let Some(error) = self
            .next
            .as_mut()
            .filter(|next| next.path == path)
            .and_then(|next| next.probe.take())
            .filter(|(probed, _)| *probed == format)
            .and_then(|(_, probe)| probe.try_recv().ok())
        {
            return Err(retry(error));
        }
        let frame =
            (position_ms as u128 * decoder.format.rate as u128 / 1000).min(u64::MAX as u128) as u64;
        if frame > 0 {
            decoder.seek_frame(frame).map_err(retry)?;
        }
        if let Some(output) = self.output.as_ref().filter(|_| self.format == Some(format)) {
            output.discard_pending();
            self.source
                .as_ref()
                .unwrap()
                .replace(decoder)
                .map_err(retry)?;
            output.set_draining(false);
        } else {
            state.lock().unwrap().output.switching = true;
            self.output = None;
            self.source = None;
            self.events = None;
            self.format = None;
            self.playing = false;
            self.started = None;
            let (source, stream, events) = StreamControl::new(decoder);
            let result = IntegerOutput::open_integer(&self.config, format, stream);
            let (output, mut status) = match result {
                Ok(result) => result,
                Err(error) => {
                    let mut state = state.lock().unwrap();
                    state.is_playing = false;
                    state.output = OutputStatus {
                        config: self.config.clone(),
                        revision: state.output.revision,
                        ..Default::default()
                    };
                    return Err(retry(error));
                }
            };
            status.notice = "Use your device's volume control.".into();
            status.revision = state.lock().unwrap().output.revision;
            state.lock().unwrap().output = status;
            self.output = Some(output);
            self.source = Some(source);
            self.events = Some(events);
            self.format = Some(format);
        }
        self.next = None;
        self.path = Some(path.clone());
        self.position_ms = position_ms;
        self.playing = playing;
        self.started = playing.then(Instant::now);
        self.output.as_ref().unwrap().set_active(playing);
        let mut state = state.lock().unwrap();
        state.current_path = Some(path);
        state.advance_track_generation();
        state.position_ms = position_ms;
        state.duration_ms = duration_ms;
        state.is_playing = playing;
        state.volume = 1.0;
        state.output.source_sample_rate = format.rate;
        state.error.clear();
        state.output.error.clear();
        Ok(())
    }
    fn queue(&mut self, path: String) {
        let mut probe = None;
        if let Ok(decoder) = IntegerDecoder::open(Path::new(&path)) {
            let format = decoder.format;
            if let Some(source) = self
                .source
                .as_ref()
                .filter(|source| source.format == format)
            {
                if source.queue(path.clone(), decoder).is_ok() {
                    self.next = Some(QueuedTrack { path, probe: None });
                    return;
                }
            } else {
                probe = IntegerOutput::probe_integer_format(&self.config, format)
                    .map(|probe| (format, probe));
            }
        }
        // This source may be playable only by the Shared decoder. Keep the
        // candidate and try it after the current track drains.
        if let Some(source) = &self.source {
            source.clear_queued();
        }
        self.next = Some(QueuedTrack { path, probe });
    }
}

/// Release the integer endpoint before returning control to the normal worker.
#[allow(clippy::too_many_arguments)]
pub(super) fn run<F: Fn(&str, u64)>(
    receiver: &mpsc::Receiver<AudioCommand>,
    state: &Arc<Mutex<PlaybackState>>,
    callback: Option<&F>,
    config: OutputConfig,
    first: Option<AudioCommand>,
    restore_current: bool,
    replaygain: &Arc<AtomicBool>,
    eq_enabled: &mut bool,
    eq_gains: &mut [f32; 5],
    processed_volume: &mut f32,
) -> Exit {
    let previous = state.lock().unwrap().clone();
    {
        let mut state = state.lock().unwrap();
        let revision = if restore_current {
            state.output.revision.wrapping_add(1)
        } else {
            state.output.revision
        };
        state.output = OutputStatus { config: config.clone(), revision,
            notice: "Unprocessed output requires a lossless integer WAV, AIFF or FLAC source and a matching exclusive device format.".into(), ..Default::default() };
        state.volume = 1.0;
        state.is_playing = false;
    }
    let mut player = Player {
        config,
        output: None,
        source: None,
        events: None,
        format: None,
        path: previous.current_path.clone(),
        next: None,
        position_ms: previous.position_ms,
        started: None,
        playing: false,
    };
    if let Some(path) = previous.current_path.filter(|_| restore_current) {
        if let Err(track) = player.start(path, previous.position_ms, previous.is_playing, state) {
            return Exit::RetryShared {
                config: player.config,
                track,
                pending: first,
            };
        }
    }
    let mut pending = first;
    loop {
        let command = match pending.take() {
            Some(command) => Some(command),
            None if player.playing => match receiver.recv_timeout(Duration::from_millis(80)) {
                Ok(command) => Some(command),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Exit::Shutdown,
            },
            None => match receiver.recv() {
                Ok(command) => Some(command),
                Err(_) => return Exit::Shutdown,
            },
        };
        if let Some(command) = command {
            let command = command.begin_tracked(state);
            if command.is_stale_seek(player.path.as_deref()) {
                continue;
            }
            let advancing = matches!(&command, AudioCommand::Advance(_));
            let result = match command {
                AudioCommand::Shutdown => return Exit::Shutdown,
                AudioCommand::SetOutput(config) if !config.unprocessed => {
                    return Exit::SetOutput(config)
                }
                AudioCommand::SetOutput(config) => {
                    let position = player.position();
                    let playing = player.playing;
                    player.config = config;
                    player.output = None;
                    player.next = None;
                    {
                        let mut state = state.lock().unwrap();
                        state.output.revision = state.output.revision.wrapping_add(1);
                    }
                    if let Some(path) = player.path.clone() {
                        player.start(path, position, playing, state)
                    } else {
                        Ok(())
                    }
                }
                AudioCommand::DefaultOutputChanged if player.config.device_id.is_empty() => {
                    pending = Some(AudioCommand::SetOutput(player.config.clone()));
                    Ok(())
                }
                AudioCommand::Play(path)
                | AudioCommand::PlayCrossfade(path, _)
                | AudioCommand::Advance(path) => {
                    let result = player.start(path, 0, true, state);
                    if advancing && result.is_ok() {
                        if let Some(callback) = callback {
                            callback("track-transitioned", 0);
                        }
                    }
                    result
                }
                AudioCommand::LoadPaused(path, position) => {
                    player.start(path, position.as_millis() as u64, false, state)
                }
                AudioCommand::Pause => {
                    player.position_ms = player.position();
                    player.started = None;
                    player.playing = false;
                    if let Some(output) = &player.output {
                        output.set_active(false);
                    }
                    let mut state = state.lock().unwrap();
                    state.position_ms = player.position_ms;
                    state.is_playing = false;
                    Ok(())
                }
                AudioCommand::Resume
                | AudioCommand::Seek(_)
                | AudioCommand::SeekTrack { .. }
                | AudioCommand::ClearQueued => {
                    let position = match command {
                        AudioCommand::Seek(value) => value.as_millis() as u64,
                        AudioCommand::SeekTrack { position, .. } => position.as_millis() as u64,
                        _ => player.position(),
                    };
                    let playing = matches!(command, AudioCommand::Resume) || player.playing;
                    let next = if matches!(command, AudioCommand::Resume) {
                        player.next.as_ref().map(|next| next.path.clone())
                    } else {
                        None
                    };
                    let result = if let Some(path) = player.path.clone() {
                        player.start(path, position, playing, state)
                    } else {
                        Ok(())
                    };
                    if result.is_ok() {
                        if let Some(path) = next {
                            player.queue(path);
                        }
                    }
                    result
                }
                AudioCommand::QueueNext(path) => {
                    player.queue(path);
                    Ok(())
                }
                AudioCommand::Stop => {
                    player.output = None;
                    player.source = None;
                    player.events = None;
                    player.path = None;
                    player.next = None;
                    player.playing = false;
                    player.started = None;
                    player.position_ms = 0;
                    let mut state = state.lock().unwrap();
                    state.current_path = None;
                    state.advance_track_generation();
                    state.position_ms = 0;
                    state.duration_ms = 0;
                    state.is_playing = false;
                    state.output.sample_rate = 0;
                    state.output.notice =
                        "Unprocessed output stopped; the device has been released.".into();
                    Ok(())
                }
                AudioCommand::SetReplayGain(enabled) => {
                    replaygain.store(enabled, Ordering::Relaxed);
                    Ok(())
                }
                AudioCommand::SetEqEnabled(enabled) => {
                    *eq_enabled = enabled;
                    Ok(())
                }
                AudioCommand::SetEqGains(gains) => {
                    *eq_gains = gains;
                    Ok(())
                }
                // Volume preferences remain owned by the processed path. This
                // path never silently scales or clips integer PCM.
                AudioCommand::SetVolume(value) => {
                    if value.is_finite() {
                        *processed_volume = value.clamp(0.0, 1.0);
                    }
                    state.lock().unwrap().volume = 1.0;
                    Ok(())
                }
                _ => Ok(()),
            };
            if let Err(track) = result {
                return Exit::RetryShared {
                    config: player.config,
                    track,
                    pending: None,
                };
            }
        }
        if let Some(events) = &player.events {
            while let Ok(start) = events.try_recv() {
                if player
                    .source
                    .as_ref()
                    .is_none_or(|source| source.generation() != start.generation)
                {
                    continue;
                }
                player.path = Some(start.path.clone());
                player.next = None;
                player.position_ms = 0;
                player.started = player.playing.then(Instant::now);
                let mut state = state.lock().unwrap();
                state.current_path = Some(start.path);
                state.advance_track_generation();
                state.duration_ms = start.duration_ms;
                state.position_ms = 0;
                drop(state);
                if let Some(callback) = callback {
                    callback("track-transitioned", start.duration_ms);
                }
            }
        }
        if let Some(error) = player
            .output
            .as_ref()
            .and_then(IntegerOutput::take_error)
            .or_else(|| {
                player
                    .source
                    .as_ref()
                    .and_then(|source| source.take_error())
            })
        {
            if let Some(path) = player.path.clone() {
                let position_ms = player.position();
                return Exit::RetryShared {
                    config: player.config,
                    track: SharedTrack {
                        path,
                        position_ms,
                        playing: player.playing,
                        error,
                    },
                    pending: None,
                };
            }
        }
        if player.playing {
            let ended = player.source.as_ref().is_some_and(|source| source.ended());
            if let Some(output) = &player.output {
                output.set_draining(ended);
            }
            state.lock().unwrap().position_ms = player.position();
            if let Some(callback) = callback {
                callback("playback-progress", player.position());
            }
            if ended
                && !player
                    .output
                    .as_ref()
                    .is_some_and(IntegerOutput::has_pending)
            {
                player.position_ms = player.position();
                player.started = None;
                player.playing = false;
                if let Some(output) = &player.output {
                    output.set_active(false);
                }
                if let Some(next) = player.next.as_ref() {
                    pending = Some(AudioCommand::Advance(next.path.clone()));
                } else {
                    state.lock().unwrap().finish_track();
                    if let Some(callback) = callback {
                        callback("playback-ended", 0);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_integer_source_hands_the_request_to_shared() {
        let (tx, rx) = mpsc::channel();
        let path = String::new();
        tx.send(AudioCommand::LoadPaused(
            path.clone(),
            Duration::from_millis(300),
        ))
        .unwrap();
        tx.send(AudioCommand::Shutdown).unwrap();
        let state = Arc::new(Mutex::new(PlaybackState::default()));
        let exit = run::<fn(&str, u64)>(
            &rx,
            &state,
            None,
            OutputConfig::default(),
            None,
            true,
            &Arc::new(AtomicBool::new(false)),
            &mut false,
            &mut [0.0; 5],
            &mut 1.0,
        );
        let Exit::RetryShared { track, .. } = exit else {
            panic!("integer source failure did not return a Shared retry");
        };
        assert_eq!(track.path, path);
        assert_eq!(track.position_ms, 300);
        assert!(!track.playing);
        assert_eq!(state.lock().unwrap().error_revision, 0);
        assert!(matches!(rx.try_recv(), Ok(AudioCommand::Shutdown)));
    }
}
