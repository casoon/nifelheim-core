//! The video project (`VID-02`, `VID-03`, `DUB-04`): media facts, settings and one track per
//! language. Tracks share scene ids and carry their own texts and speaker profiles. The file
//! `video.json` holds the state; rendered speech lives next to it as content-addressed WAV
//! takes. Script text never appears in `Debug` output (NFR-08).

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use nifelheim_audio::LoudnessTarget;
use nifelheim_transcribe::{FrameRate, is_language_code};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{ConflictKind, MediaInfo, VideoError, codes};

pub const PROJECT_VERSION: u32 = 1;
pub const PROJECT_FILE: &str = "video.json";
pub const TAKES_DIR: &str = "takes";
pub const MAX_PROJECT_BYTES: u64 = 32 << 20;
pub const MAX_SEGMENT_CHARS: usize = 4_000;
pub const MAX_SEGMENTS: usize = 10_000;

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of length-prefixed parts: no two different part lists give the same input.
pub fn digest(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
    }
    hex(&h.finalize())
}

/// SHA-256 of a file, streamed.
pub fn file_sha256(path: &Path) -> Result<String, VideoError> {
    let mut f = fs::File::open(path).map_err(|_| VideoError::invalid(codes::MEDIA_MISSING))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

pub fn valid_id(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn valid_speaker(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count() <= 64 && !s.chars().any(char::is_control)
}

/// Facts about the video the project was made for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaMeta {
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_rate: Option<FrameRate>,
    /// Number of audio streams of the video: 0 is a silent video.
    pub audio_streams: u32,
    /// Whether the MP4 export can copy the video stream; false for e.g. ProRes.
    #[serde(default = "yes")]
    pub copy_to_mp4: bool,
    /// Hash of the video file; checked again before an export. No path is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

fn yes() -> bool {
    true
}

impl MediaMeta {
    pub fn from_info(info: &MediaInfo, sha256: Option<String>) -> Self {
        Self {
            duration_ms: info.duration_ms,
            frame_rate: info.video.frame_rate,
            audio_streams: u32::try_from(info.audio.len()).unwrap_or(u32::MAX),
            copy_to_mp4: info.copy_to_mp4,
            sha256,
        }
    }
}

/// Limits of the controlled retiming (`DUB-02`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetimeLimits {
    /// Fastest tempo in permille of normal speed (1150 = 15 % faster).
    pub max_tempo_permille: u32,
    /// Slowest tempo (900 = 10 % slower).
    pub min_tempo_permille: u32,
    /// An explicit pause is never cut below this.
    pub min_pause_ms: u64,
}

impl Default for RetimeLimits {
    fn default() -> Self {
        // Configurable defaults, not measured values: how fast speech may get before it stops
        // sounding natural is a listening decision.
        Self {
            max_tempo_permille: 1150,
            min_tempo_permille: 900,
            min_pause_ms: 200,
        }
    }
}

/// Gain of the speaker track in the exported video (`VID-04`). The original sound of the video
/// is always removed. Projects written before that decision carry `originalGainDb` and
/// `originalAudioStream`; they are read and ignored (no `deny_unknown_fields` here) and not
/// written again.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MixSettings {
    pub speaker_gain_db: f64,
}

impl Default for MixSettings {
    fn default() -> Self {
        Self {
            speaker_gain_db: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    #[serde(default)]
    pub limits: RetimeLimits,
    #[serde(default)]
    pub mix: MixSettings,
    /// Speech rate used for the estimate of a segment that has no rendered speech yet.
    #[serde(default = "default_cps")]
    pub chars_per_second: u32,
    /// Speech rate measured per model (`DUB-01`): used for the estimate of a segment whose
    /// speaker uses that model, in place of `chars_per_second`. Filled from rendered takes
    /// (`measure_rates`), each entry says where it comes from; never preset.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub speech_rates: BTreeMap<String, SpeechRate>,
    /// Loudness the speaker track is brought to on export, with a single gain (no limiter).
    /// `None` leaves the level as rendered. Not preset: the right level for a video is a
    /// listening decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker_loudness: Option<LoudnessTarget>,
}

/// The speech rate of one model, measured on rendered takes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SpeechRate {
    pub chars_per_second: f64,
    /// Characters of spoken text and milliseconds of speech (pauses excluded) it rests on.
    pub chars: u64,
    pub speech_ms: u64,
    /// Number of takes.
    pub takes: u32,
    /// Where the value comes from, e.g. `rendered takes`.
    pub source: String,
}

impl SpeechRate {
    fn check(&self) -> bool {
        self.chars_per_second.is_finite()
            && self.chars_per_second > 0.0
            && self.chars_per_second <= 1000.0
            && self.source.chars().count() <= 200
            && !self.source.chars().any(char::is_control)
    }
}

fn default_cps() -> u32 {
    14
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            limits: RetimeLimits::default(),
            mix: MixSettings::default(),
            chars_per_second: default_cps(),
            speech_rates: BTreeMap::new(),
            speaker_loudness: None,
        }
    }
}

impl Settings {
    /// Characters per second for the estimate of speech of a model: the measured rate of that
    /// model if there is one, else the setting.
    pub fn rate_for(&self, model: Option<&str>) -> f64 {
        model
            .and_then(|m| self.speech_rates.get(m))
            .map_or(f64::from(self.chars_per_second), |r| r.chars_per_second)
    }

    pub fn check(&self) -> Result<(), VideoError> {
        let l = &self.limits;
        let gain = |g: f64| g.is_finite() && (-60.0..=12.0).contains(&g);
        if !(500..=1000).contains(&l.min_tempo_permille)
            || !(1000..=2000).contains(&l.max_tempo_permille)
            || l.min_pause_ms > crate::text::MAX_PAUSE_MS
            || !(1..=100).contains(&self.chars_per_second)
            || !gain(self.mix.speaker_gain_db)
            || self
                .speech_rates
                .iter()
                .any(|(m, r)| m.is_empty() || !r.check())
            || self.speaker_loudness.is_some_and(|t| {
                !(t.integrated_lufs.is_finite()
                    && (-70.0..=0.0).contains(&t.integrated_lufs)
                    && t.true_peak_ceiling_dbtp.is_finite()
                    && (-20.0..=0.0).contains(&t.true_peak_ceiling_dbtp)
                    && t.tolerance_lu.is_finite()
                    && (0.0..=10.0).contains(&t.tolerance_lu))
            })
        {
            return Err(VideoError::invalid(codes::PROJECT_INVALID));
        }
        Ok(())
    }
}

/// Voice and model of a speaker in one language (`DUB-04`): changing it invalidates only the
/// speech of that speaker in that language.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SpeakerProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PieceKind {
    Speech,
    Pause,
}

/// A part of a rendered take: speech or an explicit pause, in frames of the take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Piece {
    pub kind: PieceKind,
    pub frames: u64,
}

/// Rendered speech of a segment, valid while `speech_fp` equals the one of the segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Take {
    pub speech_fp: String,
    /// SHA-256 of the WAV file.
    pub sha256: String,
    pub sample_rate: u32,
    pub pieces: Vec<Piece>,
}

impl Take {
    pub fn frames(&self) -> u64 {
        self.pieces.iter().map(|p| p.frames).sum()
    }

    fn ms(&self, frames: u64) -> u64 {
        (u128::from(frames) * 1000 / u128::from(self.sample_rate.max(1))) as u64
    }

    pub fn duration_ms(&self) -> u64 {
        self.ms(self.frames())
    }

    pub fn speech_ms(&self) -> u64 {
        self.ms(self.sum(PieceKind::Speech))
    }

    pub fn pause_ms(&self) -> u64 {
        self.ms(self.sum(PieceKind::Pause))
    }

    fn sum(&self, kind: PieceKind) -> u64 {
        self.pieces
            .iter()
            .filter(|p| p.kind == kind)
            .map(|p| p.frames)
            .sum()
    }

    /// Lengths of the explicit pauses in ms.
    pub fn pauses_ms(&self) -> Vec<u64> {
        self.pieces
            .iter()
            .filter(|p| p.kind == PieceKind::Pause)
            .map(|p| self.ms(p.frames))
            .collect()
    }

    pub fn relative_path(&self) -> String {
        format!("{TAKES_DIR}/{}.wav", self.speech_fp)
    }
}

/// An applied retiming (`DUB-02`): reversible, because text and take stay as they were.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Retime {
    pub tempo_permille: u32,
    pub pause_cut_ms: u64,
    /// Length of the speech before and after, for the record.
    pub need_before_ms: u64,
    pub need_after_ms: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Segment {
    pub id: String,
    /// Shared by the tracks of all languages.
    pub scene_id: String,
    pub speaker: String,
    /// Speech text, may contain `[Pause: 800ms]`. User content: redacted from `Debug`.
    pub text: String,
    pub start_ms: u64,
    /// The end the speech has to reach at the latest.
    pub target_end_ms: u64,
    /// Fixed by hand: automatic runs do not overwrite it, they propose.
    #[serde(default)]
    pub pinned: bool,
    /// Counts accepted manual changes.
    #[serde(default)]
    pub revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retime: Option<Retime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take: Option<Take>,
}

impl fmt::Debug for Segment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Segment")
            .field("id", &self.id)
            .field("start_ms", &self.start_ms)
            .field("target_end_ms", &self.target_end_ms)
            .field("text_chars", &self.text.chars().count())
            .finish_non_exhaustive()
    }
}

impl Segment {
    pub fn budget_ms(&self) -> u64 {
        self.target_end_ms.saturating_sub(self.start_ms)
    }

    /// What the speech depends on: language, voice, model and text. Not the timing.
    pub fn speech_fp(&self, track: &Track) -> String {
        let profile = track.speakers.get(&self.speaker);
        digest(&[
            "speech/1",
            &track.language,
            profile.and_then(|p| p.voice.as_deref()).unwrap_or(""),
            profile.and_then(|p| p.model.as_deref()).unwrap_or(""),
            &self.text,
        ])
    }

    /// Everything that makes the segment what it is on the timeline. Two segments of a track
    /// have equal fingerprints only if nothing about them changed (`VID-03`).
    pub fn fingerprint(&self, track: &Track) -> String {
        let (tempo, cut) = self
            .retime
            .map_or((1000, 0), |r| (r.tempo_permille, r.pause_cut_ms));
        digest(&[
            "segment/1",
            &self.id,
            &self.scene_id,
            &self.speaker,
            &self.speech_fp(track),
            &self.start_ms.to_string(),
            &self.target_end_ms.to_string(),
            &tempo.to_string(),
            &cut.to_string(),
        ])
    }

    /// The take, if it belongs to the current text, voice and model.
    pub fn valid_take(&self, track: &Track) -> Option<&Take> {
        let fp = self.speech_fp(track);
        self.take.as_ref().filter(|t| t.speech_fp == fp)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Track {
    pub language: String,
    #[serde(default)]
    pub speakers: BTreeMap<String, SpeakerProfile>,
    pub segments: Vec<Segment>,
}

impl Track {
    pub fn segment(&self, id: &str) -> Option<&Segment> {
        self.segments.iter().find(|s| s.id == id)
    }

    /// Fingerprint per segment id.
    pub fn fingerprints(&self) -> BTreeMap<String, String> {
        self.segments
            .iter()
            .map(|s| (s.id.clone(), s.fingerprint(self)))
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// The program proposes and prepares; open points go to the review list.
    Automatic,
    /// The user works on one place.
    Edit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Selection {
    pub track: String,
    pub segment: String,
}

/// An item of the review list (`Prüfliste`): a timing conflict at one place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewItem {
    /// `<track>/<segment>/<kind>`: stable while the conflict stays.
    pub id: String,
    pub track: String,
    pub segment: String,
    pub kind: ConflictKind,
    pub over_ms: u64,
    pub estimated: bool,
}

/// What an automatic run would change at a place fixed by hand. Needs an explicit adoption.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Proposal {
    pub track: String,
    pub segment: String,
    pub scene_id: String,
    pub speaker: String,
    pub text: String,
    pub start_ms: u64,
    pub target_end_ms: u64,
}

impl fmt::Debug for Proposal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Proposal")
            .field("track", &self.track)
            .field("segment", &self.segment)
            .finish_non_exhaustive()
    }
}

/// Record of a translation: engine, whether data left the machine, and how much.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TranslationRecord {
    pub track: String,
    pub from: String,
    pub engine: String,
    pub external: bool,
    pub segments: u32,
    pub characters: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoProject {
    pub version: u32,
    /// Counts accepted changes of any kind.
    #[serde(default)]
    pub revision: u64,
    pub media: MediaMeta,
    /// Where the video was imported from (absolute path as the person gave it), so that an
    /// export need not be told again. The hash in `media` still decides whether a file is the
    /// right one. Absent in projects made by the studio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default)]
    pub settings: Settings,
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub review: Vec<ReviewItem>,
    #[serde(default)]
    pub proposals: Vec<Proposal>,
    #[serde(default)]
    pub translations: Vec<TranslationRecord>,
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<Selection>,
}

/// A finding of [`VideoProject::validate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment: Option<String>,
}

impl VideoProject {
    pub fn new(media: MediaMeta) -> Self {
        Self {
            version: PROJECT_VERSION,
            revision: 0,
            media,
            source_path: None,
            settings: Settings::default(),
            tracks: Vec::new(),
            review: Vec::new(),
            proposals: Vec::new(),
            translations: Vec::new(),
            mode: Mode::Automatic,
            selection: None,
        }
    }

    /// The video to export from: the given path, else the one recorded at import. A file that is
    /// not there is `media_missing` (with the path in the error detail).
    pub fn source_video(&self, given: Option<&Path>) -> Result<PathBuf, VideoError> {
        let path = match (given, &self.source_path) {
            (Some(p), _) => p.to_owned(),
            (None, Some(p)) => PathBuf::from(p),
            (None, None) => return Err(VideoError::invalid(codes::MEDIA_MISSING)),
        };
        if path.is_file() {
            Ok(path)
        } else {
            Err(VideoError::invalid(codes::MEDIA_MISSING).with_path(&path))
        }
    }

    pub fn track(&self, language: &str) -> Result<&Track, VideoError> {
        self.tracks
            .iter()
            .find(|t| t.language == language)
            .ok_or_else(|| VideoError::invalid(codes::UNKNOWN_TRACK))
    }

    pub(crate) fn track_mut(&mut self, language: &str) -> Result<&mut Track, VideoError> {
        self.tracks
            .iter_mut()
            .find(|t| t.language == language)
            .ok_or_else(|| VideoError::invalid(codes::UNKNOWN_TRACK))
    }

    pub(crate) fn segment_mut(
        &mut self,
        track: &str,
        id: &str,
    ) -> Result<&mut Segment, VideoError> {
        self.track_mut(track)?
            .segments
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| VideoError::invalid(codes::UNKNOWN_SEGMENT))
    }

    /// Findings inside one track (ids, times, order, text, speakers).
    pub fn validate_track(&self, language: &str) -> Result<Vec<Finding>, VideoError> {
        let t = self.track(language)?;
        let mut out = Vec::new();
        let mut push = |code, segment: Option<&str>| {
            out.push(Finding {
                code,
                track: Some(t.language.clone()),
                segment: segment.map(str::to_owned),
            });
        };
        if !is_language_code(&t.language) {
            push("invalid_language", None);
        }
        let mut seen = BTreeSet::new();
        let mut prev_start = 0;
        for s in &t.segments {
            let at = Some(s.id.as_str());
            if !valid_id(&s.id) || !valid_id(&s.scene_id) {
                push("invalid_id", at);
            }
            if !seen.insert(s.id.as_str()) {
                push("duplicate_id", at);
            }
            if s.target_end_ms <= s.start_ms {
                push("invalid_time", at);
            }
            if s.start_ms < prev_start {
                push("order", at);
            }
            prev_start = prev_start.max(s.start_ms);
            if crate::text::spoken_text(&s.text).is_empty() {
                push("text_empty", at);
            }
            if s.text.chars().count() > MAX_SEGMENT_CHARS {
                push("text_too_long", at);
            }
            if !t.speakers.contains_key(&s.speaker) {
                push("unknown_speaker", at);
            }
        }
        Ok(out)
    }

    /// Findings of the whole project: every track, and the scene ids the tracks share.
    pub fn validate(&self) -> Vec<Finding> {
        let mut out = Vec::new();
        let mut langs = BTreeSet::new();
        for t in &self.tracks {
            if !langs.insert(t.language.as_str()) {
                out.push(Finding {
                    code: "duplicate_track",
                    track: Some(t.language.clone()),
                    segment: None,
                });
                continue;
            }
            out.extend(self.validate_track(&t.language).unwrap_or_default());
        }
        if let Some(first) = self.tracks.first() {
            let scenes = |t: &Track| {
                t.segments
                    .iter()
                    .map(|s| s.scene_id.clone())
                    .collect::<BTreeSet<_>>()
            };
            let base = scenes(first);
            for t in self.tracks.iter().skip(1) {
                let mine = scenes(t);
                for (code, ids) in [
                    ("scene_extra", mine.difference(&base)),
                    ("scene_missing", base.difference(&mine)),
                ] {
                    for id in ids {
                        out.push(Finding {
                            code,
                            track: Some(t.language.clone()),
                            segment: Some(id.clone()),
                        });
                    }
                }
            }
        }
        out
    }

    pub fn to_json(&self) -> Vec<u8> {
        let mut v = serde_json::to_vec_pretty(self).expect("plain data serializes");
        v.push(b'\n');
        v
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, VideoError> {
        #[derive(Deserialize)]
        struct Head {
            version: u32,
        }
        let head: Head = serde_json::from_slice(bytes)
            .map_err(|_| VideoError::invalid(codes::PROJECT_INVALID))?;
        if head.version > PROJECT_VERSION {
            return Err(VideoError::invalid(codes::PROJECT_TOO_NEW));
        }
        let p: Self = serde_json::from_slice(bytes)
            .map_err(|_| VideoError::invalid(codes::PROJECT_INVALID))?;
        p.settings.check()?;
        if p.tracks.iter().map(|t| t.segments.len()).sum::<usize>() > MAX_SEGMENTS {
            return Err(VideoError::invalid(codes::PROJECT_INVALID));
        }
        Ok(p)
    }

    pub fn path(dir: &Path) -> PathBuf {
        dir.join(PROJECT_FILE)
    }

    /// Reads `video.json` of a project directory.
    pub fn load(dir: &Path) -> Result<Self, VideoError> {
        let path = Self::path(dir);
        let meta = fs::metadata(&path).map_err(|_| VideoError::invalid(codes::PROJECT_MISSING))?;
        if !meta.is_file() || meta.len() > MAX_PROJECT_BYTES {
            return Err(VideoError::invalid(codes::PROJECT_INVALID));
        }
        Self::parse(&fs::read(path)?)
    }

    /// Writes `video.json` atomically: a reader or a crash sees the old or the new file.
    pub fn save(&self, dir: &Path) -> Result<(), VideoError> {
        fs::create_dir_all(dir)?;
        let mut staged = tempfile::Builder::new()
            .prefix(".video-")
            .suffix(".nifelheim-tmp")
            .tempfile_in(dir)?;
        staged.write_all(&self.to_json())?;
        staged.as_file().sync_all()?;
        staged
            .persist(Self::path(dir))
            .map_err(|e| VideoError::from(e.error))?;
        Ok(())
    }
}
