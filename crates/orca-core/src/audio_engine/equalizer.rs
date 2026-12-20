use biquad::{Biquad, Coefficients, DirectForm1, ToHertz, Type};
use rodio::Source;
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

const FREQUENCIES: [f32; 5] = [60.0, 230.0, 910.0, 3600.0, 14000.0];
const UPDATE_FRAMES: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqualizerSettings {
    pub enabled: bool,
    pub gains: [f32; 5],
    pub preamp: f32,
}

impl EqualizerSettings {
    pub fn validated(self) -> Self {
        fn gain(value: f32) -> f32 {
            if value.is_finite() {
                value.clamp(-12.0, 12.0)
            } else {
                0.0
            }
        }
        Self {
            enabled: self.enabled,
            gains: self.gains.map(gain),
            preamp: gain(self.preamp),
        }
    }

    fn effective(self) -> [f32; 6] {
        if self.enabled {
            let [a, b, c, d, e] = self.gains;
            [a, b, c, d, e, self.preamp]
        } else {
            [0.0; 6]
        }
    }
}

#[derive(Default)]
pub(super) struct EqControl {
    settings: Mutex<EqualizerSettings>,
    revision: AtomicU64,
}

impl EqControl {
    pub(super) fn set(&self, settings: EqualizerSettings) {
        let mut current = self.settings.lock().unwrap();
        *current = settings.validated();
        self.revision.fetch_add(1, Ordering::Release);
    }

    fn snapshot(&self) -> (u64, [f32; 6]) {
        let settings = self.settings.lock().unwrap();
        (self.revision.load(Ordering::Acquire), settings.effective())
    }
}

pub(super) struct EqSource<S> {
    inner: S,
    control: Arc<EqControl>,
    filters: Vec<Vec<DirectForm1<f32>>>,
    frequencies: Vec<(usize, f32)>,
    current: [f32; 6],
    target: [f32; 6],
    revision: u64,
    channel: usize,
    frames: usize,
    sample_rate: f32,
    preamp: f32,
}

impl<S: Source<Item = f32>> EqSource<S> {
    pub(super) fn new(inner: S, control: Arc<EqControl>) -> Self {
        let sample_rate = inner.sample_rate() as f32;
        let frequencies: Vec<_> = FREQUENCIES
            .into_iter()
            .enumerate()
            .filter(|(_, freq)| *freq < sample_rate / 2.0)
            .collect();
        let (revision, current) = control.snapshot();
        let filters = (0..inner.channels().max(1))
            .map(|_| {
                frequencies
                    .iter()
                    .map(|&(index, frequency)| {
                        DirectForm1::new(Self::coefficients(sample_rate, frequency, current[index]))
                    })
                    .collect()
            })
            .collect();
        Self {
            inner,
            control,
            filters,
            frequencies,
            current,
            target: current,
            revision,
            channel: 0,
            frames: 0,
            sample_rate,
            preamp: 10.0_f32.powf(current[5] / 20.0),
        }
    }

    fn coefficients(sample_rate: f32, frequency: f32, gain: f32) -> Coefficients<f32> {
        Coefficients::from_params(
            Type::PeakingEQ(gain),
            sample_rate.hz(),
            frequency.hz(),
            0.707,
        )
        .expect("validated equalizer frequency")
    }

    fn update(&mut self) {
        if self.control.revision.load(Ordering::Acquire) != self.revision {
            (self.revision, self.target) = self.control.snapshot();
        }
        if self.current == self.target {
            return;
        }
        // Smooth in dB with a 25 ms time constant, retaining filter history.
        let step = (UPDATE_FRAMES as f32 / (self.sample_rate * 0.025)).min(1.0);
        for (value, target) in self.current.iter_mut().zip(self.target) {
            let delta = target - *value;
            if delta.abs() < 0.01 {
                *value = target;
            } else {
                *value += delta * step;
            }
        }
        self.preamp = 10.0_f32.powf(self.current[5] / 20.0);
        for (band, &(index, frequency)) in self.frequencies.iter().enumerate() {
            let coefficients = Self::coefficients(self.sample_rate, frequency, self.current[index]);
            for filters in &mut self.filters {
                filters[band].update_coefficients(coefficients);
            }
        }
        if self.current == [0.0; 6] {
            for filters in &mut self.filters {
                for filter in filters {
                    filter.reset_state();
                }
            }
        }
    }
}

impl<S: Source<Item = f32>> Iterator for EqSource<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let sample = self.inner.next()?;
        if self.channel == 0 && self.frames == 0 {
            self.update();
        }
        let mut output = sample;
        if self.current != [0.0; 6] {
            output *= self.preamp;
            for filter in &mut self.filters[self.channel] {
                output = filter.run(output);
            }
        }
        self.channel += 1;
        if self.channel == self.filters.len() {
            self.channel = 0;
            self.frames = (self.frames + 1) % UPDATE_FRAMES;
        }
        Some(output)
    }
}

impl<S: Source<Item = f32>> Source for EqSource<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> u16 {
        self.inner.channels()
    }
    fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.inner.try_seek(pos)?;
        for filters in &mut self.filters {
            for filter in filters {
                filter.reset_state();
            }
        }
        self.channel = 0;
        self.frames = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preamp_updates_an_existing_stream_and_returns_to_exact_bypass() {
        let control = Arc::new(EqControl::default());
        let samples = vec![0.25; 48_000 * 2];
        let mut source = EqSource::new(
            rodio::buffer::SamplesBuffer::new(2, 48_000, samples),
            control.clone(),
        );
        assert_eq!(source.next(), Some(0.25));
        control.set(EqualizerSettings {
            enabled: true,
            preamp: -6.0,
            ..Default::default()
        });
        let processed: Vec<_> = source.by_ref().take(24_000).collect();
        assert!((processed.last().unwrap() - 0.25 * 10.0_f32.powf(-6.0 / 20.0)).abs() < 0.001);
        control.set(EqualizerSettings::default());
        let bypassed: Vec<_> = source.by_ref().take(48_000).collect();
        assert_eq!(bypassed.last().copied(), Some(0.25));
    }

    #[test]
    fn invalid_gains_are_normalized() {
        let settings = EqualizerSettings {
            enabled: true,
            gains: [f32::NAN, f32::INFINITY, -15.0, 13.0, 2.0],
            preamp: -30.0,
        }
        .validated();
        assert_eq!(settings.gains, [0.0, 0.0, -12.0, 12.0, 2.0]);
        assert_eq!(settings.preamp, -12.0);
    }
}
