//! Speech for the segments: the [`Synthesizer`] contract (a model behind it, a fake in tests),
//! rendering of takes, retiming of a take and the assembly of the speaker track on the time
//! base of the video. Everything here that touches a model is a trait; nothing was checked
//! against a real model.

use std::{
    fmt,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

use nifelheim_audio::{AudioBuffer, Samples, read_wav, time_stretch, write_wav};
use nifelheim_domain::{AssetId, SafePath};
use serde::Serialize;

use crate::{
    Piece, PieceKind, Retime, RetimeLimits, Take, Track, VideoError, VideoProject, codes,
    model::{digest, hex},
    retime::cut_pauses,
    text::{TextPiece, parse_text},
};

/// What the synthesizer is asked to speak. The text is user content: redacted from `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct SynthRequest {
    pub text: String,
    pub language: String,
    pub voice: Option<String>,
    pub model: Option<String>,
}

impl fmt::Debug for SynthRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SynthRequest")
            .field("language", &self.language)
            .field("text_chars", &self.text.chars().count())
            .finish_non_exhaustive()
    }
}

/// Text in, speech out. Plain speech only: pauses are handled around it.
pub trait Synthesizer: Send + Sync {
    fn synthesize(
        &self,
        request: SynthRequest,
    ) -> impl std::future::Future<Output = Result<AudioBuffer, VideoError>> + Send;
}

impl<T: Synthesizer> Synthesizer for &T {
    async fn synthesize(&self, request: SynthRequest) -> Result<AudioBuffer, VideoError> {
        (**self).synthesize(request).await
    }
}

/// Deterministic synthesizer for tests: a tone whose length follows the text and whose pitch
/// follows the voice. Says nothing about a real model.
pub struct FakeSynth {
    ms_per_char: u64,
    rate: u32,
    calls: AtomicUsize,
}

impl FakeSynth {
    pub fn new(ms_per_char: u64) -> Self {
        Self {
            ms_per_char,
            rate: 24_000,
            calls: AtomicUsize::new(0),
        }
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Synthesizer for FakeSynth {
    async fn synthesize(&self, request: SynthRequest) -> Result<AudioBuffer, VideoError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if request.text.trim().is_empty() {
            return Err(VideoError::invalid(codes::TEXT_EMPTY));
        }
        let ms = request.text.chars().count() as u64 * self.ms_per_char;
        let frames = u64::from(self.rate) * ms / 1000;
        let seed = digest(&[request.voice.as_deref().unwrap_or(""), &request.text]);
        let pitch = 120.0 + f32::from(u8::from_str_radix(&seed[..2], 16).unwrap_or(0)) / 2.0;
        let samples = (0..frames)
            .map(|i| {
                let t = i as f32 / self.rate as f32;
                ((2.0 * std::f32::consts::PI * pitch * t).sin() * 0.3 * 32_767.0) as i16
            })
            .collect();
        Ok(AudioBuffer {
            sample_rate: self.rate,
            channels: 1,
            samples: Samples::Pcm16(samples),
        })
    }
}

/// Mono samples in [-1, 1].
pub fn to_mono_f32(buffer: &AudioBuffer) -> Vec<f32> {
    let ch = usize::from(buffer.channels.max(1));
    let all: Vec<f32> = match &buffer.samples {
        Samples::Pcm16(v) => v.iter().map(|s| f32::from(*s) / 32_768.0).collect(),
        Samples::Float32(v) => v.clone(),
    };
    if ch == 1 {
        return all;
    }
    all.chunks(ch)
        .map(|c| c.iter().sum::<f32>() / ch as f32)
        .collect()
}

pub fn to_pcm16(samples: &[f32], rate: u32) -> AudioBuffer {
    AudioBuffer {
        sample_rate: rate,
        channels: 1,
        samples: Samples::Pcm16(
            samples
                .iter()
                .map(|s| (s.clamp(-1.0, 1.0) * 32_767.0).round() as i16)
                .collect(),
        ),
    }
}

fn frames_of(ms: u64, rate: u32) -> u64 {
    (u128::from(ms) * u128::from(rate) / 1000) as u64
}

fn ms_of(frames: u64, rate: u32) -> u64 {
    (u128::from(frames) * 1000 / u128::from(rate.max(1))) as u64
}

/// Speech of one text: passages from the synthesizer, silence for explicit pauses.
pub struct SegmentAudio {
    pub rate: u32,
    pub samples: Vec<f32>,
    pub pieces: Vec<Piece>,
}

pub async fn synthesize_text<S: Synthesizer>(
    synth: &S,
    text: &str,
    language: &str,
    voice: Option<&str>,
    model: Option<&str>,
) -> Result<SegmentAudio, VideoError> {
    let mut parts: Vec<Result<Vec<f32>, u64>> = Vec::new();
    let mut rate = None;
    for piece in parse_text(text) {
        match piece {
            TextPiece::Speech(t) => {
                let buf = synth
                    .synthesize(SynthRequest {
                        text: t,
                        language: language.to_owned(),
                        voice: voice.map(str::to_owned),
                        model: model.map(str::to_owned),
                    })
                    .await?;
                if rate.is_some_and(|r| r != buf.sample_rate) || buf.sample_rate == 0 {
                    return Err(VideoError::failure(codes::RATE_MISMATCH));
                }
                rate = Some(buf.sample_rate);
                parts.push(Ok(to_mono_f32(&buf)));
            }
            TextPiece::Pause(ms) => parts.push(Err(ms)),
        }
    }
    let rate = rate.ok_or_else(|| VideoError::invalid(codes::TEXT_EMPTY))?;
    let (mut samples, mut pieces) = (Vec::new(), Vec::new());
    for p in parts {
        match p {
            Ok(s) => {
                pieces.push(Piece {
                    kind: PieceKind::Speech,
                    frames: s.len() as u64,
                });
                samples.extend(s);
            }
            Err(ms) => {
                let frames = frames_of(ms, rate);
                pieces.push(Piece {
                    kind: PieceKind::Pause,
                    frames,
                });
                samples.resize(samples.len() + frames as usize, 0.0);
            }
        }
    }
    Ok(SegmentAudio {
        rate,
        samples,
        pieces,
    })
}

/// A take as it plays on the timeline: pauses cut and tempo applied as the retiming says.
/// Tempo goes through ffmpeg (`atempo`, pitch kept); without a tempo change no program runs.
pub fn shape(
    audio: &[f32],
    rate: u32,
    pieces: &[Piece],
    retime: Option<&Retime>,
    limits: &RetimeLimits,
) -> Result<Vec<f32>, VideoError> {
    let Some(r) = retime else {
        return Ok(audio.to_vec());
    };
    let pauses: Vec<u64> = pieces
        .iter()
        .filter(|p| p.kind == PieceKind::Pause)
        .map(|p| ms_of(p.frames, rate))
        .collect();
    let new_pauses = cut_pauses(&pauses, limits.min_pause_ms, r.pause_cut_ms);
    let mut out = Vec::with_capacity(audio.len());
    let (mut at, mut pause_i) = (0usize, 0usize);
    for (i, p) in pieces.iter().enumerate() {
        let end = if i + 1 == pieces.len() {
            audio.len()
        } else {
            (at + p.frames as usize).min(audio.len())
        };
        match p.kind {
            PieceKind::Speech => out.extend_from_slice(&audio[at..end]),
            PieceKind::Pause => {
                if new_pauses[pause_i] == pauses[pause_i] {
                    out.extend_from_slice(&audio[at..end]);
                } else {
                    out.resize(
                        out.len() + frames_of(new_pauses[pause_i], rate) as usize,
                        0.0,
                    );
                }
                pause_i += 1;
            }
        }
        at = end;
    }
    if r.tempo_permille == 1000 {
        return Ok(out);
    }
    let buf = AudioBuffer {
        sample_rate: rate,
        channels: 1,
        samples: Samples::Float32(out),
    };
    Ok(to_mono_f32(&time_stretch(&buf, r.tempo_permille)?))
}

/// What a render run did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderOutcome {
    pub rendered: Vec<String>,
    /// Segments whose take was current already.
    pub fresh: Vec<String>,
}

impl VideoProject {
    /// Stores a take for a segment only if it still belongs to the segment's current speech
    /// (text, voice, model). A late result for an old text is dropped (`stale_result`) and
    /// never replaces the current choice (operating-modes.md).
    pub fn store_take(
        &mut self,
        language: &str,
        segment: &str,
        take: Take,
    ) -> Result<(), VideoError> {
        let t = self.track(language)?;
        let s = t
            .segment(segment)
            .ok_or_else(|| VideoError::invalid(codes::UNKNOWN_SEGMENT))?;
        if s.speech_fp(t) != take.speech_fp {
            return Err(VideoError::invalid(codes::STALE_RESULT));
        }
        self.segment_mut(language, segment)?.take = Some(take);
        self.revision += 1;
        Ok(())
    }
}

/// Renders the speech of every segment of a track that has no current take. Takes are WAV
/// files named by the hash of what they depend on, below `dir/takes`; the project is changed
/// in memory, the caller saves it. Segments with a current take are not touched.
pub async fn render_takes<S: Synthesizer>(
    project: &mut VideoProject,
    dir: &Path,
    language: &str,
    synth: &S,
) -> Result<RenderOutcome, VideoError> {
    let t = project.track(language)?;
    struct Todo {
        id: String,
        text: String,
        fp: String,
        voice: Option<String>,
        model: Option<String>,
        current: bool,
    }
    let todo: Vec<Todo> = t
        .segments
        .iter()
        .map(|s| {
            let p = t.speakers.get(&s.speaker);
            Todo {
                id: s.id.clone(),
                text: s.text.clone(),
                fp: s.speech_fp(t),
                voice: p.and_then(|p| p.voice.clone()),
                model: p.and_then(|p| p.model.clone()),
                // A take counts only while its file is still there.
                current: s.valid_take(t).is_some_and(|k| {
                    SafePath::new(k.relative_path()).is_ok_and(|rel| read_wav(dir, &rel).is_ok())
                }),
            }
        })
        .collect();
    let mut out = RenderOutcome::default();
    for Todo {
        id,
        text,
        fp,
        voice,
        model,
        current,
    } in todo
    {
        if current {
            out.fresh.push(id);
            continue;
        }
        let audio =
            synthesize_text(synth, &text, language, voice.as_deref(), model.as_deref()).await?;
        let rel = SafePath::new(format!("{}/{fp}.wav", crate::TAKES_DIR))
            .map_err(|_| VideoError::failure(codes::IO_ERROR))?;
        let asset = write_wav(
            dir,
            AssetId::new(),
            &rel,
            &to_pcm16(&audio.samples, audio.rate),
        )?;
        let take = Take {
            speech_fp: fp,
            sha256: asset.sha256,
            sample_rate: audio.rate,
            pieces: audio.pieces,
        };
        // The text may have changed while the speech was made; then the result is dropped.
        match project.store_take(language, &id, take) {
            Ok(()) => out.rendered.push(id),
            Err(e) if e.code() == codes::STALE_RESULT => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

/// The speaker track of a language: every segment's take, retimed as the segment says and
/// placed at its start, on a time base that ends with the video. Mono, 16 bit.
pub fn assemble_speech(
    project: &VideoProject,
    dir: &Path,
    language: &str,
) -> Result<AudioBuffer, VideoError> {
    let t: &Track = project.track(language)?;
    let mut rate = None;
    let mut placed = Vec::new();
    for s in &t.segments {
        let take = s
            .valid_take(t)
            .ok_or_else(|| VideoError::invalid(codes::SPEECH_MISSING))?;
        if rate.is_some_and(|r| r != take.sample_rate) {
            return Err(VideoError::failure(codes::RATE_MISMATCH));
        }
        rate = Some(take.sample_rate);
        let rel = SafePath::new(take.relative_path())
            .map_err(|_| VideoError::failure(codes::IO_ERROR))?;
        let wav = read_wav(dir, &rel)?;
        if wav.sample_rate != take.sample_rate {
            return Err(VideoError::failure(codes::RATE_MISMATCH));
        }
        let shaped = shape(
            &to_mono_f32(&wav),
            take.sample_rate,
            &take.pieces,
            s.retime.as_ref(),
            &project.settings.limits,
        )?;
        placed.push((frames_of(s.start_ms, take.sample_rate) as usize, shaped));
    }
    let rate = rate.ok_or_else(|| VideoError::invalid(codes::SPEECH_MISSING))?;
    let total = frames_of(project.media.duration_ms, rate) as usize;
    let mut mix = vec![0.0f32; total];
    for (at, samples) in placed {
        for (i, s) in samples.iter().enumerate() {
            if let Some(slot) = mix.get_mut(at + i) {
                *slot += s;
            }
        }
    }
    Ok(to_pcm16(&mix, rate))
}

/// SHA-256 of an assembled track (its WAV bytes), for tests and reports.
pub fn buffer_sha256(buffer: &AudioBuffer) -> Result<String, VideoError> {
    use sha2::{Digest, Sha256};
    Ok(hex(&Sha256::digest(nifelheim_audio::encode_wav(buffer)?)))
}
