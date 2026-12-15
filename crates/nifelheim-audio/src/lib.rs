//! Audio assets: WAV reading/writing (PCM 16 bit, 32 bit float; mono/stereo) and atomic file writes.
//!
//! Asset metadata contains no user text, only technical properties and a content hash.

mod atomic;
mod export;
mod flac;
mod loudness;
mod montage;
mod mp4tags;
mod pcm_hash;
mod peaks;
mod quality;
mod resample;
mod sound;
mod video;
pub use export::{
    BookMeta, ChapterMark, ChapterTrack, EncodedMeasurement, ExportProfile, MAX_TAG_CHARS,
    encoder_available, encoder_version, export_audio, export_chapter_mp3, export_flac_tagged,
    export_from_wav, export_m4a_chaptered, export_m4b, measure_encoded,
};
pub use flac::{FLAC_MAGIC, decode_audio, decode_flac, decode_flac_limited, encode_flac, is_flac};
pub use loudness::{
    GainPlan, Loudness, LoudnessMeter, LoudnessTarget, MasterFormat, MasterReport, apply_gain,
    measure_loudness, plan_gain,
};
pub use montage::{Chapter, Part, TrimPolicy, Trimmed, assemble, silence_frames, trim_range};
pub use mp4tags::{SeriesRead, SeriesTags, add_series_tags, embed_series_tags, read_series_tags};
pub use pcm_hash::{PCM_HASH_TAG, PcmHasher, WavSummary, summarize_wav};
pub use peaks::{PEAK_WINDOW_MS, peak_envelope, peak_envelope_wav, peak_window_count};
pub use quality::{QualityWarning, ReferenceQuality, analyze_reference};
pub use resample::resample;
pub use sound::{LimitStats, RoleSound, apply_sound, limit_peaks};
pub use video::{
    MultiMuxSpec, MuxSpec, SpeechTrack, SubtitleInput, mux_mp4, mux_mp4_multi, time_stretch,
};

use std::{
    fs,
    io::{self, Cursor},
    path::{Path, PathBuf},
    time::Duration,
};

use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use nifelheim_domain::{AssetId, SafePath};
use sha2::{Digest, Sha256};

pub use atomic::cleanup_orphan_temp_files;

/// Errors of this crate. Messages never contain paths, text or audio content (NFR-08).
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("invalid audio: {0}")]
    Invalid(&'static str),
    #[error("unsupported WAV format (only mono/stereo, PCM 16 bit or 32 bit float)")]
    Unsupported,
    #[error("WAV encoding/decoding failed")]
    Wav(#[from] hound::Error),
    #[error("FFmpeg is required for MP3 and M4A export")]
    EncoderMissing,
    #[error("FFmpeg failed to encode audio")]
    EncodingFailed,
    #[error("loudness measurement failed")]
    Loudness,
    #[error("I/O error: {0:?}")]
    Io(io::ErrorKind),
}

impl From<io::Error> for AudioError {
    fn from(e: io::Error) -> Self {
        Self::Io(e.kind())
    }
}

/// Interleaved sample data.
#[derive(Debug, Clone, PartialEq)]
pub enum Samples {
    Pcm16(Vec<i16>),
    Float32(Vec<f32>),
}

impl Samples {
    fn len(&self) -> usize {
        match self {
            Self::Pcm16(v) => v.len(),
            Self::Float32(v) => v.len(),
        }
    }
}

/// In-memory audio: interleaved samples, 1 or 2 channels.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioBuffer {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Samples,
}

impl AudioBuffer {
    /// Number of frames (samples per channel).
    pub fn frames(&self) -> u64 {
        (self.samples.len() / usize::from(self.channels.max(1))) as u64
    }

    fn validate(&self) -> Result<(), AudioError> {
        if !(1..=2).contains(&self.channels) {
            return Err(AudioError::Unsupported);
        }
        if self.sample_rate == 0 {
            return Err(AudioError::Invalid("sample rate is zero"));
        }
        if !self
            .samples
            .len()
            .is_multiple_of(usize::from(self.channels))
        {
            return Err(AudioError::Invalid(
                "sample count not divisible by channels",
            ));
        }
        Ok(())
    }
}

/// Technical description of a stored WAV file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioAsset {
    pub id: AssetId,
    /// Path relative to the project root.
    pub path: SafePath,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
    /// Lowercase hex SHA-256 over the file bytes.
    pub sha256: String,
}

impl AudioAsset {
    pub fn duration(&self) -> Duration {
        Duration::from_secs_f64(self.frames as f64 / f64::from(self.sample_rate))
    }

    /// Recomputes the file hash under `root` and compares it to `self.sha256`.
    pub fn verify(&self, root: &Path) -> Result<bool, AudioError> {
        Ok(sha256_hex(&fs::read(resolve(root, &self.path))?) == self.sha256)
    }
}

fn resolve(root: &Path, path: &SafePath) -> PathBuf {
    path.components().fold(root.to_path_buf(), |p, c| p.join(c))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Encodes `buffer` as a WAV file in memory.
pub fn encode_wav(buffer: &AudioBuffer) -> Result<Vec<u8>, AudioError> {
    buffer.validate()?;
    let (bits, format) = match buffer.samples {
        Samples::Pcm16(_) => (16, SampleFormat::Int),
        Samples::Float32(_) => (32, SampleFormat::Float),
    };
    let spec = WavSpec {
        channels: buffer.channels,
        sample_rate: buffer.sample_rate,
        bits_per_sample: bits,
        sample_format: format,
    };
    let mut cursor = Cursor::new(Vec::new());
    let mut writer = WavWriter::new(&mut cursor, spec)?;
    match &buffer.samples {
        Samples::Pcm16(v) => v.iter().try_for_each(|s| writer.write_sample(*s))?,
        Samples::Float32(v) => v.iter().try_for_each(|s| writer.write_sample(*s))?,
    }
    writer.finalize()?;
    Ok(cursor.into_inner())
}

/// Decodes a WAV file from memory.
pub fn decode_wav(bytes: &[u8]) -> Result<AudioBuffer, AudioError> {
    let reader = WavReader::new(Cursor::new(bytes))?;
    let spec = reader.spec();
    if !(1..=2).contains(&spec.channels) {
        return Err(AudioError::Unsupported);
    }
    let samples = match (spec.sample_format, spec.bits_per_sample) {
        (SampleFormat::Int, 16) => {
            Samples::Pcm16(reader.into_samples::<i16>().collect::<Result<_, _>>()?)
        }
        (SampleFormat::Float, 32) => {
            Samples::Float32(reader.into_samples::<f32>().collect::<Result<_, _>>()?)
        }
        _ => return Err(AudioError::Unsupported),
    };
    let buffer = AudioBuffer {
        sample_rate: spec.sample_rate,
        channels: spec.channels,
        samples,
    };
    buffer.validate()?;
    Ok(buffer)
}

/// Writes `buffer` atomically to `path` below `root` and returns its asset description.
/// Missing parent directories are created.
pub fn write_wav(
    root: &Path,
    id: AssetId,
    path: &SafePath,
    buffer: &AudioBuffer,
) -> Result<AudioAsset, AudioError> {
    write_wav_inner(root, id, path, buffer, atomic::Abort::Never)
}

fn write_wav_inner(
    root: &Path,
    id: AssetId,
    path: &SafePath,
    buffer: &AudioBuffer,
    abort: atomic::Abort,
) -> Result<AudioAsset, AudioError> {
    let bytes = encode_wav(buffer)?;
    let target = resolve(root, path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    atomic::write_atomic(&target, &bytes, abort)?;
    Ok(AudioAsset {
        id,
        path: path.clone(),
        sample_rate: buffer.sample_rate,
        channels: buffer.channels,
        frames: buffer.frames(),
        sha256: sha256_hex(&bytes),
    })
}

/// Writes a long WAV file piece by piece (a book master of hours does not fit in memory).
/// The file appears at `target` only after [`StreamingWav::finish`]; dropping it earlier
/// removes the partial file.
pub struct StreamingWav {
    writer: Option<WavWriter<io::BufWriter<fs::File>>>,
    staged: Option<tempfile::NamedTempFile>,
    target: PathBuf,
    spec: WavSpec,
}

impl StreamingWav {
    pub fn create(
        target: &Path,
        sample_rate: u32,
        channels: u16,
        float: bool,
    ) -> Result<Self, AudioError> {
        let spec = WavSpec {
            channels,
            sample_rate,
            bits_per_sample: if float { 32 } else { 16 },
            sample_format: if float {
                SampleFormat::Float
            } else {
                SampleFormat::Int
            },
        };
        let dir = target
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let staged = tempfile::NamedTempFile::new_in(dir)?;
        let writer = WavWriter::new(io::BufWriter::new(staged.as_file().try_clone()?), spec)?;
        Ok(Self {
            writer: Some(writer),
            staged: Some(staged),
            target: target.to_path_buf(),
            spec,
        })
    }

    /// Appends `buffer`, which must have the format of the file.
    pub fn write(&mut self, buffer: &AudioBuffer) -> Result<(), AudioError> {
        buffer.validate()?;
        let w = self.writer.as_mut().expect("open writer");
        match (&buffer.samples, self.spec.sample_format) {
            (Samples::Pcm16(v), SampleFormat::Int)
                if buffer.sample_rate == self.spec.sample_rate
                    && buffer.channels == self.spec.channels =>
            {
                v.iter().try_for_each(|s| w.write_sample(*s))?;
            }
            (Samples::Float32(v), SampleFormat::Float)
                if buffer.sample_rate == self.spec.sample_rate
                    && buffer.channels == self.spec.channels =>
            {
                v.iter().try_for_each(|s| w.write_sample(*s))?;
            }
            _ => return Err(AudioError::Invalid("format differs")),
        }
        Ok(())
    }

    /// Appends exact silence of `frames` frames.
    pub fn write_silence(&mut self, frames: u64) -> Result<(), AudioError> {
        let w = self.writer.as_mut().expect("open writer");
        for _ in 0..frames * u64::from(self.spec.channels) {
            match self.spec.sample_format {
                SampleFormat::Int => w.write_sample(0i16)?,
                SampleFormat::Float => w.write_sample(0f32)?,
            }
        }
        Ok(())
    }

    /// Completes the header, syncs and moves the file to its target.
    pub fn finish(mut self) -> Result<(), AudioError> {
        self.writer.take().expect("open writer").finalize()?;
        let staged = self.staged.take().expect("staged file");
        staged.as_file().sync_all()?;
        staged.persist(&self.target).map_err(|e| e.error)?;
        Ok(())
    }
}

/// Reads and decodes the WAV file at `path` below `root`.
pub fn read_wav(root: &Path, path: &SafePath) -> Result<AudioBuffer, AudioError> {
    decode_wav(&fs::read(resolve(root, path))?)
}

/// Describes an existing WAV file (e.g. one produced by a worker) as an asset.
pub fn describe_wav(root: &Path, id: AssetId, path: &SafePath) -> Result<AudioAsset, AudioError> {
    let bytes = fs::read(resolve(root, path))?;
    let buffer = decode_wav(&bytes)?;
    Ok(AudioAsset {
        id,
        path: path.clone(),
        sample_rate: buffer.sample_rate,
        channels: buffer.channels,
        frames: buffer.frames(),
        sha256: sha256_hex(&bytes),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomic::Abort;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("nifelheim-audio-test-{}", AssetId::new()));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sp(s: &str) -> SafePath {
        SafePath::new(s).unwrap()
    }

    fn pcm_mono() -> AudioBuffer {
        AudioBuffer {
            sample_rate: 24_000,
            channels: 1,
            samples: Samples::Pcm16(vec![0, 1, -1, i16::MAX, i16::MIN, 1234]),
        }
    }

    fn float_stereo() -> AudioBuffer {
        AudioBuffer {
            sample_rate: 48_000,
            channels: 2,
            samples: Samples::Float32(vec![0.0, 0.5, -0.5, 1.0, -1.0, 0.25, 0.125, -0.125]),
        }
    }

    #[test]
    fn roundtrip_all_formats() {
        let root = TempRoot::new();
        for (i, buf) in [pcm_mono(), float_stereo()].into_iter().enumerate() {
            let path = sp(&format!("assets/clip{i}.wav"));
            let asset = write_wav(&root.0, AssetId::new(), &path, &buf).unwrap();
            assert_eq!(read_wav(&root.0, &path).unwrap(), buf);
            assert_eq!(asset.sample_rate, buf.sample_rate);
            assert_eq!(asset.channels, buf.channels);
            assert_eq!(asset.frames, buf.frames());
            assert!(asset.verify(&root.0).unwrap());
            assert_eq!(describe_wav(&root.0, asset.id, &path).unwrap(), asset);
        }
    }

    #[test]
    fn duration_is_frames_over_rate() {
        let root = TempRoot::new();
        let buf = AudioBuffer {
            sample_rate: 1000,
            channels: 2,
            samples: Samples::Pcm16(vec![0; 1000]),
        };
        let a = write_wav(&root.0, AssetId::new(), &sp("d.wav"), &buf).unwrap();
        assert_eq!(a.frames, 500);
        assert_eq!(a.duration(), Duration::from_millis(500));
    }

    #[test]
    fn hash_is_stable_and_content_sensitive() {
        let root = TempRoot::new();
        let a = write_wav(&root.0, AssetId::new(), &sp("a.wav"), &pcm_mono()).unwrap();
        let b = write_wav(&root.0, AssetId::new(), &sp("b.wav"), &pcm_mono()).unwrap();
        assert_eq!(a.sha256, b.sha256);
        assert_eq!(a.sha256.len(), 64);
        let mut other = pcm_mono();
        other.samples = Samples::Pcm16(vec![9; 6]);
        let c = write_wav(&root.0, AssetId::new(), &sp("c.wav"), &other).unwrap();
        assert_ne!(a.sha256, c.sha256);
        // Tampering is detected.
        fs::write(resolve(&root.0, &sp("a.wav")), b"tampered").unwrap();
        assert!(!a.verify(&root.0).unwrap());
    }

    #[test]
    fn unsafe_paths_are_rejected_by_safe_path() {
        for bad in ["../x.wav", "/abs.wav", "a/../b.wav", "a\\b.wav"] {
            assert!(SafePath::new(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rejects_invalid_buffers() {
        let root = TempRoot::new();
        let mut buf = pcm_mono();
        buf.channels = 3;
        assert!(matches!(
            write_wav(&root.0, AssetId::new(), &sp("x.wav"), &buf),
            Err(AudioError::Unsupported)
        ));
        buf.channels = 2;
        buf.samples = Samples::Pcm16(vec![0; 3]);
        assert!(matches!(
            write_wav(&root.0, AssetId::new(), &sp("x.wav"), &buf),
            Err(AudioError::Invalid(_))
        ));
        assert!(!resolve(&root.0, &sp("x.wav")).exists());
    }

    #[test]
    fn rejects_unsupported_wav_and_garbage() {
        let mut cursor = Cursor::new(Vec::new());
        let spec = WavSpec {
            channels: 1,
            sample_rate: 8000,
            bits_per_sample: 24,
            sample_format: SampleFormat::Int,
        };
        let mut w = WavWriter::new(&mut cursor, spec).unwrap();
        w.write_sample(1_i32).unwrap();
        w.finalize().unwrap();
        assert!(matches!(
            decode_wav(&cursor.into_inner()),
            Err(AudioError::Unsupported)
        ));
        assert!(decode_wav(b"not a wav").is_err());
    }

    #[test]
    fn crash_before_rename_leaves_no_finished_file() {
        let root = TempRoot::new();
        let path = sp("out/seg.wav");
        let res = write_wav_inner(
            &root.0,
            AssetId::new(),
            &path,
            &pcm_mono(),
            Abort::BeforeRename,
        );
        assert!(res.is_err());
        let dir = root.0.join("out");
        assert!(!dir.join("seg.wav").exists());
        assert!(read_wav(&root.0, &path).is_err());
        // The orphan temp file is present and is cleaned up.
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(cleanup_orphan_temp_files(&dir).unwrap(), 1);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    }

    #[test]
    fn crash_during_overwrite_keeps_old_file_intact() {
        let root = TempRoot::new();
        let path = sp("seg.wav");
        let old = write_wav(&root.0, AssetId::new(), &path, &pcm_mono()).unwrap();
        let res = write_wav_inner(
            &root.0,
            AssetId::new(),
            &path,
            &float_stereo(),
            Abort::BeforeRename,
        );
        assert!(res.is_err());
        assert!(old.verify(&root.0).unwrap());
        assert_eq!(read_wav(&root.0, &path).unwrap(), pcm_mono());
    }

    #[test]
    fn cleanup_only_touches_own_temp_files() {
        let root = TempRoot::new();
        let a = write_wav(&root.0, AssetId::new(), &sp("keep.wav"), &pcm_mono()).unwrap();
        fs::write(root.0.join("notes.txt"), b"x").unwrap();
        fs::write(root.0.join(".other.tmp"), b"x").unwrap();
        fs::write(root.0.join(".seg.wav.1234.nifelheim-tmp"), b"partial").unwrap();
        assert_eq!(cleanup_orphan_temp_files(&root.0).unwrap(), 1);
        assert!(a.verify(&root.0).unwrap());
        assert!(root.0.join("notes.txt").exists());
        assert!(root.0.join(".other.tmp").exists());
    }

    #[test]
    fn successful_write_leaves_no_temp_files() {
        let root = TempRoot::new();
        write_wav(&root.0, AssetId::new(), &sp("s.wav"), &pcm_mono()).unwrap();
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[test]
    fn errors_do_not_leak_paths() {
        let root = TempRoot::new();
        let err = read_wav(&root.0, &sp("secret-name.wav")).unwrap_err();
        assert!(!err.to_string().contains("secret"));
    }
}
