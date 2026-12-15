//! The PCM content hash (ADR 0017) in streaming form, for audio that does not fit in memory
//! (a book master of hours). [`PcmHasher`] over a whole buffer equals [`AudioBuffer::pcm_sha256`].

use std::path::Path;

use hound::{SampleFormat, WavReader};
use sha2::{Digest, Sha256};

use crate::{AudioBuffer, AudioError, Samples};

/// Domain tag of the PCM hash. Stored versions and time maps are identified by it.
pub const PCM_HASH_TAG: &[u8] = b"nifelheim-pcm-v1";

/// Incremental form of [`AudioBuffer::pcm_sha256`].
pub struct PcmHasher {
    hash: Sha256,
    float: bool,
    channels: u16,
    frames: u64,
}

impl PcmHasher {
    pub fn new(sample_rate: u32, channels: u16, float: bool) -> Self {
        let mut hash = Sha256::new();
        hash.update(PCM_HASH_TAG);
        hash.update(sample_rate.to_le_bytes());
        hash.update(channels.to_le_bytes());
        hash.update([if float { 32u8 } else { 16u8 }]);
        Self {
            hash,
            float,
            channels,
            frames: 0,
        }
    }

    /// Adds a buffer of the format given to [`PcmHasher::new`]; a different sample type is
    /// refused.
    pub fn update(&mut self, buffer: &AudioBuffer) -> Result<(), AudioError> {
        match (&buffer.samples, self.float) {
            (Samples::Pcm16(v), false) => v.iter().for_each(|s| self.hash.update(s.to_le_bytes())),
            (Samples::Float32(v), true) => v
                .iter()
                .for_each(|s| self.hash.update(s.to_bits().to_le_bytes())),
            _ => return Err(AudioError::Invalid("format differs")),
        }
        self.frames += buffer.frames();
        Ok(())
    }

    /// Adds `frames` frames of exact silence.
    ///
    /// # Panics
    /// If the byte length or the frame count does not fit in `u64` (no such audio exists);
    /// never a silent wrap-around.
    pub fn update_silence(&mut self, frames: u64) {
        let bytes = if self.float { 4 } else { 2 };
        let zeros = [0u8; 4096];
        let mut left = frames
            .checked_mul(u64::from(self.channels))
            .and_then(|v| v.checked_mul(bytes))
            .expect("silence length overflows u64");
        while left > 0 {
            let n = left.min(zeros.len() as u64) as usize;
            self.hash.update(&zeros[..n]);
            left -= n as u64;
        }
        self.frames = self
            .frames
            .checked_add(frames)
            .expect("frame count overflows u64");
    }

    /// Frames hashed so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn finish(self) -> String {
        self.hash
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// Format, length and PCM hash of a WAV file, read in a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavSummary {
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
    pub pcm_sha256: String,
}

/// Summarizes the WAV file at `path` (mono/stereo, PCM 16 bit or 32 bit float) without
/// reading it into memory. The hash equals that of the decoded [`AudioBuffer`].
pub fn summarize_wav(path: &Path) -> Result<WavSummary, AudioError> {
    let mut reader = WavReader::open(path)?;
    let spec = reader.spec();
    if !(1..=2).contains(&spec.channels) {
        return Err(AudioError::Unsupported);
    }
    let float = match (spec.sample_format, spec.bits_per_sample) {
        (SampleFormat::Int, 16) => false,
        (SampleFormat::Float, 32) => true,
        _ => return Err(AudioError::Unsupported),
    };
    let mut hasher = PcmHasher::new(spec.sample_rate, spec.channels, float);
    let mut samples = 0u64;
    if float {
        for s in reader.samples::<f32>() {
            hasher.hash.update(s?.to_bits().to_le_bytes());
            samples += 1;
        }
    } else {
        for s in reader.samples::<i16>() {
            hasher.hash.update(s?.to_le_bytes());
            samples += 1;
        }
    }
    let channels = u64::from(spec.channels);
    if !samples.is_multiple_of(channels) {
        return Err(AudioError::Invalid("partial frame"));
    }
    hasher.frames = samples / channels;
    Ok(WavSummary {
        sample_rate: spec.sample_rate,
        channels: spec.channels,
        frames: hasher.frames,
        pcm_sha256: hasher.finish(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode_wav;

    fn pcm(v: Vec<i16>) -> AudioBuffer {
        AudioBuffer {
            sample_rate: 24_000,
            channels: 1,
            samples: Samples::Pcm16(v),
        }
    }

    #[test]
    fn streaming_equals_whole_buffer_for_both_sample_types() {
        let a = pcm(vec![1, -2, 3]);
        let whole = pcm([vec![1, -2, 3], vec![0; 5000]].concat());
        let mut h = PcmHasher::new(24_000, 1, false);
        h.update(&a).unwrap();
        h.update_silence(5000);
        assert_eq!(h.frames(), 5003);
        assert_eq!(h.finish(), whole.pcm_sha256());

        let f = AudioBuffer {
            sample_rate: 24_000,
            channels: 2,
            samples: Samples::Float32(vec![0.5, -0.25, 0.0, 0.0]),
        };
        let mut h = PcmHasher::new(24_000, 2, true);
        h.update(&AudioBuffer {
            samples: Samples::Float32(vec![0.5, -0.25]),
            ..f.clone()
        })
        .unwrap();
        h.update_silence(1);
        assert_eq!(h.finish(), f.pcm_sha256());
    }

    #[test]
    fn a_wav_file_summarizes_like_its_buffer() {
        let dir = tempfile::tempdir().unwrap();
        let buffer = pcm((0..1000).map(|i| (i * 7) as i16).collect());
        let path = dir.path().join("a.wav");
        std::fs::write(&path, encode_wav(&buffer).unwrap()).unwrap();
        let s = summarize_wav(&path).unwrap();
        assert_eq!((s.sample_rate, s.channels, s.frames), (24_000, 1, 1000));
        assert_eq!(s.pcm_sha256, buffer.pcm_sha256());
    }

    #[test]
    #[should_panic(expected = "silence length overflows u64")]
    fn an_overflowing_silence_panics_instead_of_wrapping() {
        PcmHasher::new(24_000, 2, true).update_silence(u64::MAX);
    }

    #[test]
    fn a_different_sample_type_is_refused() {
        let mut h = PcmHasher::new(24_000, 1, true);
        assert!(h.update(&pcm(vec![1])).is_err());
    }
}
