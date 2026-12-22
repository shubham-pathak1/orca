use super::*;
use rodio::buffer::SamplesBuffer;

fn worker() -> PlaybackWorker<fn(&str, u64)> {
    let (tx, rx) = mpsc::channel();
    PlaybackWorker::new(
        Arc::new(Mutex::new(PlaybackState::default())),
        tx,
        VisualizerData::default().peaks,
        Arc::new(AtomicBool::new(false)),
        rx,
        None,
        None,
    )
}

fn command(cmd: AudioCommand, clear_queued_on_seek: bool) -> PreparedCommand {
    PreparedCommand {
        cmd,
        queued_transition: false,
        force_default: false,
        start_position: Duration::ZERO,
        buffered: true,
        clear_queued_on_seek,
    }
}

fn missing_path() -> String {
    std::env::temp_dir()
        .join(format!(
            "orca-missing-{}-{}.wav",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
        .to_string_lossy()
        .into_owned()
}

#[test]
fn gapless_metadata_after_pause_keeps_playback_paused() {
    let mut worker = worker();
    worker.playing = true;
    worker.track_started_at = Some(Instant::now());
    let path = missing_path();
    worker.handle(command(AudioCommand::Pause, false));
    worker.handle(command(
        AudioCommand::UpdateMetadata(path.clone(), 1000, 0),
        false,
    ));
    let state = worker.thread_state.lock().unwrap();
    assert_eq!(state.current_path.as_deref(), Some(path.as_str()));
    assert!(!state.is_playing);
    assert!(!worker.playing);
    assert!(worker.track_started_at.is_none());
}

#[test]
fn failed_buffered_seek_keeps_the_current_source() {
    let mut worker = worker();
    let (mixer, _samples) = rodio::mixer::mixer(2, 48000);
    worker.mixer = mixer;
    worker.output_format = OutputFormat {
        channels: 2,
        rate: 48000,
    };
    worker.primary = Sink::connect_new(&worker.mixer, worker.output_format);
    worker
        .primary
        .append(Box::new(SamplesBuffer::new(2, 48000, vec![0.5; 96])))
        .unwrap();
    worker.current_path = Some(missing_path());
    worker.playing = true;
    worker.thread_state.lock().unwrap().is_playing = true;
    worker.handle(command(AudioCommand::Seek(Duration::from_secs(1)), false));
    assert!(!worker.primary.empty());
    assert!(worker.playing);
    assert_eq!(worker.source_generation, 0);
    worker.poll();
    let state = worker.thread_state.lock().unwrap();
    assert!(state.is_playing);
    assert!(state.error.starts_with("playback:seek:"));
    assert_eq!(state.ended, 0);
}

#[test]
fn failed_queue_rebuild_pauses_without_emitting_a_natural_end() {
    let mut worker = worker();
    worker.current_path = Some(missing_path());
    worker.processed_next = Some(("old-next.wav".into(), 0));
    worker.playing = true;
    worker.thread_state.lock().unwrap().is_playing = true;
    worker.handle(command(AudioCommand::ClearQueued, false));
    worker.poll();
    assert!(worker.processed_next.is_none());
    assert!(!worker.playing);
    let state = worker.thread_state.lock().unwrap();
    assert!(!state.is_playing);
    assert_eq!(state.ended, 0);
    assert!(state.error.starts_with("playback:queue:"));
}
