//! Audiobook production in the core (ADR 0010): render plan from the project's
//! casting, voice library and dictionary; resumable rendering through the engine with the
//! automatic quality check; release states; mastering and export with the export gate.
//!
//! The segment state lives in the project (`audiobook/state.json`), not in the job table: a
//! killed run is continued by the next one. Findings and reports carry ids and codes, never
//! manuscript text (NFR-08).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use nifelheim_audio::{
    AudioBuffer, BookMeta, ChapterMark, ChapterTrack, LoudnessMeter, LoudnessTarget, MasterFormat,
    MasterReport, PcmHasher, StreamingWav, TrimPolicy, apply_gain, encode_wav, encoder_version,
    export_chapter_mp3, export_flac_tagged, export_m4a_chaptered, export_m4b, measure_encoded,
    peak_envelope_wav, plan_gain, read_wav, silence_frames, summarize_wav,
};
pub use nifelheim_audiobook::{
    Blocker, BlockerCode, MontageOptions, ReleaseState, RenderPlan, RunOptions, RunReport,
    SegmentStatus,
};
use nifelheim_audiobook::{
    Casting, ChapterSpan, Checker, DEFAULT_OUTPUT_SAMPLE_RATE, DELAY_MEASURED, DELAY_NOT_MEASURED,
    EncoderInfo, Item, Mode, NodeKind, OUTPUT_SAMPLE_RATES, OutputRef, Peaks, RenderInput,
    SegmentStore, SoundPlan, SourceRef, SpeechNode, StyleCue, Synth, SynthError, TIMEMAP_FILE,
    Target, Timemap, TimemapFinding, assemble_chapter, assemble_chapter_timed, build_render_plan,
    chapter_items, export_blockers_with, measure_groups, model_key, output_format,
    resampled_segments, run_nodes, status,
};
use nifelheim_domain::{
    AssetId, Capability, ErrorClass, JobId, ModelRef, ProjectId, SafePath, VoiceId,
};
use nifelheim_engine::{CancellationToken, Engine, GenerateRequest, ensure_within};
use nifelheim_models::{Compatibility, Manifest, check_compatibility};
use nifelheim_onml::Document;
use nifelheim_project::sha256_hex;
use nifelheim_quality::Finding;
pub use nifelheim_quality::{
    AsrLimits, ListeningRating, QualityReport, RetryPolicy, SignalLimits, Verdict,
};
use nifelheim_transcribe::{TranscribeRequest, Transcriber};
use serde::Serialize;

use crate::{
    Core, CoreError, Event, STAGING_DIR,
    fsutil::resolve,
    pronunciation,
    voices::{ProductionVoice, TranscriptSource},
};

mod anomalies;
pub use anomalies::{
    Anomaly, AnomalyKind, AnomalyParams, SegmentInput, SegmentStats, Severity as AnomalySeverity,
    detect as detect_anomalies, segment_stats,
};
mod check;
pub use check::{
    CHECK_PROFILE_FILE, CHECK_RELEASES_FILE, CheckRelease, CheckReport, CheckRequest, ProfileInfo,
    TranscriptStatus,
};
mod peaks;
pub use peaks::{SegmentPeaks, SegmentPeaksEntry, VersionLength};

fn blocking_err(_: tokio::task::JoinError) -> CoreError {
    CoreError::InvalidInput("task")
}

/// Settings of one render run.
#[derive(Clone)]
pub struct RenderRequest {
    pub run: RunOptions,
    pub signal: SignalLimits,
    pub asr: AsrLimits,
    pub montage: MontageOptions,
    /// Set from another task (Ctrl-C) to end the run at the next segment boundary.
    pub stop: Arc<AtomicBool>,
    /// Consent to download missing models of this run from the configured source.
    /// Without it (and without a permanent permission for the source) a missing model puts its
    /// parts in the state `awaiting_model` and no network access happens.
    pub allow_download: bool,
    /// Voice only these speech segments, in this order (a pass). `None`: everything the plan
    /// needs, in plot order.
    pub only: Option<Vec<String>>,
    /// Name of the pass for progress events.
    pub pass: Option<String>,
    /// Who renders. An agent leaves approved parts alone (they are skipped, and naming one in
    /// `allow_replace` or `rerender` is refused with `approved_locked`) unless the lock was
    /// lifted; the default is an agent (fail closed), a person sets `Actor::human(..)`.
    pub actor: crate::locks::Actor,
}

impl Default for RenderRequest {
    fn default() -> Self {
        Self {
            run: RunOptions::default(),
            signal: SignalLimits::default(),
            asr: AsrLimits::default(),
            montage: MontageOptions::default(),
            stop: Arc::new(AtomicBool::new(false)),
            allow_download: false,
            only: None,
            pass: None,
            actor: crate::locks::Actor::default(),
        }
    }
}

/// Parts that wait for a model that is not installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AwaitingModel {
    /// `id@revision` as the plan names it.
    pub model: String,
    /// Catalog id of the model; `None` if the catalog does not know it.
    pub model_id: Option<String>,
    /// Download size from the manifest in bytes; `None` if unknown or not cataloged.
    pub size_bytes: Option<u64>,
    /// SPDX identifier of the license from the manifest; `None` if not cataloged.
    pub license: Option<String>,
    /// Where the download would come from (scheme, host, port).
    pub source: String,
    /// Speech segments that wait for it.
    pub segments: Vec<String>,
}

impl AwaitingModel {
    /// What a person needs to decide on the download: size and license from the manifest.
    pub(crate) fn of(
        model: String,
        manifest: Option<&Manifest>,
        source: String,
        segments: Vec<String>,
    ) -> Self {
        Self {
            model,
            model_id: manifest.map(|m| m.id.clone()),
            size_bytes: manifest.and_then(|m| m.size_bytes),
            license: manifest.map(|m| m.license.spdx.clone()),
            source,
            segments,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderOutcome {
    pub plan: RenderPlan,
    /// `None` if the casting findings blocked the run before anything was rendered.
    pub report: Option<RunReport>,
    /// Models that were missing and not permitted to be downloaded: their parts were skipped,
    /// everything else was voiced.
    pub awaiting: Vec<AwaitingModel>,
    /// Approved parts an agent's run left out because they are locked (ADR 0021).
    pub skipped_locked: Vec<String>,
}

/// Status of a book: plan, per-segment states and what blocks the standard export.
#[derive(Debug, Clone, Serialize)]
pub struct BookStatus {
    pub plan: RenderPlan,
    pub segments: Vec<SegmentStatus>,
    pub blockers: Vec<Blocker>,
    pub overrides: usize,
}

/// What to export.
#[derive(Debug, Clone)]
pub struct ExportRequest {
    /// Directory name below `<project>/exports/`; with `out_dir` the stem of the file names
    /// (`<name>.m4b`, ...), reduced to `[A-Za-z0-9._ -]` (see [`safe_export_stem`]).
    pub name: String,
    pub mp3: bool,
    pub m4b: bool,
    pub flac: bool,
    pub m4a: bool,
    pub target: LoudnessTarget,
    pub format: MasterFormat,
    pub trim: TrimPolicy,
    pub montage: MontageOptions,
    pub author: Option<String>,
    pub cover: Option<PathBuf>,
    /// Title tag instead of the document's title.
    pub title: Option<String>,
    /// Series name tag.
    pub series: Option<String>,
    /// Position in the series (needs `series`), 1 to 9999.
    pub series_index: Option<u32>,
    /// Narrator tag.
    pub narrator: Option<String>,
    /// BCP 47 language tag of the book (`de`, `de-DE`); default: the document's language.
    pub language: Option<String>,
    /// Mark the voice as AI generated ([`AI_DISCLOSURE_LABEL`]) in the tags, the time map and
    /// the report. On by default; only a person may switch it off (`actor`).
    pub ai_disclosure: bool,
    /// Output sample rate in Hz: 44100 or 48000 (default 48000). Segments with another rate
    /// are converted in memory; stored versions stay as they are.
    pub sample_rate: u32,
    /// Who exports. The default is an agent (fail closed): it cannot switch the disclosure
    /// off. The Studio and the CLI set a person.
    pub actor: crate::locks::Actor,
    /// Write the files into this existing, absolute folder as `<name>.<ext>` instead of
    /// `<project>/exports/<name>/`. Not a system folder, writable.
    pub out_dir: Option<PathBuf>,
    /// With `out_dir`: replace files that exist (otherwise `output_exists`).
    pub replace_existing: bool,
    /// Export despite open blockers, with this reason; logged (`AUD-05`).
    pub override_reason: Option<String>,
    /// Check profile overlays (file contents) for the export's book check, applied after the
    /// project's `check-profile.json` (ADR 0028).
    pub check_overlays: Vec<String>,
}

/// The disclosure written into the comment tag, the time map and the report.
pub const AI_DISCLOSURE_LABEL: &str = "KI-generierte Sprecherstimme";

impl Default for ExportRequest {
    fn default() -> Self {
        Self {
            name: "export".to_owned(),
            mp3: true,
            m4b: true,
            flac: false,
            m4a: false,
            target: LoudnessTarget::default(),
            format: MasterFormat::Pcm16,
            trim: TrimPolicy::default(),
            montage: MontageOptions::default(),
            author: None,
            cover: None,
            title: None,
            series: None,
            series_index: None,
            narrator: None,
            language: None,
            ai_disclosure: true,
            sample_rate: DEFAULT_OUTPUT_SAMPLE_RATE,
            actor: crate::locks::Actor::default(),
            out_dir: None,
            replace_existing: false,
            override_reason: None,
            check_overlays: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportedFile {
    pub kind: &'static str,
    /// Relative to the project root; with `out_dir` relative to that folder.
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChapterInfo {
    pub chapter: String,
    pub title: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportReport {
    pub plan_montage_id: String,
    pub sample_rate: u32,
    pub loudness: MasterReport,
    pub chapters: Vec<ChapterInfo>,
    pub files: Vec<ExportedFile>,
    /// Blockers that were overridden, with the reason.
    pub overridden: Vec<Blocker>,
    /// Check findings (`<rule>@<scope>`) that were overridden with the same reason.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub overridden_checks: Vec<String>,
    pub override_reason: Option<String>,
    /// The voice is marked as AI generated in the tags and the time map.
    pub ai_disclosure: bool,
    /// Segments whose audio has another sample rate than the book and was converted in
    /// memory when the master was assembled (the stored versions are unchanged).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub resampled_segments: Vec<String>,
    /// Level and sound per leveling group (ADR 0027).
    pub role_levels: Vec<RoleLevel>,
    /// The folder the files were written to (`out_dir`, resolved); not part of
    /// `export-report.json`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out_dir: Option<PathBuf>,
}

/// Level and sound of one leveling group of an export (ADR 0027): `single` for a single
/// narrator reading, else a role id.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RoleLevel {
    pub group: String,
    /// Integrated loudness of the group after filters and tempo, before the gain; `None` if
    /// silent.
    pub measured_lufs: Option<f64>,
    /// Gain brought to the target loudness of the export (0 when silent).
    pub gain_db: f64,
    /// Frames the peak limiter reduced.
    pub limited_frames: u64,
    /// Sound applied per role of the group (only roles with settings).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub sound: BTreeMap<String, nifelheim_audio::RoleSound>,
}

/// Largest gain of one role (dB); a quieter role stays quieter instead of being pushed
/// into the limiter.
const MAX_ROLE_GAIN_DB: f64 = 18.0;

/// Longest text of a role sample, in characters.
pub const ROLE_SAMPLE_MAX_CHARS: usize = 500;

/// The standard sample sentence of a language (primary subtag; English for any other).
fn default_sample(lang: Option<&str>) -> &'static str {
    match lang {
        Some("de") => {
            "Guten Tag, ich bin die Stimme dieser Rolle. So klinge ich, wenn ich dir eine Geschichte erzähle."
        }
        Some("fr") => {
            "Bonjour, je suis la voix de ce rôle. Voilà comment je sonne quand je te raconte une histoire."
        }
        Some("es") => "Hola, soy la voz de este papel. Así sueno cuando te cuento una historia.",
        Some("it") => {
            "Buongiorno, sono la voce di questo ruolo. Ecco come suono quando ti racconto una storia."
        }
        Some("nl") => {
            "Goedendag, ik ben de stem van deze rol. Zo klink ik als ik je een verhaal vertel."
        }
        Some("pt") => {
            "Olá, eu sou a voz deste papel. É assim que eu soo quando te conto uma história."
        }
        _ => "Hello, I am the voice of this role. This is how I sound when I tell you a story.",
    }
}

fn language_of(doc: &Document) -> Option<String> {
    doc.lang
        .split('-')
        .next()
        .filter(|l| !l.is_empty())
        .map(str::to_lowercase)
}

fn manifest_revision(m: &Manifest) -> String {
    let files: Vec<String> = m
        .files
        .iter()
        .map(|f| format!("{}:{}", f.path, f.sha256.as_deref().unwrap_or("-")))
        .collect();
    sha256_hex(files.join("\n").as_bytes())
}

/// Every model the casting names (the default and the role models), by `id@revision`.
pub(crate) fn casting_models(casting: &Casting) -> BTreeMap<String, ModelRef> {
    casting
        .model
        .iter()
        .chain(
            casting
                .role_models
                .values()
                .filter_map(|r| r.model.as_ref()),
        )
        .map(|m| (model_key(m), m.clone()))
        .collect()
}

pub(crate) struct EngineSynth<'a, E: Engine> {
    pub(crate) engine: &'a E,
    pub(crate) data_dir: &'a Path,
    /// The model of calls that name none.
    pub(crate) model: ModelRef,
    /// The models of the casting by `id@revision`: a speech node is spoken with the one it names.
    pub(crate) models: BTreeMap<String, ModelRef>,
    pub(crate) voices: BTreeMap<VoiceId, ProductionVoice>,
    pub(crate) staging: SafePath,
}

impl<E: Engine> EngineSynth<'_, E> {
    /// Speaks `text` with `voice` and the default model.
    pub(crate) async fn synth_text(
        &self,
        text: &str,
        voice_id: Option<VoiceId>,
    ) -> Result<AudioBuffer, SynthError> {
        self.synth_with(&self.model, text, voice_id, None).await
    }

    /// Speaks `text` with `voice` and `model` (one engine call, the output read back and
    /// removed). `cue` is the ONML standard style and intensity for a model with an inline
    /// style cue, `None` for any other call.
    pub(crate) async fn synth_with(
        &self,
        model: &ModelRef,
        text: &str,
        voice_id: Option<VoiceId>,
        cue: Option<&StyleCue>,
    ) -> Result<AudioBuffer, SynthError> {
        let fail = |code: &str, retryable: bool| SynthError {
            code: code.to_owned(),
            retryable,
        };
        let voice = voice_id.and_then(|v| self.voices.get(&v));
        let request = GenerateRequest {
            job_id: JobId::new(),
            model: model.clone(),
            capability: Capability::Tts,
            text: text.to_owned(),
            voice: voice_id,
            reference_audio_path: voice.and_then(|v| v.reference_audio_path.clone()),
            reference_text: voice.and_then(|v| v.reference_text.clone()),
            voice_design_prompt: voice.and_then(|v| v.voice_design_prompt.clone()),
            speaker: None,
            style: cue.map(|c| c.style.clone()),
            style_intensity: cue.map(|c| c.intensity),
            output_dir: self.staging.clone(),
        };
        let out = self
            .engine
            .generate(request, CancellationToken::new(), None)
            .await
            .map_err(|e| {
                fail(
                    e.code(),
                    e.retryable() && e.class() != ErrorClass::Cancelled,
                )
            })?;
        ensure_within(&self.staging, &out.audio_path).map_err(|e| fail(e.code(), false))?;
        let buffer =
            read_wav(self.data_dir, &out.audio_path).map_err(|_| fail("output_invalid", true))?;
        let _ = std::fs::remove_file(resolve(self.data_dir, &out.audio_path));
        if buffer.sample_rate != out.meta.sample_rate || buffer.channels != out.meta.channels {
            return Err(fail("output_mismatch", true));
        }
        Ok(buffer)
    }
}

impl<E: Engine> Synth for EngineSynth<'_, E> {
    async fn synthesize(&self, node: &SpeechNode) -> Result<AudioBuffer, SynthError> {
        let model = self.models.get(&node.model_revision).unwrap_or(&self.model);
        self.synth_with(
            model,
            &node.speech_text,
            node.voice,
            node.style_cue.as_ref(),
        )
        .await
    }
}

struct CoreChecker<'a, T: Transcriber> {
    asr: Option<&'a T>,
    language: Option<String>,
    signal: SignalLimits,
    asr_limits: AsrLimits,
    scratch: PathBuf,
}

impl<T: Transcriber> Checker for CoreChecker<'_, T> {
    async fn check(&self, node: &SpeechNode, audio: &AudioBuffer) -> QualityReport {
        let mut transcript = None;
        let mut asr_failed = false;
        if let Some(asr) = self.asr {
            let path = self.scratch.join(format!("{}.wav", node.segment));
            let written = std::fs::create_dir_all(&self.scratch)
                .ok()
                .and_then(|()| encode_wav(audio).ok())
                .and_then(|wav| std::fs::write(&path, wav).ok());
            if written.is_some() {
                match asr
                    .transcribe(TranscribeRequest::new(&path, self.language.as_deref()))
                    .await
                {
                    Ok(t) => transcript = Some(t.text()),
                    Err(_) => asr_failed = true,
                }
            } else {
                asr_failed = true;
            }
            let _ = std::fs::remove_file(&path);
        }
        let mut report = QualityReport::assess(
            &node.segment,
            audio,
            Some(node.speech_text.chars().count()),
            &node.speech_text,
            transcript.as_deref(),
            &self.signal,
            &self.asr_limits,
        );
        if asr_failed {
            report.findings.push(Finding::asr_failed());
        }
        report
    }
}

impl<E: Engine + 'static> Core<E> {
    /// The render plan for `casting` and `doc`: voices and their rights from the library, model
    /// capabilities from the catalog, the dictionary (global and, with a project, the project's)
    /// applied to the spoken text. `casting` need not be the stored one (dry run from a file).
    pub async fn render_plan_for(
        &self,
        casting: &nifelheim_audiobook::Casting,
        doc: &Document,
        project: Option<ProjectId>,
        montage: MontageOptions,
    ) -> Result<RenderPlan, CoreError> {
        let ids: BTreeSet<VoiceId> = casting
            .single_voice
            .iter()
            .chain(casting.voices.values())
            .copied()
            .collect();
        let voices = self.voice_statuses(ids).await?;
        let supports = self.supports_of(casting);
        let manifest_revs: BTreeMap<String, String> = casting_models(casting)
            .into_iter()
            .filter_map(|(key, m)| Some((key, manifest_revision(&self.manifest_of(&m)?))))
            .collect();
        let rules = self.pronunciation_rules(project).await?;
        let normalize = |t: &str| pronunciation::apply(t, &rules).text;
        Ok(build_render_plan(&RenderInput {
            doc,
            casting,
            voices: &voices,
            supports: &supports,
            normalize: &normalize,
            manifest_revisions: &manifest_revs,
            montage,
        }))
    }

    /// The model is cataloged, can speak, may run on this machine and is installed intact
    /// (checked before any engine call).
    pub(crate) async fn ensure_model_ready(&self, model: &ModelRef) -> Result<(), CoreError> {
        let inner = &self.inner;
        let manifest = self
            .manifest_of(model)
            .ok_or(CoreError::NotFound("model"))?;
        if !manifest.capabilities.contains(&Capability::Tts) {
            return Err(
                nifelheim_domain::DomainError::UnsupportedCapability(Capability::Tts).into(),
            );
        }
        if let Compatibility::Blocked(reason) = check_compatibility(
            &manifest,
            &*inner.config.memory_probe,
            inner.config.license_mode,
        ) {
            return Err(CoreError::ModelBlocked(reason));
        }
        if !inner.is_installed(&manifest).await {
            return Err(CoreError::NotFound("model files"));
        }
        Ok(())
    }

    pub(crate) fn manifest_of(&self, model: &ModelRef) -> Option<Manifest> {
        self.inner
            .registry
            .list()
            .iter()
            .find(|m| m.model_ref().ok().as_ref() == Some(model))
            .cloned()
    }

    /// The render plan of a project (stored casting).
    pub async fn audiobook_plan(
        &self,
        project: ProjectId,
        doc: &Document,
        montage: MontageOptions,
    ) -> Result<RenderPlan, CoreError> {
        let casting = self.casting(project).await?;
        self.render_plan_for(&casting, doc, Some(project), montage)
            .await
    }

    async fn open_store(&self, root: PathBuf) -> Result<SegmentStore, CoreError> {
        tokio::task::spawn_blocking(move || SegmentStore::open(&root))
            .await
            .map_err(blocking_err)?
            .map_err(CoreError::from)
    }

    /// Runs `f` on the project's segment store off the async threads.
    async fn with_store<R: Send + 'static>(
        &self,
        project: ProjectId,
        f: impl FnOnce(&mut SegmentStore) -> Result<R, CoreError> + Send + 'static,
    ) -> Result<R, CoreError> {
        let root = self.open_project(project).await?.root;
        tokio::task::spawn_blocking(move || {
            let mut store = SegmentStore::open(&root)?;
            f(&mut store)
        })
        .await
        .map_err(blocking_err)?
    }

    /// Renders what the plan needs and nothing else (`BOOK-04`, `BOOK-05`): fresh versions are
    /// reused, released segments are not replaced without permission, a finished segment
    /// survives a crash. With `request.run.quality_check` every new version is checked (signal
    /// checks, and with `asr` the comparison with the transcript) and faulty ones are rendered
    /// again within the retry limit.
    pub async fn audiobook_render<T: Transcriber>(
        &self,
        project: ProjectId,
        doc: &Document,
        request: &RenderRequest,
        asr: Option<&T>,
    ) -> Result<RenderOutcome, CoreError> {
        let inner = &self.inner;
        let root = self.open_project(project).await?.root;
        let plan = self.audiobook_plan(project, doc, request.montage).await?;
        if !plan.ready() {
            return Ok(RenderOutcome {
                plan,
                report: None,
                awaiting: Vec::new(),
                skipped_locked: Vec::new(),
            });
        }
        let casting = self.casting(project).await?;
        let models = casting_models(&casting);
        let default_model = casting
            .model
            .clone()
            .ok_or(CoreError::InvalidInput("model"))?;
        let wanted: Vec<SpeechNode> = match &request.only {
            None => plan.speech_nodes().cloned().collect(),
            Some(order) => {
                let by_id: BTreeMap<&str, &SpeechNode> = plan
                    .speech_nodes()
                    .map(|n| (n.segment.as_str(), n))
                    .collect();
                order
                    .iter()
                    .filter_map(|id| by_id.get(id.as_str()).map(|n| (*n).clone()))
                    .collect()
            }
        };
        // Approved parts are locked for an agent; a lifted lock lets it replace them (ADR 0021).
        let mut run_options = request.run.clone();
        let mut skipped_locked = Vec::new();
        let wanted = if request.actor.is_human() {
            wanted
        } else {
            let policy = self
                .render_policy(
                    project,
                    &request.actor,
                    &wanted,
                    &request.run.allow_replace,
                    request.only.as_deref(),
                    &request.run.rerender,
                )
                .await?;
            run_options.allow_replace.extend(policy.replace);
            skipped_locked = policy.skipped_locked;
            wanted
                .into_iter()
                .filter(|n| !skipped_locked.contains(&n.segment))
                .collect()
        };
        // Rights check for every voice before any engine call (VOI-03, SEC-05).
        let mut voices = BTreeMap::new();
        for v in wanted
            .iter()
            .filter_map(|n| n.voice)
            .collect::<BTreeSet<_>>()
        {
            voices.insert(v, inner.production_voice(v).await?);
        }
        // One group per model, in the order the plan names the models: one load and unload each.
        let mut groups: Vec<(String, Vec<SpeechNode>)> = Vec::new();
        for key in &plan.models {
            let nodes: Vec<SpeechNode> = wanted
                .iter()
                .filter(|n| &n.model_revision == key)
                .cloned()
                .collect();
            if !nodes.is_empty() {
                groups.push((key.clone(), nodes));
            }
        }
        // Which groups can run: the model is installed, or the download is permitted.
        let source = self.model_source();
        let permitted = request.allow_download || self.download_permitted(&source).await?;
        let mut awaiting = Vec::new();
        let mut ready: Vec<(ModelRef, Vec<SpeechNode>)> = Vec::new();
        for (key, nodes) in groups {
            let model = models
                .get(&key)
                .cloned()
                .unwrap_or_else(|| default_model.clone());
            match self.ensure_model_ready(&model).await {
                Ok(()) => ready.push((model, nodes)),
                Err(CoreError::NotFound("model files")) => {
                    let manifest = self.manifest_of(&model);
                    if permitted && let Some(m) = &manifest {
                        self.install_model(&m.id).await?;
                        self.ensure_model_ready(&model).await?;
                        ready.push((model, nodes));
                    } else {
                        inner.bus.emit(Event::ProductionAwaitingModel {
                            project_id: project,
                            model: key.clone(),
                        });
                        awaiting.push(AwaitingModel::of(
                            key,
                            manifest.as_ref(),
                            source.clone(),
                            nodes.iter().map(|n| n.segment.clone()).collect(),
                        ));
                    }
                }
                Err(e) => return Err(e),
            }
        }

        let run_id = JobId::new();
        let staging = SafePath::new(format!("{STAGING_DIR}/audiobook-{run_id}"))?;
        let synth = EngineSynth {
            engine: &inner.engine,
            data_dir: inner.data_dir(),
            model: default_model,
            models: models.clone(),
            voices,
            staging: staging.clone(),
        };
        let checker = CoreChecker {
            asr,
            language: language_of(doc),
            signal: request.signal,
            asr_limits: request.asr,
            scratch: resolve(inner.data_dir(), &staging).join("asr"),
        };
        let mut store = self.open_store(root).await?;
        let stop = request.stop.clone();
        let stop_fn = move || stop.load(Ordering::SeqCst);
        let total = u32::try_from(wanted.len()).unwrap_or(u32::MAX);
        let mut report = RunReport::default();
        let mut result: Result<(), CoreError> = Ok(());
        for (model, nodes) in ready {
            if let Err(e) = inner.engine.load(&model).await {
                result = Err(e.into());
                break;
            }
            let part = run_nodes(
                nodes.iter(),
                &mut store,
                &synth,
                &checker,
                &run_options,
                &stop_fn,
            )
            .await;
            let _ = inner.engine.unload(&model).await;
            match part {
                Ok(r) => {
                    let stop_now = r.failed.is_some() || r.interrupted;
                    report.merge(r);
                    inner.bus.emit(Event::ProductionProgress {
                        project_id: project,
                        pass: request.pass.clone(),
                        segments_done: u32::try_from(
                            report.rendered.len() + report.reused.len() + report.held.len(),
                        )
                        .unwrap_or(u32::MAX),
                        segments_total: total,
                    });
                    if stop_now {
                        break;
                    }
                }
                Err(e) => {
                    result = Err(e.into());
                    break;
                }
            }
        }
        let _ = tokio::fs::remove_dir_all(resolve(inner.data_dir(), &staging)).await;
        result?;
        tracing::info!(
            project_id = %project,
            rendered = report.rendered.len(),
            reused = report.reused.len(),
            held = report.held.len(),
            review = report.review.len(),
            awaiting = awaiting.len(),
            "audiobook render finished"
        );
        Ok(RenderOutcome {
            plan,
            report: Some(report),
            awaiting,
            skipped_locked,
        })
    }

    pub async fn audiobook_status(
        &self,
        project: ProjectId,
        doc: &Document,
        montage: MontageOptions,
    ) -> Result<BookStatus, CoreError> {
        let plan = self.audiobook_plan(project, doc, montage).await?;
        let p = plan.clone();
        self.with_store(project, move |store| {
            Ok(BookStatus {
                segments: status(&p, store),
                blockers: export_blockers_with(&p, store, true),
                overrides: store.overrides().len(),
                plan: p,
            })
        })
        .await
    }

    /// A short spoken sample of one role, as the render would voice it: the role's voice
    /// (fixed, clone or design, with the rights check) and model from the stored casting, the
    /// dictionary applied. `text` is at most [`ROLE_SAMPLE_MAX_CHARS`] characters; without it
    /// a standard sentence of the document's language is spoken. The sample is returned, not
    /// stored: no segment, no production entry, no job, nothing written to the project, so no
    /// lock applies (a person and an agent may both ask). The text is never logged.
    ///
    /// Errors: `invalid_input` (empty, too long or control characters), `plan_findings` (the
    /// casting check has open findings for the role or the whole book), `not_found` (the role
    /// has no speech in the document, or the model is not installed; nothing is downloaded),
    /// `voice_blocked_*` (rights), `unsupported_capability`, `model_blocked`.
    pub async fn audiobook_role_sample(
        &self,
        project: ProjectId,
        doc: &Document,
        role_id: &str,
        text: Option<&str>,
    ) -> Result<AudioBuffer, CoreError> {
        let inner = &self.inner;
        if role_id.is_empty()
            || role_id.chars().count() > 128
            || role_id.chars().any(char::is_control)
        {
            return Err(CoreError::InvalidInput("role"));
        }
        let spoken = match text.map(str::trim) {
            None => default_sample(language_of(doc).as_deref()).to_owned(),
            Some("") => return Err(CoreError::InvalidInput("text")),
            Some(t) if t.chars().count() > ROLE_SAMPLE_MAX_CHARS => {
                return Err(CoreError::InvalidInput("text too long"));
            }
            Some(t) if t.chars().any(|c| c.is_control() && !c.is_whitespace()) => {
                return Err(CoreError::InvalidInput("text"));
            }
            Some(t) => t.to_owned(),
        };
        let plan = self
            .audiobook_plan(project, doc, MontageOptions::default())
            .await?;
        let node = plan
            .speech_nodes()
            .find(|n| n.role == role_id)
            .ok_or(CoreError::NotFound("role"))?;
        // Rights first, so a blocked voice names its own reason (VOI-03, SEC-05).
        let production = match node.voice {
            Some(v) => Some(inner.production_voice(v).await?),
            None => None,
        };
        let open = plan
            .findings
            .iter()
            .filter(|f| f.role.is_none() || f.role.as_deref() == Some(role_id))
            .count();
        if open > 0 {
            return Err(CoreError::PlanBlocked(open));
        }
        let (voice, production) = node
            .voice
            .zip(production)
            .ok_or(CoreError::InvalidInput("voice"))?;
        let casting = self.casting(project).await?;
        let models = casting_models(&casting);
        let default_model = casting
            .model
            .clone()
            .ok_or(CoreError::InvalidInput("model"))?;
        let model = models
            .get(&node.model_revision)
            .cloned()
            .unwrap_or_else(|| default_model.clone());
        // Capability, compatibility and installation, as before any render.
        self.ensure_model_ready(&model).await?;
        let rules = self.pronunciation_rules(Some(project)).await?;
        let spoken = pronunciation::apply(&spoken, &rules).text;

        let staging = SafePath::new(format!("{STAGING_DIR}/role-sample-{}", JobId::new()))?;
        let synth = EngineSynth {
            engine: &inner.engine,
            data_dir: inner.data_dir(),
            model: default_model,
            models,
            voices: BTreeMap::from([(voice, production)]),
            staging: staging.clone(),
        };
        inner.engine.load(&model).await?;
        let out = synth.synth_with(&model, &spoken, Some(voice), None).await;
        let _ = inner.engine.unload(&model).await;
        let _ = tokio::fs::remove_dir_all(resolve(inner.data_dir(), &staging)).await;
        out.map_err(|e| {
            tracing::info!(project_id = %project, code = %e.code, "role sample failed");
            CoreError::Engine(nifelheim_engine::EngineError::new(
                if e.retryable {
                    ErrorClass::WorkerFailure
                } else {
                    ErrorClass::InvalidInput
                },
                "role_sample_failed",
            ))
        })
    }

    /// Releases a version of a segment (and selects it). Only a person releases.
    pub async fn audiobook_approve(
        &self,
        project: ProjectId,
        segment: &str,
        version: u32,
        actor: &crate::locks::Actor,
    ) -> Result<(), CoreError> {
        actor.require_human("approve")?;
        let segment = segment.to_owned();
        self.with_store(project, move |s| Ok(s.approve(&segment, version)?))
            .await
    }

    pub async fn audiobook_reject(
        &self,
        project: ProjectId,
        segment: &str,
        version: u32,
        actor: &crate::locks::Actor,
    ) -> Result<(), CoreError> {
        self.ensure_unlocked(
            project,
            actor,
            "reject",
            std::slice::from_ref(&segment.to_owned()),
        )
        .await?;
        let segment = segment.to_owned();
        self.with_store(project, move |s| Ok(s.reject(&segment, version)?))
            .await
    }

    /// Selects an older or newer version for the montage; changing away from a released one
    /// needs `replace_approved`.
    pub async fn audiobook_select(
        &self,
        project: ProjectId,
        segment: &str,
        version: u32,
        replace_approved: bool,
        actor: &crate::locks::Actor,
    ) -> Result<(), CoreError> {
        self.ensure_unlocked(
            project,
            actor,
            "select",
            std::slice::from_ref(&segment.to_owned()),
        )
        .await?;
        let segment = segment.to_owned();
        self.with_store(project, move |s| {
            Ok(s.select(&segment, version, replace_approved)?)
        })
        .await
    }

    /// Records a listening rating (`QA-05`); its verdict releases or turns down the version.
    pub async fn audiobook_rate(
        &self,
        project: ProjectId,
        segment: &str,
        version: u32,
        rating: ListeningRating,
        actor: &crate::locks::Actor,
    ) -> Result<(), CoreError> {
        if rating.verdict == Verdict::Approve {
            actor.require_human("approve")?;
        } else {
            self.ensure_unlocked(
                project,
                actor,
                "rate",
                std::slice::from_ref(&segment.to_owned()),
            )
            .await?;
        }
        let segment = segment.to_owned();
        self.with_store(project, move |s| Ok(s.rate(&segment, version, rating)?))
            .await
    }

    /// Mastering and export (`AUD-01` to `AUD-05`). Refuses while casting findings are open or
    /// while segments are missing, outdated, unchecked or faulty, unless
    /// `request.override_reason` is set; the override is logged in the project.
    ///
    /// Errors of the new fields, all before anything is rendered or written:
    /// `invalid_input` (title, series, series index, narrator, language), `ai_disclosure_requires_human`
    /// (an agent switches the disclosure off), `output_dir_not_absolute`, `output_dir_missing`,
    /// `output_dir_not_a_directory`, `output_dir_system_folder`, `output_dir_not_writable` and
    /// `output_exists` (files exist and `replace_existing` is false; the file names are listed).
    pub async fn audiobook_export(
        &self,
        project: ProjectId,
        doc: &Document,
        mut request: ExportRequest,
    ) -> Result<ExportReport, CoreError> {
        crate::terms::ensure_accepted(self.data_dir())?;
        if !OUTPUT_SAMPLE_RATES.contains(&request.sample_rate) {
            return Err(CoreError::InvalidInput("sample rate (44100 or 48000)"));
        }
        // A folder export reduces the name to a safe file name stem; the project export keeps
        // the name as the directory below `exports/`.
        if request.out_dir.is_none() {
            SafePath::new(request.name.clone())?;
            if request.name.contains('/') {
                return Err(CoreError::InvalidInput("export name"));
            }
        }
        let book = book_meta(&request, doc)?;
        let dest = match request.out_dir.take() {
            None => Dest::Project,
            Some(dir) => {
                let dir = check_out_dir(&dir)?;
                let stem = safe_export_stem(&request.name)
                    .ok_or(CoreError::InvalidInput("export name"))?;
                let names = Names::folder(&stem);
                if !request.replace_existing {
                    let existing = existing_targets(&dir, &names.targets(&request));
                    if !existing.is_empty() {
                        return Err(CoreError::OutputExists { files: existing });
                    }
                }
                Dest::Folder { dir, stem }
            }
        };
        let plan = self.audiobook_plan(project, doc, request.montage).await?;
        if !plan.ready() {
            return Err(CoreError::PlanBlocked(plan.findings.len()));
        }
        let root = self.open_project(project).await?.root;
        let source = SourceRef::of(doc);
        let sound = self.sound_plan(project, &plan).await?;
        let gate =
            check::Gate::for_export(self, project, &plan, &root, &request.check_overlays).await?;
        let doc = doc.clone();
        tokio::task::spawn_blocking(move || {
            export_blocking(
                &root, &plan, &doc, &gate, book, request, dest, source, sound,
            )
        })
        .await
        .map_err(blocking_err)?
    }

    /// Sound and leveling groups of a plan (ADR 0027): per role the voice profile's sound,
    /// overridden field by field by the casting's sound of `single` (single narrator) or
    /// `role:<id>` (ensemble). A single narrator reading is one leveling group, an ensemble has
    /// one per role. Gains are set by the export.
    pub(crate) async fn sound_plan(
        &self,
        project: ProjectId,
        plan: &RenderPlan,
    ) -> Result<SoundPlan, CoreError> {
        let casting = self.casting(project).await?;
        let single = casting.mode == Mode::SingleNarrator;
        let ids: BTreeSet<VoiceId> = plan.speech_nodes().filter_map(|n| n.voice).collect();
        let mut voice_sound = BTreeMap::new();
        for id in ids {
            // The segments are rendered already: a voice deleted or damaged since then gives
            // no sound of its own, it does not block the export.
            match self.get_voice(id).await {
                Ok(v) => {
                    if let Some(s) = v.sound.filter(|s| s.validate().is_ok()) {
                        voice_sound.insert(id, s);
                    }
                }
                Err(CoreError::NotFound(_) | CoreError::VoiceInvalid(_)) => {}
                Err(e) => return Err(e),
            }
        }
        let mut sound = SoundPlan::default();
        for node in plan.speech_nodes() {
            if sound.groups.contains_key(&node.role) {
                continue;
            }
            let target = if single {
                Target::Single
            } else {
                Target::Role(node.role.clone())
            };
            let base = node
                .voice
                .and_then(|v| voice_sound.get(&v).copied())
                .unwrap_or_default();
            let merged = casting
                .sound_for(&target)
                .map_or(base, |over| base.merged(over));
            if !merged.is_neutral() {
                sound.roles.insert(node.role.clone(), merged);
            }
            let group = if single {
                "single".to_owned()
            } else {
                node.role.clone()
            };
            sound.groups.insert(node.role.clone(), group);
        }
        Ok(sound)
    }

    /// Checks the time map of an export (`exports/<name>/timemap.json`, ADR 0018) against the
    /// master WAV next to it: structure (chapters and items adjacent, monotone, no overlap),
    /// duration and length in frames, PCM hash, and the hashes of the encoded outputs.
    pub async fn audiobook_timemap_verify(
        &self,
        project: ProjectId,
        name: &str,
    ) -> Result<TimemapCheck, CoreError> {
        SafePath::new(name.to_owned())?;
        if name.contains('/') {
            return Err(CoreError::InvalidInput("export name"));
        }
        let root = self.open_project(project).await?.root;
        let dir = resolve(&root, &SafePath::new(format!("exports/{name}"))?);
        tokio::task::spawn_blocking(move || verify_timemap_dir(&dir))
            .await
            .map_err(blocking_err)?
    }

    /// Like [`Core::audiobook_timemap_verify`] for an export written with `out_dir`: the files
    /// `<name>.timemap.json` and `<name>.wav` in `out_dir` (`name` as in the request; it is
    /// reduced the same way). Reads only; needs no project.
    pub async fn audiobook_timemap_verify_in(
        &self,
        out_dir: &Path,
        name: &str,
    ) -> Result<TimemapCheck, CoreError> {
        let dir = check_out_dir_readable(out_dir)?;
        let stem = safe_export_stem(name).ok_or(CoreError::InvalidInput("export name"))?;
        let names = Names::folder(&stem);
        tokio::task::spawn_blocking(move || {
            verify_timemap_files(&dir, &names.timemap, &names.master)
        })
        .await
        .map_err(blocking_err)?
    }

    /// Transcribes a voice reference with `asr` and stores the text as its transcript
    /// (`VOI-02`), marked as automatically recognized. A transcript set by hand is replaced
    /// only if `overwrite` is true.
    pub async fn transcribe_voice_reference<T: Transcriber>(
        &self,
        voice: VoiceId,
        reference: AssetId,
        asr: &T,
        language: Option<&str>,
        overwrite: bool,
    ) -> Result<crate::voices::Voice, CoreError> {
        let v = self.get_voice(voice).await?;
        let r = v
            .reference(reference)
            .ok_or(CoreError::NotFound("reference"))?;
        if r.transcript.is_some() && !overwrite {
            return Err(CoreError::InvalidInput("transcript exists"));
        }
        let path = self
            .inner
            .data_dir()
            .join(crate::voices::VOICES_DIR)
            .join(voice.to_string())
            .join(r.file.components().collect::<PathBuf>());
        let t = asr
            .transcribe(TranscribeRequest::new(path, language))
            .await?;
        let text = t.text();
        if text.is_empty() {
            return Err(CoreError::InvalidInput("empty transcript"));
        }
        self.set_voice_transcript(voice, reference, Some(text), TranscriptSource::Asr)
            .await
    }
}

/// Result of [`Core::audiobook_timemap_verify`]: no finding means the map agrees with the
/// master and the outputs.
#[derive(Debug, Clone, Serialize)]
pub struct TimemapCheck {
    pub frames: u64,
    pub duration_ms: u64,
    pub chapters: usize,
    pub items: usize,
    pub findings: Vec<TimemapFinding>,
}

/// Largest `timemap.json` that is read (a real map of a long book is a few MiB).
const TIMEMAP_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Reads `timemap.json`: a regular file (no symlink, FIFO, ...) of at most
/// [`TIMEMAP_MAX_BYTES`]. `Err` is the finding code.
fn read_timemap_file(path: &Path) -> Result<Vec<u8>, &'static str> {
    use std::io::Read as _;
    let meta = std::fs::symlink_metadata(path).map_err(|_| "timemap_unreadable")?;
    if !meta.is_file() {
        return Err("timemap_unreadable");
    }
    if meta.len() > TIMEMAP_MAX_BYTES {
        return Err("timemap_too_large");
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(TIMEMAP_MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| "timemap_unreadable")?;
    if bytes.len() as u64 > TIMEMAP_MAX_BYTES {
        return Err("timemap_too_large");
    }
    Ok(bytes)
}

/// A plain file name in the export directory: non-empty, only `[A-Za-z0-9._ -]`, no leading dot.
fn is_plain_output_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b' ' | b'-'))
}

fn verify_timemap_dir(dir: &Path) -> Result<TimemapCheck, CoreError> {
    verify_timemap_files(dir, TIMEMAP_FILE, "master.wav")
}

/// The time map `timemap_file` and the master `master_file` in `dir`; the outputs are named
/// in the map relative to `dir`.
fn verify_timemap_files(
    dir: &Path,
    timemap_file: &str,
    master_file: &str,
) -> Result<TimemapCheck, CoreError> {
    let failed = |f: TimemapFinding| TimemapCheck {
        frames: 0,
        duration_ms: 0,
        chapters: 0,
        items: 0,
        findings: vec![f],
    };
    let bytes = match read_timemap_file(&dir.join(timemap_file)) {
        Ok(b) => b,
        Err(code) => return Ok(failed(TimemapFinding::new(code, None))),
    };
    let map = match Timemap::from_json(&bytes) {
        Ok(m) => m,
        Err(f) => return Ok(failed(f)),
    };
    let mut findings = match summarize_wav(&dir.join(master_file)) {
        Ok(master) => {
            let mut f = map.verify_master(&master);
            if map.peaks.is_some() {
                match peak_envelope_wav(&dir.join(master_file)) {
                    Ok(env) => f.extend(map.verify_peaks(&env)),
                    Err(_) => f.push(TimemapFinding::new("master_unreadable", None)),
                }
            }
            f
        }
        Err(_) => {
            let mut f = map.check();
            f.push(TimemapFinding::new("master_unreadable", None));
            f
        }
    };
    for (i, o) in map.outputs.iter().enumerate() {
        // A name from the file is a plain file name in the export directory, nothing else.
        let path = dir.join(&o.file);
        let regular = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file());
        if !is_plain_output_name(&o.file) || (!regular && path.is_symlink()) {
            findings.push(TimemapFinding::new("output_name", Some(i)));
            continue;
        }
        match sha_of(&path) {
            Ok((_, sha)) if sha == o.sha256 => {
                // A measured delay and the playing length are checked against the file again.
                if o.encoder.delay_source == DELAY_MEASURED {
                    match measure_output(
                        &path,
                        o.sample_rate,
                        map.master.frames,
                        map.master.sample_rate,
                    ) {
                        Ok((delay, _)) if delay == o.encoder.delay_frames => {}
                        Ok(_) => {
                            findings.push(TimemapFinding::new("output_delay_differs", Some(i)))
                        }
                        Err(_) => {
                            findings.push(TimemapFinding::new("output_length_differs", Some(i)))
                        }
                    }
                }
            }
            Ok(_) => findings.push(TimemapFinding::new("output_differs", Some(i))),
            Err(_) => findings.push(TimemapFinding::new("output_missing", Some(i))),
        }
    }
    Ok(TimemapCheck {
        frames: map.master.frames,
        duration_ms: map.master.duration_ms,
        chapters: map.chapters.len(),
        items: map.items.len(),
        findings,
    })
}

/// Largest accepted difference between the decoded length of an encoded file and the master
/// length at the file's rate: one AAC frame (ADR 0018, point 3).
const ENCODED_LENGTH_TOLERANCE: u64 = 1024;

/// Decodes the encoded file at `path` and checks that it plays as long as the master (within
/// [`ENCODED_LENGTH_TOLERANCE`] frames); returns the measured delay and its source, or
/// `(None, "not_measured")` if the start did not allow an unambiguous measurement.
pub(crate) fn measure_output(
    path: &Path,
    out_rate: u32,
    master_frames: u64,
    master_rate: u32,
) -> Result<(Option<u64>, String), CoreError> {
    let m = measure_encoded(path, out_rate)?;
    let expected = (u128::from(master_frames) * u128::from(out_rate) + u128::from(master_rate) / 2)
        / u128::from(master_rate);
    if u128::from(m.frames).abs_diff(expected) > u128::from(ENCODED_LENGTH_TOLERANCE) {
        return Err(CoreError::InvalidInput(
            "encoded length differs from master",
        ));
    }
    Ok(match m.delay_frames {
        Some(d) => (Some(d), DELAY_MEASURED.to_owned()),
        None => (None, DELAY_NOT_MEASURED.to_owned()),
    })
}

/// Size and SHA-256 of a file, streamed (the file is never held in memory).
pub(crate) fn sha_of(path: &Path) -> Result<(u64, String), CoreError> {
    use sha2::{Digest as _, Sha256};
    use std::{fmt::Write as _, io::Read as _};
    let mut reader = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut bytes = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        bytes += n as u64;
    }
    let mut hex = String::with_capacity(64);
    for b in hasher.finalize() {
        let _ = write!(hex, "{b:02x}");
    }
    Ok((bytes, hex))
}

pub(crate) use nifelheim_audiobook::frames_to_ms;

/// Where an export goes.
enum Dest {
    /// `<project>/exports/<name>/`.
    Project,
    /// A folder of the user's choice: `<stem>.<ext>` files, written to a staging folder inside
    /// it first and moved into place at the end.
    Folder { dir: PathBuf, stem: String },
}

/// The file names of an export inside its folder.
struct Names {
    master: String,
    book_stem: String,
    timemap: String,
    report: String,
    chapters: String,
    /// Prepended to a file name in [`ExportedFile::path`].
    prefix: String,
}

impl Names {
    fn project(out_rel: &SafePath) -> Self {
        Self {
            master: "master.wav".to_owned(),
            book_stem: "book".to_owned(),
            timemap: TIMEMAP_FILE.to_owned(),
            report: "export-report.json".to_owned(),
            chapters: "chapters".to_owned(),
            prefix: format!("{out_rel}/"),
        }
    }

    fn folder(stem: &str) -> Self {
        Self {
            master: format!("{stem}.wav"),
            book_stem: stem.to_owned(),
            timemap: format!("{stem}.timemap.json"),
            report: format!("{stem}.report.json"),
            chapters: format!("{stem}.chapters"),
            prefix: String::new(),
        }
    }

    fn book(&self, ext: &str) -> String {
        format!("{}.{ext}", self.book_stem)
    }

    fn rel(&self, file: &str) -> String {
        format!("{}{file}", self.prefix)
    }

    /// The top-level entries a folder export leaves in the folder.
    fn targets(&self, request: &ExportRequest) -> Vec<String> {
        let mut t = vec![
            self.master.clone(),
            self.timemap.clone(),
            self.report.clone(),
        ];
        if request.mp3 {
            t.push(self.chapters.clone());
        }
        for (on, ext) in [
            (request.m4b, "m4b"),
            (request.flac, "flac"),
            (request.m4a, "m4a"),
        ] {
            if on {
                t.push(self.book(ext));
            }
        }
        t
    }
}

/// The file name stem of a folder export: `[A-Za-z0-9._ -]` only (umlauts become `ae`, `oe`,
/// `ue`, `ss`, anything else `_`), no leading dot or space, at most 80 characters. `None` if
/// nothing is left.
pub fn safe_export_stem(name: &str) -> Option<String> {
    let mut out = String::new();
    for c in name.chars() {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '_' | ' ' | '-' => out.push(c),
            'ä' => out.push_str("ae"),
            'ö' => out.push_str("oe"),
            'ü' => out.push_str("ue"),
            'Ä' => out.push_str("Ae"),
            'Ö' => out.push_str("Oe"),
            'Ü' => out.push_str("Ue"),
            'ß' => out.push_str("ss"),
            _ => out.push('_'),
        }
    }
    let stem: String = out
        .trim_start_matches(['.', ' '])
        .trim_end()
        .chars()
        .take(80)
        .collect();
    let stem = stem.trim_end().to_owned();
    (!stem.is_empty() && stem.chars().any(|c| c.is_ascii_alphanumeric())).then_some(stem)
}

/// Folders an export never writes to (after symlinks are resolved).
const SYSTEM_FOLDERS: [&str; 17] = [
    "/System",
    "/usr",
    "/bin",
    "/sbin",
    "/etc",
    "/private/etc",
    "/Library",
    "/Applications",
    "/dev",
    "/cores",
    "/opt",
    "/proc",
    "/sys",
    "/boot",
    "/lib",
    "/lib64",
    "/root",
];

/// An absolute, existing folder that is no system folder once symlinks are resolved; the
/// resolved path.
fn check_out_dir_readable(dir: &Path) -> Result<PathBuf, CoreError> {
    if !dir.is_absolute() {
        return Err(CoreError::OutputDir("not_absolute"));
    }
    let real = std::fs::canonicalize(dir).map_err(|_| CoreError::OutputDir("missing"))?;
    if !real.is_dir() {
        return Err(CoreError::OutputDir("not_a_directory"));
    }
    if real.parent().is_none() || SYSTEM_FOLDERS.iter().any(|s| real.starts_with(s)) {
        return Err(CoreError::OutputDir("system_folder"));
    }
    Ok(real)
}

/// [`check_out_dir_readable`] and writable (a probe folder is created and removed).
fn check_out_dir(dir: &Path) -> Result<PathBuf, CoreError> {
    let real = check_out_dir_readable(dir)?;
    Staging::create(&real)
        .map(drop)
        .map_err(|_| CoreError::OutputDir("not_writable"))?;
    Ok(real)
}

/// A hidden working folder inside the output folder, removed when dropped.
struct Staging(PathBuf);

impl Staging {
    fn create(dir: &Path) -> std::io::Result<Self> {
        let path = dir.join(format!(".nifelheim-export-{}", JobId::new()));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The names of `names` that exist in `dir` (a symlink counts), at most
/// [`crate::locks::MAX_ERROR_PARTS`].
fn existing_targets(dir: &Path, names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|n| std::fs::symlink_metadata(dir.join(n)).is_ok())
        .take(crate::locks::MAX_ERROR_PARTS)
        .cloned()
        .collect()
}

/// Moves what the export left in `work` into `dir`. Without `replace` an existing name is an
/// error and nothing is moved; with it, each file is replaced by a rename inside `dir` (a
/// reader sees the old or the new file), a replaced chapter folder is removed first.
fn publish_staged(work: &Path, dir: &Path, replace: bool) -> Result<(), CoreError> {
    let mut entries = Vec::new();
    for e in std::fs::read_dir(work)? {
        entries.push(e?.file_name());
    }
    let names: Vec<String> = entries
        .iter()
        .filter_map(|n| n.to_str().map(str::to_owned))
        .collect();
    if !replace {
        let existing = existing_targets(dir, &names);
        if !existing.is_empty() {
            return Err(CoreError::OutputExists { files: existing });
        }
    }
    for name in &names {
        let (from, to) = (work.join(name), dir.join(name));
        if let Ok(old) = std::fs::symlink_metadata(&to) {
            let new_is_dir = from.is_dir();
            if old.is_dir() {
                std::fs::remove_dir_all(&to)?;
            } else if new_is_dir {
                std::fs::remove_file(&to)?;
            }
        }
        std::fs::rename(&from, &to)?;
    }
    Ok(())
}

/// The tags of the export: the request's values over the document's, validated.
fn book_meta(request: &ExportRequest, doc: &Document) -> Result<BookMeta, CoreError> {
    const MAX_RAW: usize = 1024;
    let text = |v: &Option<String>, what: &'static str| -> Result<Option<String>, CoreError> {
        match v.as_deref().map(str::trim) {
            None | Some("") => Ok(None),
            Some(t) if t.chars().count() > MAX_RAW => Err(CoreError::InvalidInput(what)),
            Some(t) => Ok(Some(t.to_owned())),
        }
    };
    let series = text(&request.series, "series")?;
    if request.series_index.is_some() && series.is_none() {
        return Err(CoreError::InvalidInput("series index"));
    }
    if request
        .series_index
        .is_some_and(|i| !(1..=9999).contains(&i))
    {
        return Err(CoreError::InvalidInput("series index"));
    }
    let language = match request.language.as_deref().map(str::trim) {
        None | Some("") => Some(doc.lang.clone()).filter(|l| is_bcp47(l)),
        Some(l) if is_bcp47(l) => Some(l.to_owned()),
        Some(_) => return Err(CoreError::InvalidInput("language")),
    };
    if !request.ai_disclosure {
        request.actor.require_human("ai_disclosure")?;
    }
    Ok(BookMeta {
        title: text(&request.title, "title")?.unwrap_or_else(|| doc.meta.title.clone()),
        author: text(&request.author, "author")?.or_else(|| doc.meta.author.clone()),
        series,
        series_index: request.series_index,
        narrator: text(&request.narrator, "narrator")?,
        language,
        comment: request
            .ai_disclosure
            .then(|| AI_DISCLOSURE_LABEL.to_owned()),
        cover: request.cover.clone(),
    })
}

/// A well-formed BCP 47 language tag (RFC 5646 structure: language, script, region, variants,
/// extensions, private use; the registry is not consulted), at most 35 characters.
pub fn is_bcp47(tag: &str) -> bool {
    if tag.is_empty() || tag.len() > 35 || !tag.is_ascii() {
        return false;
    }
    let parts: Vec<&str> = tag.split('-').collect();
    let alpha = |p: &str| p.bytes().all(|b| b.is_ascii_alphabetic());
    let alnum = |p: &str| p.bytes().all(|b| b.is_ascii_alphanumeric());
    let digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
    if parts
        .iter()
        .any(|p| p.is_empty() || p.len() > 8 || !alnum(p))
    {
        return false;
    }
    if !(2..=3).contains(&parts[0].len()) || !alpha(parts[0]) {
        // `x-...` as a whole private-use tag.
        return parts[0].eq_ignore_ascii_case("x")
            && parts.len() > 1
            && parts[1..].iter().all(|p| !p.is_empty());
    }
    let mut i = 1;
    // Up to three extended language subtags.
    let mut ext = 0;
    while ext < 3 && parts.get(i).is_some_and(|p| p.len() == 3 && alpha(p)) {
        i += 1;
        ext += 1;
    }
    if parts.get(i).is_some_and(|p| p.len() == 4 && alpha(p)) {
        i += 1;
    }
    if parts
        .get(i)
        .is_some_and(|p| (p.len() == 2 && alpha(p)) || (p.len() == 3 && digits(p)))
    {
        i += 1;
    }
    while parts.get(i).is_some_and(|p| {
        (5..=8).contains(&p.len()) || (p.len() == 4 && p.as_bytes()[0].is_ascii_digit())
    }) {
        i += 1;
    }
    while let Some(p) = parts.get(i) {
        if p.len() != 1 {
            return false;
        }
        let private = p.eq_ignore_ascii_case("x");
        i += 1;
        let start = i;
        while parts
            .get(i)
            .is_some_and(|q| if private { true } else { q.len() >= 2 })
        {
            i += 1;
        }
        if i == start {
            return false;
        }
        if private {
            break;
        }
    }
    i == parts.len()
}

#[allow(clippy::too_many_arguments)]
fn export_blocking(
    root: &Path,
    plan: &RenderPlan,
    doc: &Document,
    gate: &check::Gate,
    book: BookMeta,
    request: ExportRequest,
    dest: Dest,
    source: SourceRef,
    mut sound: SoundPlan,
) -> Result<ExportReport, CoreError> {
    let mut store = SegmentStore::open(root)?;
    let blockers = export_blockers_with(plan, &store, true);
    let mut override_reason = None;
    if !blockers.is_empty() {
        let Some(reason) = request.override_reason.clone() else {
            return Err(CoreError::ExportBlocked(blockers));
        };
        if reason.trim().is_empty() {
            return Err(CoreError::InvalidInput("override reason"));
        }
        store.log_override(
            &reason,
            blockers
                .iter()
                .map(|b| (b.segment.clone(), b.code.as_str().to_owned()))
                .collect(),
        )?;
        override_reason = Some(reason);
    }
    let (rate, channels) = output_format(plan, &store, request.sample_rate)
        .ok_or(CoreError::InvalidInput("no audio rendered"))?;
    // `out_dir` is where the files are written: the project's export folder, or the staging
    // folder inside the chosen one.
    let (names, out_dir, staging, target_dir) = match &dest {
        Dest::Project => {
            let out_rel = SafePath::new(format!("exports/{}", request.name))?;
            let out_dir = resolve(root, &out_rel);
            std::fs::create_dir_all(out_dir.join("chapters"))?;
            (Names::project(&out_rel), out_dir, None, None)
        }
        Dest::Folder { dir, stem } => {
            let st = Staging::create(dir).map_err(|_| CoreError::OutputDir("not_writable"))?;
            let work = st.0.clone();
            (Names::folder(stem), work, Some(st), Some(dir.clone()))
        }
    };
    // Pass 0: loudness per leveling group over the whole book; every group gets one gain to
    // the target, the limiter holds the ceiling (ADR 0027).
    let levels = set_role_gains(plan, &store, (rate, channels), &mut sound, &request.target)?;
    // The book check (ADR 0028): errors nobody released stop the export before anything is
    // written; the same override reason that covers blockers covers them.
    let open = check::export_gate(plan, doc, gate, &store, &sound, &request)?;
    let mut overridden_checks = Vec::new();
    if !open.is_empty() {
        let reason = request
            .override_reason
            .clone()
            .filter(|r| !r.trim().is_empty())
            .ok_or_else(|| check::blocked_error(open.clone()))?;
        store.log_override(
            &reason,
            open.iter()
                .map(|k| ("check".to_owned(), k.clone()))
                .collect(),
        )?;
        override_reason = Some(reason);
        overridden_checks = open;
    }
    let mut limited: BTreeMap<String, u64> = BTreeMap::new();
    let gap_frames = |chapter: &str| -> u64 {
        plan.node(&format!("silence:{chapter}:gap"))
            .and_then(|n| match &n.kind {
                NodeKind::Silence(s) => Some(silence_frames(u64::from(s.ms), rate)),
                _ => None,
            })
            .unwrap_or(0)
    };
    let chapter_audio = |idx: usize| {
        assemble_chapter(
            plan,
            &plan.chapters[idx],
            &store,
            &request.trim,
            (rate, channels),
            false,
            &sound,
        )
    };

    // Pass 1: loudness of the whole book (chapters and gaps), one chapter in memory at a time.
    let mut meter = LoudnessMeter::new(rate, channels)?;
    for (i, ch) in plan.chapters.iter().enumerate() {
        meter.add(&chapter_audio(i)?)?;
        let g = gap_frames(&ch.id);
        if g > 0 {
            meter.add(&silence_buffer(g, rate, channels))?;
        }
    }
    let before = meter.finish();
    let gain = plan_gain(&before, &request.target).ok_or(CoreError::InvalidInput("silent book"))?;

    // Pass 2: master WAV and per-chapter files with the gain applied; measure the result.
    let master_path = out_dir.join(&names.master);
    let float = request.format == MasterFormat::Float32;
    let mut master = StreamingWav::create(&master_path, rate, channels, float)?;
    let mut after_meter = LoudnessMeter::new(rate, channels)?;
    let mut chapters = Vec::new();
    let mut files: Vec<ExportedFile> = Vec::new();
    let mut at_frames = 0u64;
    let mut spans: Vec<ChapterSpan> = Vec::new();
    let mut items = Vec::new();
    let mut master_hash = PcmHasher::new(rate, channels, float);
    let scratch = out_dir.join(".scratch");
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch)?;
    let total = u32::try_from(plan.chapters.len()).unwrap_or(u32::MAX);
    for (i, ch) in plan.chapters.iter().enumerate() {
        let timed = assemble_chapter_timed(
            plan,
            ch,
            &store,
            &request.trim,
            (rate, channels),
            false,
            &sound,
        )?;
        for (g, n) in &timed.limited_frames {
            *limited.entry(g.clone()).or_default() += n;
        }
        let mastered = apply_gain(&timed.audio, gain.gain_db, request.format);
        let frames = mastered.frames();
        let gap = gap_frames(&ch.id);
        items.extend(
            chapter_items(plan, &store, &ch.id, at_frames, &timed.nodes)
                .ok_or(CoreError::InvalidInput("timemap"))?,
        );
        master.write(&mastered)?;
        master_hash.update(&mastered)?;
        after_meter.add(&mastered)?;
        if gap > 0 {
            master.write_silence(gap)?;
            master_hash.update_silence(gap);
            items.push(Item::chapter_gap(
                &ch.id,
                at_frames + frames,
                at_frames + frames + gap,
            ));
            after_meter.add(&silence_buffer(gap, rate, channels))?;
        }
        chapters.push(ChapterInfo {
            chapter: ch.id.clone(),
            title: ch.title.clone(),
            start_ms: frames_to_ms(at_frames, rate),
            end_ms: frames_to_ms(at_frames + frames + gap, rate),
        });
        spans.push(ChapterSpan {
            id: ch.id.clone(),
            title: ch.title.clone(),
            start_frame: at_frames,
            end_frame: at_frames + frames + gap,
        });
        at_frames += frames + gap;
        if request.mp3 {
            let wav = scratch.join(format!("{:02}.wav", i + 1));
            std::fs::write(&wav, encode_wav(&mastered)?)?;
            let chapter_file = format!("{:02}-{}.mp3", i + 1, ch.id);
            std::fs::create_dir_all(out_dir.join(&names.chapters))?;
            let target = out_dir.join(&names.chapters).join(&chapter_file);
            export_chapter_mp3(
                &wav,
                &book,
                &ChapterTrack {
                    title: ch.title.clone(),
                    number: u32::try_from(i + 1).unwrap_or(u32::MAX),
                    total,
                },
                rate,
                &target,
            )?;
            let (bytes, sha256) = sha_of(&target)?;
            files.push(ExportedFile {
                kind: "mp3",
                path: names.rel(&format!("{}/{chapter_file}", names.chapters)),
                bytes,
                sha256,
            });
        }
    }
    master.finish()?;
    // The last chapter's mark ends where the audio ends (no gap after it).
    let after = after_meter.finish();
    let report = MasterReport::new(
        request.target,
        before,
        after,
        gain.gain_db,
        gain.peak_limited,
    );

    let (bytes, sha256) = sha_of(&master_path)?;
    files.insert(
        0,
        ExportedFile {
            kind: "wav",
            path: names.rel(&names.master),
            bytes,
            sha256,
        },
    );
    let mut encode =
        |kind: &'static str,
         file: &str,
         f: &dyn Fn(&Path) -> Result<(), nifelheim_audio::AudioError>| {
            let target = out_dir.join(file);
            f(&target)?;
            let (bytes, sha256) = sha_of(&target)?;
            files.push(ExportedFile {
                kind,
                path: names.rel(file),
                bytes,
                sha256,
            });
            Ok::<(), CoreError>(())
        };
    let marks: Vec<ChapterMark> = chapters
        .iter()
        .map(|c| ChapterMark {
            title: c.title.clone(),
            start_ms: c.start_ms,
            end_ms: c.end_ms,
        })
        .collect();
    if request.m4b {
        encode("m4b", &names.book("m4b"), &|t| {
            export_m4b(&master_path, &book, &marks, rate, t)
        })?;
    }
    if request.flac {
        encode("flac", &names.book("flac"), &|t| {
            export_flac_tagged(&master_path, &book, rate, t)
        })?;
    }
    if request.m4a {
        encode("m4a", &names.book("m4a"), &|t| {
            export_m4a_chaptered(&master_path, &book, &marks, t)
        })?;
    }
    let _ = std::fs::remove_dir_all(&scratch);

    // The time map (ADR 0018): written only if it agrees with the master on disk.
    let ffmpeg = encoder_version();
    let master_frames = summarize_wav(&master_path)?.frames;
    let mut outputs: Vec<OutputRef> = Vec::new();
    for f in files
        .iter()
        .filter(|f| matches!(f.kind, "m4a" | "m4b" | "flac"))
    {
        let file = f.path.rsplit('/').next().unwrap_or(&f.path).to_owned();
        let sample_rate = if f.kind == "m4a" { 48_000 } else { rate };
        let (delay_frames, delay_source) =
            measure_output(&out_dir.join(&file), sample_rate, master_frames, rate)?;
        outputs.push(OutputRef {
            file,
            kind: f.kind.to_owned(),
            sha256: f.sha256.clone(),
            sample_rate,
            encoder: EncoderInfo {
                name: if f.kind == "flac" { "flac" } else { "aac" }.to_owned(),
                ffmpeg: ffmpeg.clone(),
                bitexact: true,
                delay_frames,
                delay_source,
            },
        });
    }
    let mut timemap = Timemap::new(
        source,
        master_hash.finish(),
        rate,
        channels,
        outputs,
        &spans,
        items,
    );
    timemap.ai_disclosure = book.comment.clone();
    timemap.peaks = Some(Peaks::new(rate, peak_envelope_wav(&master_path)?));
    if !timemap
        .verify_master(&summarize_wav(&master_path)?)
        .is_empty()
    {
        return Err(CoreError::InvalidInput("timemap inconsistent with master"));
    }
    let timemap_path = out_dir.join(&names.timemap);
    nifelheim_project::write_atomic(&timemap_path, &timemap.to_canonical_json())?;
    let (bytes, sha256) = sha_of(&timemap_path)?;
    files.push(ExportedFile {
        kind: "timemap",
        path: names.rel(&names.timemap),
        bytes,
        sha256,
    });

    let export = ExportReport {
        plan_montage_id: plan.montage_id.clone(),
        sample_rate: rate,
        loudness: report,
        chapters,
        files,
        overridden: if override_reason.is_some() {
            blockers
        } else {
            Vec::new()
        },
        override_reason,
        overridden_checks,
        ai_disclosure: book.comment.is_some(),
        resampled_segments: resampled_segments(plan, &store, (rate, channels)),
        role_levels: levels
            .iter()
            .map(|(g, l)| RoleLevel {
                group: g.clone(),
                measured_lufs: l.integrated_lufs,
                gain_db: sound.gains.get(g).copied().unwrap_or(0.0),
                limited_frames: limited.get(g).copied().unwrap_or(0),
                sound: sound
                    .roles
                    .iter()
                    .filter(|(r, _)| sound.groups.get(*r) == Some(g))
                    .map(|(r, s)| (r.clone(), *s))
                    .collect(),
            })
            .collect(),
        out_dir: None,
    };
    let mut json =
        serde_json::to_vec_pretty(&export).map_err(|_| CoreError::InvalidInput("report"))?;
    json.push(b'\n');
    nifelheim_project::write_atomic(&out_dir.join(&names.report), &json)?;
    let mut export = export;
    if let (Some(dir), Some(_)) = (target_dir, staging) {
        publish_staged(&out_dir, &dir, request.replace_existing)?;
        export.out_dir = Some(dir);
    }
    Ok(export)
}

/// Measures the leveling groups of `plan` and sets one gain per group to `target` and the
/// limiter ceiling (ADR 0027). Returns the measured loudness per group.
fn set_role_gains(
    plan: &RenderPlan,
    store: &SegmentStore,
    format: (u32, u16),
    sound: &mut SoundPlan,
    target: &LoudnessTarget,
) -> Result<BTreeMap<String, nifelheim_audio::Loudness>, CoreError> {
    let levels = measure_groups(plan, store, format, sound)?;
    sound.ceiling_dbfs = target.true_peak_ceiling_dbtp;
    sound.gains = levels
        .iter()
        .map(|(g, l)| {
            let gain = l
                .integrated_lufs
                .filter(|i| i.is_finite())
                .map_or(0.0, |i| target.integrated_lufs - i)
                .clamp(-MAX_ROLE_GAIN_DB, MAX_ROLE_GAIN_DB);
            (g.clone(), gain)
        })
        .collect();
    Ok(levels)
}

fn silence_buffer(frames: u64, rate: u32, channels: u16) -> AudioBuffer {
    AudioBuffer {
        sample_rate: rate,
        channels,
        samples: nifelheim_audio::Samples::Pcm16(vec![
            0;
            usize::try_from(frames).unwrap_or(0)
                * usize::from(channels)
        ]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with(timemap: &str, outputs: &str) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let json = format!(
            r#"{{"format":"nifelheim-timemap","version":1,
            "onml":{{"sha256":"","namespace":""}},
            "master":{{"pcmSha256":"","sampleRate":24000,"channels":1,"frames":0,"durationMs":0}},
            "outputs":{outputs},"chapters":[],"items":[]}}"#
        );
        std::fs::write(
            d.path().join(TIMEMAP_FILE),
            if timemap.is_empty() { &json } else { timemap },
        )
        .unwrap();
        d
    }

    fn output(file: &str) -> String {
        format!(
            r#"{{"file":{},"kind":"m4b","sha256":"00","sampleRate":24000,"encoder":{{"name":"aac","ffmpeg":null,"bitexact":false,"delayFrames":null,"delaySource":"not_measured"}}}}"#,
            serde_json::to_string(file).unwrap()
        )
    }

    fn codes(dir: &Path) -> Vec<&'static str> {
        verify_timemap_dir(dir)
            .unwrap()
            .findings
            .iter()
            .map(|f| f.code)
            .collect()
    }

    #[test]
    fn bad_output_names_are_findings() {
        for bad in ["", "a:b", "a\0b", "../x", "a/b", ".hidden", "é.m4b"] {
            let d = dir_with("", &format!("[{}]", output(bad)));
            assert!(codes(d.path()).contains(&"output_name"), "{bad:?}");
        }
        // The names the export writes are accepted (then merely missing here).
        for ok in ["book.m4b", "book.m4a", "book.flac"] {
            assert!(is_plain_output_name(ok));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_output_and_timemap_are_refused() {
        let d = dir_with("", &format!("[{}]", output("link.m4b")));
        let target = d.path().join("real.bin");
        std::fs::write(&target, b"x").unwrap();
        std::os::unix::fs::symlink(&target, d.path().join("link.m4b")).unwrap();
        assert!(codes(d.path()).contains(&"output_name"));

        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("real.json");
        std::fs::write(&real, b"{}").unwrap();
        std::os::unix::fs::symlink(&real, d.path().join(TIMEMAP_FILE)).unwrap();
        assert_eq!(codes(d.path()), vec!["timemap_unreadable"]);
    }

    #[test]
    fn an_oversized_timemap_is_refused_unread() {
        let d = tempfile::tempdir().unwrap();
        let f = std::fs::File::create(d.path().join(TIMEMAP_FILE)).unwrap();
        f.set_len(TIMEMAP_MAX_BYTES + 1).unwrap();
        assert_eq!(codes(d.path()), vec!["timemap_too_large"]);
    }

    #[test]
    fn sha_of_streams_and_matches_the_one_shot_hash() {
        let d = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let p = d.path().join("f");
        std::fs::write(&p, &data).unwrap();
        assert_eq!(sha_of(&p).unwrap(), (data.len() as u64, sha256_hex(&data)));
    }
}
