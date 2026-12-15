//! Video production of nifelheim (ADR 0013): media probe, timeline of segments with
//! start, target end, speaker and scene id, time budget and overlength conflicts, controlled
//! and reversible retiming, language tracks that share scene ids, subtitle sync, the render
//! plan and export, the operating modes *Automatik* and *Bearbeiten* on one persisted
//! project, and the script interface `speak` for the video workshop.
//!
//! Everything that needs a model is a trait ([`Synthesizer`], [`Translator`], the recognizer of
//! `nifelheim-transcribe`) and is tested with fakes; nothing here was checked against a real
//! model. Script text, paths and audio never appear in errors or `Debug` output (NFR-08).

mod budget;
mod edit;
mod error;
mod export;
mod import;
mod model;
mod modes;
mod plain;
mod plan;
mod probe;
mod rate;
mod retime;
mod script;
mod speak;
mod speech;
mod subtitles;
mod text;
mod translate;

pub use budget::{
    Basis, BudgetRow, Conflict, ConflictKind, DEFAULT_UNDERFILL_PERCENT, Need, Notice, NoticeScope,
    budget_rows, conflicts, need_in, need_of, review_id, underfilled,
};
pub use edit::Reconcile;
pub use error::{ErrorDetail, VideoError, codes};
pub use export::{
    AUDIO_RATES, AudioTargets, ExportReport, ExportTargets, ExportedFile, SpeakerLoudness,
    TIMING_VERSION, VerifyReport, export, export_languages, export_with, verify_mp4,
    verify_mp4_tracks,
};
pub use import::{
    import_with_audio, project_from_script, project_from_text, project_from_transcript,
};
pub use model::{
    Finding, MAX_PROJECT_BYTES, MAX_SEGMENT_CHARS, MAX_SEGMENTS, MediaMeta, MixSettings, Mode,
    PROJECT_FILE, PROJECT_VERSION, Piece, PieceKind, Proposal, Retime, RetimeLimits, ReviewItem,
    Segment, Selection, Settings, SpeakerProfile, SpeechRate, TAKES_DIR, Take, Track,
    TranslationRecord, VideoProject, digest, file_sha256,
};
pub use modes::{AutomaticReport, EditTarget, SUBTITLES_DIR, automatic, write_subtitles};
pub use plain::{
    CodeMode, DEFAULT_LEAD_IN_MS, DEFAULT_TAIL_MS, TIMING_HINT, TakeFit, TextImport, TextOptions,
    TextWarning, TimingNote, lines_from_text, split_sentences,
};
pub use plan::{
    Blocker, PLAN_VERSION, PlanItem, RenderPlan, TakeState, render_plan, render_plan_with,
};
pub use probe::{
    AudioStreamInfo, COPYABLE_VIDEO_CODECS, Container, MediaInfo, VideoStreamInfo,
    ffprobe_available, parse_probe, probe,
};
pub use rate::{RateSample, measure_rate, measure_rates};
pub use retime::{RetimePlan, cut_pauses, max_cut, plan_retime};
pub use script::{
    MAX_SCRIPT_BYTES, ScriptLine, build_segments, detect_format, format_time, parse_markdown,
    parse_script, parse_subtitles, parse_time, to_markdown,
};
pub use speak::{
    LimitsRequest, REQUEST_SCHEMA, RESULT_SCHEMA, SPEAK_VERSION, SpeakRequest, SpeakResult,
    SpeakSegment, SpeakSegmentResult, SpeakStatus, speak,
};
pub use speech::{
    FakeSynth, RenderOutcome, SegmentAudio, SynthRequest, Synthesizer, assemble_speech,
    buffer_sha256, render_takes, shape, synthesize_text, to_mono_f32, to_pcm16,
};
pub use subtitles::{Subtitles, subtitle_doc, subtitle_files};
pub use text::{MAX_PAUSE_MS, TextPiece, parse_text, spoken_text};
pub use translate::{
    Consent, Disclosure, EngineKind, FakeTranslator, TranslateRequest, Translator, disclosure,
    translate_track,
};
