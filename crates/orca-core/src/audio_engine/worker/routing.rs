//! Normalize commands and negotiate output before changing playback sources.
use super::*;

impl<F: Fn(&str, u64)> PlaybackWorker<F> {
    pub(super) fn prepare(&mut self, mut cmd: AudioCommand) -> Preparation {
        cmd = cmd
            .begin_tracked(&self.thread_state)
            .resolve_toggle(self.playing);
        let queued_transition = matches!(
            &cmd,
            AudioCommand::PlayQueued(_, _) | AudioCommand::Advance(_)
        );
        if let AudioCommand::PlayQueued(path, generation) = cmd {
            if generation != self.source_generation {
                return Preparation::Skip;
            }
            cmd = AudioCommand::Advance(path);
        }
        // Collapse only consecutive output requests. Playback/seek/shutdown
        // retain their order and are never discarded during rapid changes.
        if matches!(cmd, AudioCommand::SetOutput(_)) {
            while let Ok(next) = self.rx.try_recv() {
                if matches!(next, AudioCommand::SetOutput(_)) {
                    cmd = next;
                } else {
                    self.pending_command = Some(next);
                    break;
                }
            }
        }
        let force_default = matches!(&cmd, AudioCommand::DefaultOutputChanged);
        if force_default && !self.requested_output.device_id.is_empty() {
            return Preparation::Skip;
        }
        let mut cmd = if force_default {
            AudioCommand::SetOutput(self.requested_output.clone())
        } else {
            cmd
        };
        if cmd.is_stale_seek(self.current_path.as_deref()) {
            return Preparation::Skip;
        }
        #[cfg(windows)]
        {
            let integer_mode = match &cmd {
                AudioCommand::SetOutput(config) if config.unprocessed => {
                    Some((config.clone(), true))
                }
                AudioCommand::Play(_) | AudioCommand::Advance(_)
                    if self.shared_track_start.is_none() =>
                {
                    self.retry_unprocessed.take().map(|config| (config, false))
                }
                _ => None,
            };
            if let Some((config, restore_current)) = integer_mode {
                self.primary.stop();
                self.secondary.stop();
                self.fading_out_sink = None;
                self.fade_start = None;
                self.deferred_next = None;
                self.processed_next = None;
                self.source_generation = self.source_generation.wrapping_add(1);
                drop(self.output.take());
                let first = if restore_current {
                    self.pending_command.take()
                } else {
                    Some(cmd)
                };
                let next = super::super::integer_playback::run(
                    &self.rx,
                    &self.thread_state,
                    self.event_callback.as_ref(),
                    config,
                    first,
                    restore_current,
                    &self.replaygain,
                    &self.equalizer,
                    &mut self.global_volume,
                );
                let mut state = self.thread_state.lock().unwrap();
                self.current_path = state.current_path.clone();
                self.position_base_ms = state.position_ms;
                self.playing = state.is_playing;
                state.volume = self.global_volume;
                self.track_started_at = self.playing.then(Instant::now);
                drop(state);
                match next {
                    super::super::integer_playback::Exit::Shutdown => return Preparation::Shutdown,
                    super::super::integer_playback::Exit::SetOutput(config) => {
                        self.pending_command = Some(AudioCommand::SetOutput(config));
                        return Preparation::Skip;
                    }
                    super::super::integer_playback::Exit::RetryShared {
                        config,
                        track,
                        pending,
                    } => {
                        log::warn!(
                            "Unprocessed playback failed, trying Shared output: {}",
                            track.error
                        );
                        self.requested_output = OutputConfig {
                            device_id: config.device_id.clone(),
                            ..OutputConfig::default()
                        };
                        {
                            let mut state = self.thread_state.lock().unwrap();
                            state.output.switching = true;
                            state.is_playing = false;
                        }
                        self.playing = false;
                        self.track_started_at = None;
                        match open_output(&self.requested_output, None) {
                            Ok((handle, mut status)) => {
                                let mut state = self.thread_state.lock().unwrap();
                                // This track still belongs to the existing shuffle plan.
                                status.revision = state.output.revision;
                                status.notice = if status.error.is_empty() {
                                    "Shared output for this track because Unprocessed output could not play it."
                                } else {
                                    log::warn!("{}", status.error);
                                    status.error.clear();
                                    "System default Shared output for this track because the selected device could not play it."
                                }.into();
                                self.mixer = handle.mixer().clone();
                                self.output_format = OutputFormat {
                                    channels: status.channels,
                                    rate: status.sample_rate,
                                };
                                self.primary = Sink::connect_new(&self.mixer, self.output_format);
                                self.secondary = Sink::connect_new(&self.mixer, self.output_format);
                                self.output = Some(handle);
                                self.negotiated_rate = None;
                                state.output = status;
                                self.retry_unprocessed = Some(config);
                                self.shared_track_start = Some((track.position_ms, pending));
                                self.pending_command = Some(if track.playing {
                                    AudioCommand::PlayQueued(track.path, self.source_generation)
                                } else {
                                    AudioCommand::LoadPaused(
                                        track.path,
                                        Duration::from_millis(track.position_ms),
                                    )
                                });
                            }
                            Err(error) => {
                                let mut state = self.thread_state.lock().unwrap();
                                state.output = crate::audio_output::OutputStatus {
                                    config: self.requested_output.clone(),
                                    revision: state.output.revision,
                                    error: error.clone(),
                                    ..Default::default()
                                };
                                drop(state);
                                report_playback_error(&self.thread_state, "output", &error, true);
                                self.retry_unprocessed = Some(config);
                                self.pending_command = pending;
                            }
                        }
                        return Preparation::Skip;
                    }
                }
            } else if matches!(cmd, AudioCommand::SetOutput(_))
                && !force_default
                && self.recovery_notice.is_none()
                && self.retry_unprocessed.take().is_some()
            {
                self.thread_state.lock().unwrap().output.notice.clear();
            }
        }
        let start_position = Duration::ZERO;
        #[cfg(windows)]
        let start_position =
            self.shared_track_start
                .take()
                .map_or(start_position, |(position, next)| {
                    self.pending_command = next;
                    Duration::from_millis(position)
                });
        if let AudioCommand::Advance(path) = cmd {
            cmd = AudioCommand::Play(path);
        }
        let incoming_path = match &cmd {
            AudioCommand::Play(path)
            | AudioCommand::LoadPaused(path, _)
            | AudioCommand::PlayCrossfade(path, _) => Some(path),
            _ => None,
        };
        if let Some(path) = incoming_path {
            let rate = match track_sample_rate(path) {
                Ok(rate) => rate,
                Err(error) => {
                    report_playback_error(&self.thread_state, "play", &error, queued_transition);
                    return Preparation::Skip;
                }
            };
            if self.output.is_none()
                || (self.requested_output.exclusive && self.negotiated_rate != Some(rate))
            {
                self.thread_state.lock().unwrap().output.switching = true;
                self.source_generation = self.source_generation.wrapping_add(1);
                self.deferred_next = None;
                self.primary.stop();
                self.secondary.stop();
                self.fading_out_sink = None;
                self.fade_start = None;
                self.playing = false;
                self.track_started_at = None;
                drop(self.output.take());
                match open_output(&self.requested_output, Some(rate)) {
                    Ok((handle, mut status)) => {
                        let mut state = self.thread_state.lock().unwrap();
                        // A track-driven format change preserves the service's
                        // planned queue transition; only routing changes cancel it.
                        status.revision = state.output.revision;
                        self.mixer = handle.mixer().clone();
                        self.output_format = OutputFormat {
                            channels: status.channels,
                            rate: status.sample_rate,
                        };
                        self.primary = Sink::connect_new(&self.mixer, self.output_format);
                        self.secondary = Sink::connect_new(&self.mixer, self.output_format);
                        self.output = Some(handle);
                        state.output = status;
                        self.negotiated_rate = Some(rate);
                    }
                    Err(error) => {
                        let mut state = self.thread_state.lock().unwrap();
                        state.output.error = error.clone();
                        state.output.switching = false;
                        state.output.sample_rate = 0;
                        state.output.channels = 0;
                        state.output.sample_format.clear();
                        state.is_playing = false;
                        drop(state);
                        report_playback_error(&self.thread_state, "output", &error, true);
                        return Preparation::Skip;
                    }
                }
            }
            self.thread_state.lock().unwrap().output.source_sample_rate = rate;
        }
        let buffered = self.output.as_ref().is_some_and(OutputHandle::buffered);
        if self.output.is_none()
            && matches!(
                &cmd,
                AudioCommand::Seek(_)
                    | AudioCommand::SeekTrack { .. }
                    | AudioCommand::LoadPaused(_, _)
                    | AudioCommand::ClearQueued
            )
        {
            report_playback_error(
                &self.thread_state,
                "output",
                "No audio output available",
                false,
            );
            return Preparation::Skip;
        }
        let cmd = match cmd {
            AudioCommand::PlayCrossfade(path, _) if buffered || self.requested_output.exclusive => {
                AudioCommand::Play(path)
            }
            cmd => cmd,
        };
        // Buffered output must never wait for a hardware callback to
        // acknowledge source controls. Replace its stopped sink instead.
        if matches!(
            &cmd,
            AudioCommand::Play(_)
                | AudioCommand::LoadPaused(_, _)
                | AudioCommand::PlayCrossfade(_, _)
                | AudioCommand::Seek(_)
                | AudioCommand::SeekTrack { .. }
                | AudioCommand::ClearQueued
        ) {
            self.deferred_next = None;
            if let Some(handle) = self.output.as_ref() {
                if buffered {
                    self.source_generation = self.source_generation.wrapping_add(1);
                    handle.discard_pending();
                    self.primary.stop();
                    self.primary = Sink::connect_new(&self.mixer, self.output_format);
                    self.primary.set_volume(self.global_volume);
                } else {
                    handle.set_active(true);
                }
            }
        }
        let clear_queued_on_seek = matches!(
            &cmd,
            AudioCommand::SeekTrack {
                clear_queued: true,
                ..
            }
        );
        Preparation::Ready(PreparedCommand {
            cmd,
            queued_transition,
            force_default,
            start_position,
            buffered,
            clear_queued_on_seek,
        })
    }

    pub(super) fn switch_output(
        &mut self,
        config: OutputConfig,
        force_default: bool,
    ) -> CommandOutcome {
        self.requested_output = config.clone();
        if !force_default && self.output.is_some() {
            let state = self.thread_state.lock().unwrap();
            if state.output.config == config && state.output.error.is_empty() {
                return CommandOutcome::Skip;
            }
        }
        let revision = {
            let mut state = self.thread_state.lock().unwrap();
            state.output.revision = state.output.revision.wrapping_add(1);
            state.output.revision
        };
        self.deferred_next = None;
        self.processed_next = None;
        let was_playing = self.playing;
        let resume_position = self.position_base_ms.saturating_add(
            self.track_started_at
                .map(|start| start.elapsed().as_millis() as u64)
                .unwrap_or(0),
        );
        self.thread_state.lock().unwrap().output.switching = true;
        self.source_generation = self.source_generation.wrapping_add(1);
        self.primary.stop();
        self.secondary.stop();
        self.fading_out_sink = None;
        self.fade_start = None;

        drop(self.output.take());

        let preferred = self
            .current_path
            .as_deref()
            .and_then(|path| track_sample_rate(path).ok());
        let opened = open_output(&config, preferred);
        match opened {
            Ok((handle, mut status)) => {
                if let Some(error) = self.recovery_notice.take() {
                    if status.error.is_empty() {
                        status.error = format!(
                            "Previous output failed: {error}. Using system default shared output."
                        );
                    }
                }
                status.revision = revision;

                self.mixer = handle.mixer().clone();
                self.output_format = OutputFormat {
                    channels: status.channels,
                    rate: status.sample_rate,
                };
                self.primary = Sink::connect_new(&self.mixer, self.output_format);
                self.secondary = Sink::connect_new(&self.mixer, self.output_format);
                self.output = Some(handle);
                self.negotiated_rate = preferred;
                self.thread_state.lock().unwrap().output = status;
                self.playing = false;
                if let Some(path) = self.current_path.as_deref() {
                    match load_track_into_sink(
                        &self.primary,
                        path,
                        Duration::from_millis(resume_position),
                        &self.equalizer,
                        &self.replaygain,
                        &self.thread_vis,
                    ) {
                        Ok(duration) => {
                            self.primary.set_volume(self.global_volume);
                            self.playing = was_playing;
                            if self.playing {
                                self.primary.play();
                            } else {
                                self.primary.pause();
                            }
                            self.position_base_ms = resume_position;
                            let mut state = self.thread_state.lock().unwrap();
                            state.duration_ms = duration;
                            state.position_ms = resume_position;
                        }
                        Err(error) => self.thread_state.lock().unwrap().output.error = error,
                    }
                }
            }
            Err(error) => {
                self.playing = false;
                let mut state = self.thread_state.lock().unwrap();
                state.output.error = error;
                state.output.switching = false;
                state.output.sample_rate = 0;
                state.output.channels = 0;
                state.output.sample_format.clear();
            }
        }

        self.track_started_at = self.playing.then(Instant::now);
        self.thread_state.lock().unwrap().is_playing = self.playing;
        CommandOutcome::Poll
    }
}
