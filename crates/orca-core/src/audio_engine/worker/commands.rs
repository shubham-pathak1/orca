//! Apply prepared playback commands to the worker-owned sinks and session.
use super::*;

impl<F: Fn(&str, u64)> PlaybackWorker<F> {
    /// Prepare the replacement before touching the live sink or endpoint.
    fn replace_current_track(&mut self, position: Duration) -> Result<u64, String> {
        let path = self.current_path.as_deref().ok_or("No current track")?;
        let (duration, source) = create_track_source(
            path,
            position,
            &self.equalizer,
            &self.replaygain,
            &self.thread_vis,
            None,
        )?;
        let replacement = Sink::connect_new(&self.mixer, self.output_format);
        replacement.pause();
        replacement.set_volume(self.global_volume);
        replacement.append(source)?;
        self.discard_current_sink(replacement);
        Ok(duration)
    }

    fn discard_current_sink(&mut self, replacement: Sink) {
        self.source_generation = self.source_generation.wrapping_add(1);
        self.deferred_next = None;
        self.processed_next = None;
        if let Some(output) = &self.output {
            output.discard_pending();
        }
        self.primary.stop();
        self.primary = replacement;
    }

    /// The frontend has already discarded its queue plan. If its audio is
    /// still attached and rebuilding failed, pause instead of playing it.
    fn discard_failed_queue_edit(&mut self) {
        self.deferred_next = None;
        if self
            .processed_next
            .as_ref()
            .is_some_and(|(_, generation)| *generation == self.source_generation)
        {
            if let Some(start) = self.track_started_at.take() {
                self.position_base_ms = self
                    .position_base_ms
                    .saturating_add(start.elapsed().as_millis() as u64);
            }
            let replacement = Sink::connect_new(&self.mixer, self.output_format);
            self.discard_current_sink(replacement);
            self.playing = false;
            let mut state = self.thread_state.lock().unwrap();
            if state.duration_ms > 0 {
                self.position_base_ms = self.position_base_ms.min(state.duration_ms);
            }
            state.position_ms = self.position_base_ms;
            state.is_playing = false;
        }
    }

    pub(super) fn handle(&mut self, prepared: PreparedCommand) -> CommandOutcome {
        let PreparedCommand {
            cmd,
            queued_transition,
            force_default,
            start_position,
            buffered,
            clear_queued_on_seek,
        } = prepared;
        match cmd {
            AudioCommand::TrackedPlay { .. } => {
                unreachable!("tracked play normalized above")
            }
            AudioCommand::PlayQueued(_, _) => {
                unreachable!("queued starts are normalized above")
            }
            AudioCommand::Advance(_) => {
                unreachable!("automatic starts are normalized above")
            }
            AudioCommand::Toggle => unreachable!("toggle normalized above"),
            AudioCommand::DefaultOutputChanged => {} // Normalized above.
            AudioCommand::Shutdown => return CommandOutcome::Shutdown,
            AudioCommand::SetOutput(config) => return self.switch_output(config, force_default),

            AudioCommand::Play(path) => {
                self.thread_state.lock().unwrap().error.clear();
                if self.output.is_none() {
                    return CommandOutcome::Skip;
                }
                self.source_generation = self.source_generation.wrapping_add(1);
                self.primary.stop();
                self.secondary.stop();
                self.fading_out_sink = None;
                self.fade_start = None;

                match load_track_into_sink(
                    &self.primary,
                    &path,
                    start_position,
                    &self.equalizer,
                    &self.replaygain,
                    &self.thread_vis,
                ) {
                    Ok(d) => {
                        self.primary.set_volume(self.global_volume);
                        self.primary.play();
                        self.playing = true;
                        self.position_base_ms = start_position.as_millis() as u64;
                        self.track_started_at = Some(Instant::now());
                        self.current_path = Some(path.clone());

                        if let Ok(mut s) = self.thread_state.lock() {
                            s.current_path = Some(path);
                            s.advance_track_generation();
                            s.is_playing = true;
                            s.position_ms = self.position_base_ms;
                            s.duration_ms = d;
                        }
                        if queued_transition {
                            if let Some(ref cb) = self.event_callback {
                                cb("track-transitioned", d);
                            }
                        }
                    }
                    Err(e) => {
                        self.playing = false;
                        self.track_started_at = None;
                        report_playback_error(&self.thread_state, "play", &e.to_string(), true);
                    }
                }
            }
            AudioCommand::LoadPaused(path, start_position) => {
                self.thread_state.lock().unwrap().error.clear();
                if self.output.is_none() {
                    return CommandOutcome::Skip;
                }
                self.source_generation = self.source_generation.wrapping_add(1);
                self.primary.stop();
                self.secondary.stop();
                self.fading_out_sink = None;
                self.fade_start = None;

                match load_track_into_sink(
                    &self.primary,
                    &path,
                    start_position,
                    &self.equalizer,
                    &self.replaygain,
                    &self.thread_vis,
                ) {
                    Ok(d) => {
                        self.primary.set_volume(self.global_volume);
                        self.primary.pause();
                        self.playing = false;
                        self.position_base_ms = start_position.as_millis() as u64;
                        self.track_started_at = None;
                        self.current_path = Some(path.clone());

                        if let Ok(mut s) = self.thread_state.lock() {
                            s.current_path = Some(path);
                            s.advance_track_generation();
                            s.is_playing = false;
                            s.position_ms = self.position_base_ms;
                            s.duration_ms = d;
                        }
                    }
                    Err(e) => {
                        self.playing = false;
                        self.track_started_at = None;
                        report_playback_error(&self.thread_state, "restore", &e.to_string(), true);
                    }
                }
            }
            AudioCommand::PlayCrossfade(path, cross_dur) => {
                if self.output.is_none() {
                    return CommandOutcome::Skip;
                }
                self.source_generation = self.source_generation.wrapping_add(1);
                if !self.playing || self.primary.empty() {
                    let _ = self.thread_tx.send(AudioCommand::Play(path));
                } else {
                    match load_track_into_sink(
                        &self.secondary,
                        &path,
                        Duration::from_millis(0),
                        &self.equalizer,
                        &self.replaygain,
                        &self.thread_vis,
                    ) {
                        Ok(d) => {
                            std::mem::swap(&mut self.primary, &mut self.secondary);
                            self.fading_out_sink = Some(std::mem::replace(
                                &mut self.secondary,
                                Sink::connect_new(&self.mixer, self.output_format),
                            ));

                            self.primary.set_volume(0.0);
                            self.primary.play();

                            self.fade_start = Some(Instant::now());
                            self.fade_duration = cross_dur;

                            self.playing = true;
                            self.position_base_ms = 0;
                            self.track_started_at = Some(Instant::now());
                            self.current_path = Some(path.clone());

                            if let Ok(mut s) = self.thread_state.lock() {
                                s.current_path = Some(path);
                                s.advance_track_generation();
                                s.is_playing = true;
                                s.position_ms = 0;
                                s.duration_ms = d;
                            }
                        }
                        Err(e) => {
                            self.playing = false;
                            self.track_started_at = None;
                            report_playback_error(&self.thread_state, "play", &e.to_string(), true);
                        }
                    }
                }
            }
            AudioCommand::Pause => {
                if self.playing {
                    if let Some(started_at) = self.track_started_at.take() {
                        self.position_base_ms = self
                            .position_base_ms
                            .saturating_add(started_at.elapsed().as_millis() as u64);
                    }
                }
                self.primary.pause();
                self.playing = false;
                if let Ok(mut s) = self.thread_state.lock() {
                    s.position_ms = self.position_base_ms;
                    s.is_playing = false;
                }
            }
            AudioCommand::Resume => {
                if self.playing || self.current_path.is_none() {
                    return CommandOutcome::Skip;
                }
                if self.output.is_none() {
                    return CommandOutcome::Skip;
                }
                if buffered || self.primary.empty() {
                    let deferred = self.deferred_next.clone();
                    let queued = self
                        .processed_next
                        .as_ref()
                        .filter(|(_, generation)| *generation == self.source_generation)
                        .cloned();
                    // Reset discards the device's outstanding buffer on pause.
                    // Resume from the frozen position, not the producer's
                    // decoded-ahead position, so those samples are not skipped.
                    if let Err(error) =
                        self.replace_current_track(Duration::from_millis(self.position_base_ms))
                    {
                        report_playback_error(&self.thread_state, "resume", &error, false);
                        return CommandOutcome::Skip;
                    }
                    self.deferred_next = deferred;
                    if let Some((next, _)) = queued {
                        match append_queued_track(
                            &self.primary,
                            &next,
                            self.source_generation,
                            &self.thread_tx,
                            &self.equalizer,
                            &self.replaygain,
                            &self.thread_vis,
                        ) {
                            Ok(()) => self.processed_next = Some((next, self.source_generation)),
                            Err(error) => {
                                report_playback_error(&self.thread_state, "queue", &error, false)
                            }
                        }
                    }
                }
                self.primary.play();
                self.playing = true;
                self.track_started_at = Some(Instant::now());
                if let Ok(mut s) = self.thread_state.lock() {
                    s.is_playing = true;
                }
            }
            AudioCommand::Seek(pos) | AudioCommand::SeekTrack { position: pos, .. } => {
                self.thread_state.lock().unwrap().error.clear();
                let duration = self
                    .thread_state
                    .lock()
                    .ok()
                    .map(|state| state.duration_ms)
                    .unwrap_or_default();
                let seek_result = if buffered || clear_queued_on_seek {
                    self.replace_current_track(pos).map(|_| ())
                } else {
                    self.primary
                        .try_seek(pos)
                        .map_err(|e| e.to_string())
                        .or_else(|seek_error| {
                            // Some decoders cannot seek in place. Rebuild only for those.
                            self.replace_current_track(pos)
                                .map(|_| ())
                                .map_err(|_| seek_error)
                        })
                };

                match seek_result {
                    Ok(()) => {
                        self.position_base_ms = pos.as_millis() as u64;
                        self.track_started_at = self.playing.then(Instant::now);
                        if self.playing {
                            self.primary.play();
                        } else {
                            self.primary.pause();
                        }
                        if let Ok(mut s) = self.thread_state.lock() {
                            s.advance_track_generation();
                            s.position_ms = self.position_base_ms;
                            s.duration_ms = duration;
                            s.is_playing = self.playing;
                        }
                    }
                    Err(e) => {
                        if clear_queued_on_seek {
                            self.discard_failed_queue_edit();
                        }
                        report_playback_error(&self.thread_state, "seek", &e.to_string(), false)
                    }
                }
            }
            AudioCommand::SetVolume(vol) => {
                self.global_volume = vol;
                self.primary.set_volume(vol);
                if let Ok(mut s) = self.thread_state.lock() {
                    s.volume = vol;
                }
            }
            AudioCommand::SetReplayGain(enabled) => {
                self.replaygain.store(enabled, Ordering::Relaxed);
            }
            AudioCommand::SetEqualizer(settings) => {
                self.equalizer.set(settings);
            }
            AudioCommand::Stop => {
                self.deferred_next = None;
                self.current_path = None;
                self.position_base_ms = 0;
                if let Some(handle) = self.output.as_ref() {
                    handle.discard_pending();
                }
                self.source_generation = self.source_generation.wrapping_add(1);
                self.primary.stop();
                self.secondary.stop();
                self.fading_out_sink = None;
                self.track_started_at = None;
                self.playing = false;
                if let Ok(mut s) = self.thread_state.lock() {
                    s.current_path = None;
                    s.advance_track_generation();
                    s.position_ms = 0;
                    s.duration_ms = 0;
                    s.is_playing = false;
                }
            }
            AudioCommand::ClearQueued => {
                // Preserve the audio thread's current state, including a Resume
                // that the frontend has not observed yet.
                if self.current_path.is_some() {
                    let position = self.position_base_ms.saturating_add(
                        self.track_started_at
                            .map(|start| start.elapsed().as_millis() as u64)
                            .unwrap_or(0),
                    );
                    match self.replace_current_track(Duration::from_millis(position)) {
                        Ok(duration) => {
                            self.primary.set_volume(self.global_volume);
                            if self.playing {
                                self.primary.play();
                            } else {
                                self.primary.pause();
                            }
                            self.position_base_ms = position;
                            self.track_started_at = self.playing.then(Instant::now);
                            if let Ok(mut state) = self.thread_state.lock() {
                                state.position_ms = position;
                                state.duration_ms = duration;
                                state.is_playing = self.playing;
                            }
                        }
                        Err(error) => {
                            self.discard_failed_queue_edit();
                            report_playback_error(&self.thread_state, "queue", &error, false);
                        }
                    }
                }
            }
            AudioCommand::QueueNext(path) => {
                if self.deferred_next.as_ref() == Some(&path)
                    || self
                        .processed_next
                        .as_ref()
                        .is_some_and(|(next, generation)| {
                            next == &path && *generation == self.source_generation
                        })
                {
                    return CommandOutcome::Skip;
                }
                self.deferred_next = None;
                self.processed_next = None;
                #[cfg(windows)]
                if self.retry_unprocessed.is_some() {
                    self.deferred_next = Some(path);
                    return CommandOutcome::Skip;
                }
                if self.requested_output.exclusive {
                    match track_sample_rate(&path) {
                        Ok(rate) if self.negotiated_rate != Some(rate) => {
                            self.deferred_next = Some(path);
                            return CommandOutcome::Skip;
                        }
                        Ok(_) => (),
                        Err(error) => {
                            report_playback_error(&self.thread_state, "queue", &error, false);
                            return CommandOutcome::Skip;
                        }
                    }
                }
                self.thread_state.lock().unwrap().error.clear();
                match append_queued_track(
                    &self.primary,
                    &path,
                    self.source_generation,
                    &self.thread_tx,
                    &self.equalizer,
                    &self.replaygain,
                    &self.thread_vis,
                ) {
                    Ok(()) => self.processed_next = Some((path, self.source_generation)),
                    Err(error) => report_playback_error(&self.thread_state, "queue", &error, false),
                }
            }
            AudioCommand::UpdateMetadata(path, d, generation) => {
                if generation != self.source_generation {
                    return CommandOutcome::Skip;
                }
                if self
                    .processed_next
                    .as_ref()
                    .is_some_and(|(next, _)| next == &path)
                {
                    self.processed_next = None;
                }
                self.current_path = Some(path.clone());
                self.position_base_ms = 0;
                self.track_started_at = self.playing.then(Instant::now);
                let rate = track_sample_rate(&path).unwrap_or_default();
                if let Ok(mut s) = self.thread_state.lock() {
                    s.output.source_sample_rate = rate;
                    s.current_path = Some(path.clone());
                    s.advance_track_generation();
                    s.duration_ms = d;
                    s.position_ms = 0;
                    s.is_playing = self.playing;
                }
                if let Some(ref cb) = self.event_callback {
                    cb("track-transitioned", 0);
                }
            }
        }
        CommandOutcome::Poll
    }
}
