//! Drive the WASAPI render endpoint and its bounded PCM producer.
use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn render<T: Copy + Default + Send + 'static>(
    config: &OutputConfig,
    preferred_rate: Option<u32>,
    integer_source: Option<IntegerFormat>,
    make_source: impl FnOnce(rodio::mixer::MixerSource) -> Box<dyn Iterator<Item = T> + Send>,
    encode: Encoder<T>,
    control: &mpsc::Receiver<Control>,
    ready: &mpsc::SyncSender<Result<(Mixer, OutputStatus), String>>,
    queue: &Arc<PcmQueue<T>>,
) -> Result<(), String> {
    let device = output_device(&config.device_id)?;
    let mut client = device.get_iaudioclient().map_err(|e| e.to_string())?;
    let mix_format = client.get_mixformat().map_err(|e| e.to_string())?;
    let format = if let Some(source) = integer_source {
        integer_format(&client, source)?
    } else if config.exclusive {
        exclusive_format(
            &client,
            preferred_rate.unwrap_or(mix_format.get_samplespersec()),
            mix_format.get_samplespersec(),
        )?
    } else {
        WaveFormat::new(
            32,
            32,
            &SampleType::Float,
            mix_format.get_samplespersec() as usize,
            mix_format.get_nchannels() as usize,
            None,
        )
    };
    let mode = if config.exclusive {
        let (_, minimum) = client.get_device_period().map_err(|e| e.to_string())?;
        let period = client
            .calculate_aligned_period_near(minimum.max(200_000), Some(128), &format)
            .map_err(|e| e.to_string())?;
        StreamMode::EventsExclusive { period_hns: period }
    } else {
        StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: 200_000,
        }
    };
    let initialization = client.initialize_client(&format, &Direction::Render, &mode);
    if let Err(error) = initialization {
        // Some HDA drivers return a required buffer alignment after Initialize.
        let alignment_error =
            matches!(&error, wasapi::WasapiError::Windows(e) if e.code().0 as u32 == 0x88890019);
        if !config.exclusive || !alignment_error {
            return Err(format!(
                "Cannot initialize WASAPI {} output: {error}",
                if config.exclusive {
                    "exclusive"
                } else {
                    "shared"
                }
            ));
        }
        let frames = client.get_buffer_size().map_err(|e| e.to_string())?;
        client = device.get_iaudioclient().map_err(|e| e.to_string())?;
        let aligned = StreamMode::EventsExclusive {
            period_hns: wasapi::calculate_period_100ns(
                frames as i64,
                format.get_samplespersec() as i64,
            ),
        };
        client
            .initialize_client(&format, &Direction::Render, &aligned)
            .map_err(|e| e.to_string())?;
    }
    let mut session = Session {
        render: None,
        client,
        event: None,
    };
    session.event = Some(
        session
            .client
            .set_get_eventhandle()
            .map_err(|e| e.to_string())?,
    );
    session.render = Some(
        session
            .client
            .get_audiorenderclient()
            .map_err(|e| e.to_string())?,
    );
    let client = &session.client;
    let event = session.event.as_ref().unwrap();
    let render = session.render.as_ref().unwrap();
    let frames = client.get_buffer_size().map_err(|e| e.to_string())? as usize;
    let channels = format.get_nchannels();
    let bytes_per_sample = format.get_bitspersample() as usize / 8;
    let kind = format.get_subformat().map_err(|e| e.to_string())?;
    validate_pcm(&kind, format.get_validbitspersample(), bytes_per_sample)?;
    if channels == 0
        || channels > 32
        || frames == 0
        || frames > format.get_samplespersec() as usize
        || format.get_blockalign() as usize != channels as usize * bytes_per_sample
    {
        return Err("Invalid PCM buffer layout from audio driver".into());
    }
    let (mixer, samples) = mixer(channels, format.get_samplespersec());
    let status = OutputStatus {
        config: config.clone(),
        device_name: device.get_friendlyname().map_err(|e| e.to_string())?,
        sample_rate: format.get_samplespersec(),
        source_sample_rate: preferred_rate.unwrap_or_default(),
        notice: preferred_rate.filter(|rate| config.exclusive && *rate!=format.get_samplespersec()).map(|rate| format!("The device does not support {rate} Hz in exclusive mode. Using {} Hz with resampling.",format.get_samplespersec())).unwrap_or_default(),
        channels,
        sample_format: format!("{}-bit {:?}", format.get_validbitspersample(), kind),
        ..Default::default()
    };
    ready.send(Ok((mixer, status))).map_err(|e| e.to_string())?;
    let producer = produce(
        make_source(samples),
        queue.clone(),
        (format.get_samplespersec() as usize / 10).max(frames * 2) * channels as usize,
        channels as usize,
    )
    .map_err(|e| e.to_string())?;
    let result = (|| {
        let mut buffer = vec![0u8; frames * format.get_blockalign() as usize];
        let _registration = AudioThreadRegistration::register();
        let mut active = false;
        let mut timeouts = 0;
        loop {
            let command = if active {
                control.try_recv().ok()
            } else {
                Some(control.recv().map_err(|e| e.to_string())?)
            };
            match command {
                Some(Control::Shutdown) => break,
                Some(Control::Reset) => {
                    if active {
                        client.stop_stream().map_err(|e| e.to_string())?;
                    }
                    client.reset_stream().map_err(|e| e.to_string())?;
                    active = false;
                }
                Some(Control::Active(value)) if value != active => {
                    if value {
                        let available = client
                            .get_available_space_in_frames()
                            .map_err(|e| e.to_string())?
                            as usize;
                        if available > frames {
                            return Err("Invalid WASAPI buffer size".into());
                        }
                        buffer.fill(0);
                        render
                            .write_to_device(
                                available,
                                &buffer[..available * format.get_blockalign() as usize],
                                None,
                            )
                            .map_err(|e| e.to_string())?;
                        client.start_stream().map_err(|e| e.to_string())?;
                    } else {
                        client.stop_stream().map_err(|e| e.to_string())?;
                        client.reset_stream().map_err(|e| e.to_string())?;
                    }
                    active = value;
                }
                _ => (),
            }
            if !active {
                continue;
            }
            if event.wait_for_event(50).is_err() {
                timeouts += 1;
                if timeouts >= 60 {
                    return Err(
                        "WASAPI output stopped responding. Check the device connection.".into(),
                    );
                }
                continue;
            }
            timeouts = 0;
            let available = client
                .get_available_space_in_frames()
                .map_err(|e| e.to_string())? as usize;
            let byte_count = available * format.get_blockalign() as usize;
            if byte_count > buffer.len() {
                return Err("WASAPI returned an invalid buffer size".into());
            }
            let mut chunks = buffer[..byte_count].chunks_exact_mut(bytes_per_sample);
            let consumed = queue.read(
                |sample| {
                    encode(
                        sample,
                        &kind,
                        format.get_validbitspersample(),
                        chunks.next().unwrap(),
                    )
                },
                available * channels as usize,
            );
            if consumed > 0 {
                queue.submitted(Duration::from_secs_f64(
                    frames as f64 / format.get_samplespersec() as f64,
                ));
            }
            if available > 0 {
                render
                    .write_to_device(available, &buffer[..byte_count], None)
                    .map_err(|e| e.to_string())?;
            }
        }
        if active {
            let _ = client.stop_stream();
        }
        Ok(())
    })();
    queue.stop();
    finish_worker(producer);
    result
}
