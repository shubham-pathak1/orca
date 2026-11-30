use crate::Backend;
use orca_core::{audio_engine, db};

impl Backend {
    pub fn waveform(&self, path: &str, buckets: u32) -> Result<Vec<f32>, String> {
        self.waveform_cancellable(path, buckets, || false)
    }
    pub fn waveform_cancellable(
        &self,
        path: &str,
        buckets: u32,
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<f32>, String> {
        if cancelled() {
            return Err("Waveform analysis cancelled".into());
        }
        self.track(path)?;
        let buckets = (buckets as usize).clamp(32, audio_engine::MAX_WAVEFORM_BUCKETS);
        let file = std::path::Path::new(path);
        let version = orca_core::atomic_file::FileVersion::read(file).map_err(|e| e.to_string())?;
        let token = version.token();
        if let Some(peaks) = db::get_cached_waveform(&self.conn, path, buckets, &token)? {
            if peaks.len() == buckets && peaks.iter().all(|peak| (0.0..=1.0).contains(peak)) {
                return Ok(peaks);
            }
        }
        let peaks = audio_engine::compute_waveform_peaks_cancellable(path, buckets, &cancelled)?;
        if cancelled() {
            return Err("Waveform analysis cancelled".into());
        }
        if orca_core::atomic_file::FileVersion::read(file).map_err(|e| e.to_string())? != version {
            return Err("Audio file changed during waveform analysis".into());
        }
        db::save_waveform(&self.conn, path, buckets, &peaks, &token)?;
        Ok(peaks)
    }
}
