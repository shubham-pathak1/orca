use super::equalizer::EqControl;
use super::output_source::{OutputFormat, PlaybackSink as Sink};
use super::sources::{create_track_source, load_track_into_sink, track_sample_rate};
use super::{report_playback_error, AudioCommand, PlaybackState, VisualizerData};
use crate::audio_output::{OutputConfig, OutputHandle};
#[cfg(windows)]
use log::error;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
mod commands;
mod routing;

const PLAYBACK_POLL_INTERVAL_MS: u64 = 80;

struct PlaybackWorker<F> {
    thread_state: Arc<Mutex<PlaybackState>>,
    thread_tx: mpsc::Sender<AudioCommand>,
    thread_vis: Arc<Mutex<std::collections::VecDeque<f32>>>,
    replaygain: Arc<AtomicBool>,
    rx: mpsc::Receiver<AudioCommand>,
    event_callback: Option<F>,
    fading_out_sink: Option<Sink>,
    secondary: Sink,
    primary: Sink,
    mixer: rodio::mixer::Mixer,
    output: Option<OutputHandle>,
    output_format: OutputFormat,
    current_path: Option<String>,
    source_generation: u64,
    position_base_ms: u64,
    track_started_at: Option<Instant>,
    fade_start: Option<Instant>,
    fade_duration: Duration,
    playing: bool,
    equalizer: Arc<EqControl>,
    global_volume: f32,
    requested_output: OutputConfig,
    pending_command: Option<AudioCommand>,
    recovery_notice: Option<String>,
    negotiated_rate: Option<u32>,
    deferred_next: Option<String>,
    processed_next: Option<(String, u64)>,
    #[cfg(windows)]
    retry_unprocessed: Option<OutputConfig>,
    #[cfg(windows)]
    shared_track_start: Option<(u64, Option<AudioCommand>)>,
}

enum CommandOutcome {
    Poll,
    Skip,
    Shutdown,
}

struct PreparedCommand {
    cmd: AudioCommand,
    queued_transition: bool,
    force_default: bool,
    start_position: Duration,
    buffered: bool,
    clear_queued_on_seek: bool,
}

enum Preparation {
    Ready(PreparedCommand),
    Skip,
    #[cfg(windows)]
    Shutdown,
}

fn open_output(
    config: &OutputConfig,
    rate: Option<u32>,
) -> Result<(OutputHandle, crate::audio_output::OutputStatus), String> {
    let (handle, mut status) = match OutputHandle::open_for_rate(config, rate) {
        Ok(result) => Ok(result),
        Err(error) => OutputHandle::open(&OutputConfig::default())
            .map(|(handle, mut status)| {
                status.error = format!(
                    "Requested output unavailable: {error}. Using system default shared output."
                );
                (handle, status)
            })
            .map_err(|fallback| format!("{error}. Shared fallback also failed: {fallback}")),
    }?;
    status.source_sample_rate = rate.unwrap_or_default();
    Ok((handle, status))
}

fn append_queued_track(
    sink: &Sink,
    path: &str,
    generation: u64,
    sender: &mpsc::Sender<AudioCommand>,
    equalizer: &Arc<EqControl>,
    replaygain: &Arc<AtomicBool>,
    visualizer: &Arc<Mutex<std::collections::VecDeque<f32>>>,
) -> Result<(), String> {
    let sender = sender.clone();
    let next = path.to_owned();
    let on_start = Box::new(move |duration| {
        let _ = sender.send(AudioCommand::UpdateMetadata(next, duration, generation));
    });
    let (_, source) = create_track_source(
        path,
        Duration::ZERO,
        equalizer,
        replaygain,
        visualizer,
        Some(on_start),
    )?;
    sink.append(source)
}

pub fn spawn_audio_thread<F>(
    event_callback: Option<F>,
) -> (
    mpsc::Sender<AudioCommand>,
    Arc<Mutex<PlaybackState>>,
    VisualizerData,
)
where
    F: for<'a> Fn(&'a str, u64) + Send + 'static,
{
    let (tx, state, visualizer, _handle) = spawn_audio_thread_managed(event_callback);
    (tx, state, visualizer)
}

/// Native hosts retain the handle and send `Shutdown` before joining it.
pub fn spawn_audio_thread_managed<F>(
    event_callback: Option<F>,
) -> (
    mpsc::Sender<AudioCommand>,
    Arc<Mutex<PlaybackState>>,
    VisualizerData,
    thread::JoinHandle<()>,
)
where
    F: for<'a> Fn(&'a str, u64) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<AudioCommand>();
    let state = Arc::new(Mutex::new(PlaybackState::default()));
    let visualizer = VisualizerData::default();
    let thread_vis = Arc::clone(&visualizer.peaks);
    let replaygain = Arc::new(AtomicBool::new(false));
    let thread_state = Arc::clone(&state);
    let thread_tx = tx.clone();

    let handle = thread::spawn(move || {
        #[cfg(target_os = "windows")]
        let _default_notifications = {
            let notify_tx = thread_tx.clone();
            crate::audio_output::DefaultOutputNotifications::start(move || {
                let _ = notify_tx.send(AudioCommand::DefaultOutputChanged);
            })
            .map_err(|error| error!("Default output notifications unavailable: {error}"))
            .ok()
        };
        let initial = OutputHandle::open(&OutputConfig::default());
        let output = match initial {
            Ok((handle, status)) => {
                thread_state.lock().unwrap().output = status;
                Some(handle)
            }
            Err(error) => {
                thread_state.lock().unwrap().output.error = error;
                None
            }
        };
        let mixer = output
            .as_ref()
            .map(|handle| handle.mixer().clone())
            .unwrap_or_else(|| rodio::mixer::mixer(2, 48000).0);
        let output_format = {
            let state = thread_state.lock().unwrap();
            OutputFormat {
                channels: state.output.channels.max(1),
                rate: if state.output.sample_rate == 0 {
                    48000
                } else {
                    state.output.sample_rate
                },
            }
        };
        let primary = Sink::connect_new(&mixer, output_format);
        let secondary = Sink::connect_new(&mixer, output_format);

        let current_path: Option<String> = None;
        let source_generation = 0u64;
        let position_base_ms: u64 = 0;
        let track_started_at: Option<Instant> = None;

        let fading_out_sink: Option<Sink> = None;
        let fade_start: Option<Instant> = None;
        let fade_duration: Duration = Duration::from_secs(0);

        let playing = false;
        let equalizer = Arc::new(EqControl::default());
        let global_volume = 1.0f32;
        let requested_output = OutputConfig::default();
        let pending_command = None;
        let recovery_notice: Option<String> = None;
        let negotiated_rate = None;
        let deferred_next: Option<String> = None;
        let processed_next: Option<(String, u64)> = None;
        #[cfg(windows)]
        let retry_unprocessed: Option<OutputConfig> = None;
        #[cfg(windows)]
        let shared_track_start = None;

        let worker = PlaybackWorker {
            thread_state,
            thread_tx,
            thread_vis,
            replaygain,
            rx,
            event_callback,
            output,
            mixer,
            output_format,
            primary,
            secondary,
            current_path,
            source_generation,
            position_base_ms,
            track_started_at,
            fading_out_sink,
            fade_start,
            fade_duration,
            playing,
            equalizer,
            global_volume,
            requested_output,
            pending_command,
            recovery_notice,
            negotiated_rate,
            deferred_next,
            processed_next,
            #[cfg(windows)]
            retry_unprocessed,
            #[cfg(windows)]
            shared_track_start,
        };
        worker.run();
    });

    (tx, state, visualizer, handle)
}

impl<F: Fn(&str, u64)> PlaybackWorker<F> {
    fn run(mut self) {
        loop {
            let msg = if self.pending_command.is_some() {
                self.pending_command.take()
            } else if self.playing {
                self.rx
                    .recv_timeout(Duration::from_millis(PLAYBACK_POLL_INTERVAL_MS))
                    .ok()
            } else {
                self.rx.recv().ok()
            };
            if let Some(cmd) = msg {
                match self.prepare(cmd) {
                    Preparation::Ready(command) => match self.handle(command) {
                        CommandOutcome::Poll => {}
                        CommandOutcome::Skip => continue,
                        CommandOutcome::Shutdown => break,
                    },
                    Preparation::Skip => continue,
                    #[cfg(windows)]
                    Preparation::Shutdown => break,
                }
            }
            self.poll();
        }
    }

    fn poll(&mut self) {
        if let Some(handle) = self.output.as_ref() {
            handle.set_draining(self.playing && self.primary.empty());
            handle.set_active(self.playing);
            if let Some(error) = handle.take_error() {
                self.recovery_notice = Some(error.clone());
                {
                    let mut state = self.thread_state.lock().unwrap();
                    state.output.error = error.clone();
                    state.error = format!("output:{error}");
                    state.error_revision = state.error_revision.wrapping_add(1);
                    state.error_request_id = state.active_request_id;
                }
                let _ = self
                    .thread_tx
                    .send(AudioCommand::SetOutput(OutputConfig::default()));
                // Force recovery even when the failed endpoint was already default.
                drop(self.output.take());
            }
        }

        if let (Some(start), Some(old_sink)) = (self.fade_start, self.fading_out_sink.as_ref()) {
            let elapsed: Duration = start.elapsed();
            if elapsed >= self.fade_duration {
                old_sink.stop();
                self.fading_out_sink = None;
                self.fade_start = None;
                self.primary.set_volume(self.global_volume);
            } else {
                let progress = elapsed.as_secs_f32() / self.fade_duration.as_secs_f32();
                old_sink.set_volume(self.global_volume * (1.0 - progress));
                self.primary.set_volume(self.global_volume * progress);
            }
        }

        if self.playing && !self.primary.empty() {
            let pos_ms = self
                .track_started_at
                .map(|started_at| {
                    self.position_base_ms
                        .saturating_add(started_at.elapsed().as_millis() as u64)
                })
                .unwrap_or(self.position_base_ms);
            if let Ok(mut s) = self.thread_state.lock() {
                s.position_ms = pos_ms;
            }
            if let Some(ref cb) = self.event_callback {
                cb("playback-progress", pos_ms);
            }
        }

        if self.playing
            && self.primary.empty()
            && self.fading_out_sink.is_none()
            && !self.output.as_ref().is_some_and(OutputHandle::has_pending)
        {
            if let Some(path) = self.deferred_next.take() {
                self.playing = false;
                self.track_started_at = None;
                let _ = self
                    .thread_tx
                    .send(AudioCommand::PlayQueued(path, self.source_generation));
                return;
            }
            self.playing = false;
            self.track_started_at = None;
            if let Ok(mut s) = self.thread_state.lock() {
                s.finish_track();
            }
            if let Some(ref cb) = self.event_callback {
                cb("playback-ended", 0);
            }
        }
    }
}
