//! Speech recognition contract of nifelheim (ADR 0008): the [`Transcriber`] trait,
//! a versioned worker protocol over line-delimited JSON, the adapter for the local
//! `whisper-cli` (whisper.cpp) and a fake for tests.
//!
//! Used for the automatic quality check of generated speech (`ASR-01`, `QA-02`) and as the
//! optional transcript of voice references (`VOI-02`). Everything is local and offline: a
//! missing model is the error `model_missing`, nothing is downloaded. Audio, paths and
//! recognized text never appear in errors or `Debug` output (NFR-08).
//!
//! ADR 0012 adds the transcription studio contract on top: the editable
//! [`TranscriptDoc`] with validated editing operations, language choice, SRT/VTT export with
//! parsers for the read-back check, the hand-over structure for video timelines, audio
//! extraction from video with the system `ffmpeg` and an optional diarizer trait.

mod diarize;
mod doc;
mod error;
mod extract;
mod fake;
mod protocol;
mod segment;
mod studio;
mod subtitle;
mod timeline;
mod transcriber;
mod types;
mod whisper_cpp;
mod worker;

pub use diarize::{Diarizer, FakeDiarizer, SpeakerTurn, assign_speakers};
pub use doc::{
    DocSegment, EditCode, EditError, Finding, MAX_TRANSCRIPT_BYTES, MIN_SEGMENT_MS,
    TRANSCRIPT_DOC_VERSION, TranscriptDoc, is_language_code,
};
pub use error::{TranscribeError, codes};
pub use extract::{Extracted, extract_audio, extract_codes, ffmpeg_available, wav_duration_ms};
pub use fake::FakeTranscriber;
pub use protocol::{
    HostMessage, MAX_LINE_BYTES, PROTOCOL_VERSION, WorkerMessage, decode_line, encode_line,
};
pub use segment::{parse_silencedetect, plan_pieces};
pub use studio::{LanguageChoice, transcribe_doc};
pub use subtitle::{
    Cue, CueProblem, SubtitleError, SubtitleFormat, check_cues, export as export_subtitles,
    parse_srt, parse_vtt,
};
pub use timeline::{
    FrameRate, SourceKind, TIMELINE_VERSION, TimelineCue, TimelineError, TimelineHandoff,
    TimelineSource,
};
pub use transcriber::Transcriber;
pub use types::{TranscribeRequest, Transcript, TranscriptSegment};
pub use whisper_cpp::{WhisperCpp, parse_output};
pub use worker::{ProcessTranscriber, WorkerClient, WorkerConfig, serve};
