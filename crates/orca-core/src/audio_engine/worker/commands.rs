//! Apply prepared playback commands to the worker-owned sinks and session.
use super::*;

impl<F: Fn(&str, u64)> PlaybackWorker<F> {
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
                if buffered {
                    let Some(path) = self.current_path.as_deref() else {
                        return CommandOutcome::Skip;
                    };
                    let queued = self
                        .processed_next
                        .take()
                        .filter(|(_, generation)| *generation == self.source_generation);
                    self.output.as_ref().unwrap().discard_pending();
                    self.source_generation = self.source_generation.wrapping_add(1);
                    self.primary.stop();
                    self.primary = Sink::connect_new(&self.mixer, self.output_format);
                    self.primary.set_volume(self.global_volume);
                    // Reset discards the device's outstanding buffer on pause.
                    // Resume from the frozen position, not the producer's
                    // decoded-ahead position, so those samples are not skipped.
                    if let Err(error) = load_track_into_sink(
                        &self.primary,
                        path,
                        Duration::from_millis(self.position_base_ms),
                        &self.equalizer,
                        &self.replaygain,
                        &self.thread_vis,
                    ) {
                        report_playback_error(&self.thread_state, "resume", &error, false);
                        return CommandOutcome::Skip;
                    }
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
                    self.current_path
                        .as_deref()
                        .ok_or_else(|| "No current track".to_string())
                        .and_then(|path| {
                            load_track_into_sink(
                                &self.primary,
                                path,
                                pos,
                                &self.equalizer,
                                &self.replaygain,
                                &self.thread_vis,
                            )
                            .map(|_| ())
                        })
                } else {
                    self.primary
                        .try_seek(pos)
                        .map_err(|e| e.to_string())
                        .or_else(|seek_error| {
                            let Some(path) = self.current_path.as_deref() else {
                                return Err(seek_error);
                            };

                            // Some decoders cannot seek in place. Rebuild only for those.
                            load_track_into_sink(
                                &self.primary,
                                path,
                                pos,
                                &self.equalizer,
                                &self.replaygain,
                                &self.thread_vis,
                            )
                            .map(|_| ())
                            .map_err(|_| seek_error)
                        })
                };

                match seek_result {
                    Ok(()) => {
                        if clear_queued_on_seek && !buffered {
                            // A queued source may have sent a start event while
                            // the sink was being rebuilt for this seek.
                            self.source_generation = self.source_generation.wrapping_add(1);
                        }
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
                self.source_generation = self.source_generation.wrapping_add(1);
                if let Some(path) = self.current_path.as_deref() {
                    let position = self.position_base_ms.saturating_add(
                        self.track_started_at
                            .map(|start| start.elapsed().as_millis() as u64)
                            .unwrap_or(0),
                    );
                    match load_track_into_sink(
                        &self.primary,
                        path,
                        Duration::from_millis(position),
                        &self.equalizer,
                        &self.replaygain,
                        &self.thread_vis,
                    ) {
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
                        Err(error) => report_playback_error(
                            &self.thread_state,
                            "queue",
                            &error.to_string(),
                            false,
                        ),
                    }
                }
            }
            AudioCommand::QueueNext(path) => {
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
                self.track_started_at = Some(Instant::now());
                let rate = track_sample_rate(&path).unwrap_or_default();
                if let Ok(mut s) = self.thread_state.lock() {
                    s.output.source_sample_rate = rate;
                    s.current_path = Some(path.clone());
                    s.advance_track_generation();
                    s.duration_ms = d;
                    s.position_ms = 0;
                    s.is_playing = true;
                }
                if let Some(ref cb) = self.event_callback {
                    cb("track-transitioned", 0);
                }
            }
        }
        CommandOutcome::Poll
    }
}
