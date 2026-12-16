//! `nifelheim check` over a book (ADR 0028): ONML rules before rendering, audio rules over the
//! assembled chapters, and the optional transcript comparison of the stored segments. Errors
//! block the export unless a person released them. Reports carry rule ids, scopes and numbers,
//! never manuscript text (NFR-08).

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use nifelheim_audio::{LoudnessTarget, TrimPolicy, encode_wav};
use nifelheim_audiobook::{
    Mode, NodeKind, RenderPlan, SegmentStore, SoundPlan, assemble_chapter_timed, book_format,
};
use nifelheim_domain::ProjectId;
use nifelheim_onml::Document;
use nifelheim_project::{now_ms, write_atomic};
use nifelheim_quality::{
    AsrLimits, AudioCheck, AudioReport, BookMeasure, CheckFinding, CheckProfile, Genre, Narration,
    RoleMeasure, ScopeMeasure, Skipped, Span, check_onml, compare_text, count_words,
};
use nifelheim_transcribe::{TranscribeRequest, Transcriber};
use serde::{Deserialize, Serialize};

use super::{Core, CoreError, Engine, MontageOptions, blocking_err, set_role_gains};
use crate::{Actor, STAGING_DIR};

/// Optional overlay of the shipped check profile, in the project folder.
pub const CHECK_PROFILE_FILE: &str = "check-profile.json";
/// Findings that a person released, in the project folder.
pub const CHECK_RELEASES_FILE: &str = "check-releases.json";
const RELEASES_VERSION: u32 = 1;
const MAX_FILE_BYTES: u64 = 4 << 20;
const MAX_KEYS_IN_ERROR: usize = 50;
const MAX_REASON_CHARS: usize = 500;
/// Serializes read-modify-write of the releases file inside this process.
static RELEASE_FILE: Mutex<()> = Mutex::new(());

/// What `audiobook_check` looks at and how.
#[derive(Debug, Clone, Default)]
pub struct CheckRequest {
    pub montage: MontageOptions,
    pub trim: TrimPolicy,
    /// Genre of the profile section; default: from the casting (single narrator reads,
    /// ensemble plays).
    pub genre: Option<Genre>,
    /// Profile overlays (file contents), applied after the project's `check-profile.json`.
    pub overlays: Vec<String>,
    /// Loudness the master is judged against (`B-03`); default: the profile's.
    pub target: Option<LoudnessTarget>,
    pub asr_limits: AsrLimits,
    /// The transcript comparison was asked for but cannot run (no model): the reason.
    pub asr_unavailable: Option<String>,
}

/// The profile in force.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProfileInfo {
    pub name: String,
    pub version: u32,
    pub genre: Genre,
    /// Where the values come from, in the order they were applied: `default`, `project`, `file`.
    pub sources: Vec<&'static str>,
}

/// What became of the transcript comparison. `done` is the only state that says the text was
/// compared; everything else says it was not.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TranscriptStatus {
    /// `not_requested`, `skipped` (with `reason`) or `done`.
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub checked: usize,
    /// Segments the recognizer could not process (listed under `skipped`).
    pub failed: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckReport {
    pub format: &'static str,
    pub version: u32,
    pub profile: ProfileInfo,
    /// Plan state the report and the releases belong to.
    pub state: String,
    pub findings: Vec<CheckFinding>,
    pub skipped: Vec<Skipped>,
    pub scopes: Vec<ScopeMeasure>,
    pub roles: Vec<RoleMeasure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book: Option<BookMeasure>,
    pub transcript: TranscriptStatus,
    /// Errors that nobody released: they block the export.
    pub blocking: usize,
    pub passed: bool,
}

/// A finding a person released for one state of the book.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRelease {
    /// `<rule>@<scope>`.
    pub key: String,
    /// Plan state it was released for; a change of text, voice or montage voids it.
    pub state: String,
    pub reason: String,
    /// `human:<name>`.
    pub by: String,
    pub at_ms: i64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseFile {
    version: u32,
    releases: Vec<CheckRelease>,
}

fn state_of(plan: &RenderPlan) -> String {
    format!("{}:{}", plan.speech_id, plan.montage_id)
}

fn read_small(path: &Path) -> Result<Option<String>, CoreError> {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() <= MAX_FILE_BYTES => {
            Ok(Some(std::fs::read_to_string(path)?))
        }
        Ok(_) => Err(CoreError::CheckProfile("profile_too_large")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn read_releases(root: &Path) -> Result<Vec<CheckRelease>, CoreError> {
    let Some(text) = read_small(&root.join(CHECK_RELEASES_FILE))? else {
        return Ok(Vec::new());
    };
    let file: ReleaseFile =
        serde_json::from_str(&text).map_err(|_| CoreError::InvalidInput("check releases"))?;
    if file.version == 0 || file.version > RELEASES_VERSION {
        return Err(CoreError::InvalidInput("check releases version"));
    }
    Ok(file.releases)
}

/// A key is `<rule>@<scope>`: a rule id such as `A-01` and a short scope of plain characters.
fn valid_key(key: &str) -> bool {
    let Some((rule, scope)) = key.split_once('@') else {
        return false;
    };
    let b = rule.as_bytes();
    b.len() == 4
        && b[0].is_ascii_uppercase()
        && b[1] == b'-'
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit()
        && !scope.is_empty()
        && scope.len() <= 200
        && scope
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '_' | '-'))
}

/// What a check needs beyond the plan: the profile and how roles narrate.
pub(super) struct Gate {
    profile: CheckProfile,
    sources: Vec<&'static str>,
    narration: Narration,
    state: String,
    releases: Vec<CheckRelease>,
}

impl Gate {
    fn load(
        root: &Path,
        plan: &RenderPlan,
        mode: Mode,
        genre: Option<Genre>,
        overlays: &[String],
    ) -> Result<Self, CoreError> {
        let genre = genre.unwrap_or(match mode {
            Mode::SingleNarrator => Genre::Reading,
            Mode::Ensemble => Genre::Drama,
        });
        let mut layers: Vec<&str> = Vec::new();
        let mut sources = vec!["default"];
        let project = read_small(&root.join(CHECK_PROFILE_FILE))?;
        if let Some(p) = &project {
            layers.push(p);
            sources.push("project");
        }
        for o in overlays {
            layers.push(o);
            sources.push("file");
        }
        let profile =
            CheckProfile::load(&layers, genre).map_err(|e| CoreError::CheckProfile(e.code()))?;
        Ok(Self {
            profile,
            sources,
            narration: match mode {
                Mode::SingleNarrator => Narration::AllRoles,
                Mode::Ensemble => Narration::ProfileRoles,
            },
            state: state_of(plan),
            releases: read_releases(root)?,
        })
    }

    fn mark_released(&self, findings: &mut [CheckFinding]) {
        for f in findings {
            f.released = self
                .releases
                .iter()
                .any(|r| r.key == f.key() && r.state == self.state);
        }
    }
}

/// Everything the synchronous part of a check produces.
struct Measured {
    findings: Vec<CheckFinding>,
    skipped: Vec<Skipped>,
    audio: Option<AudioReport>,
}

/// ONML rules and, if every segment has a version, the audio rules over the assembled chapters.
/// `sound` has its gains set (as the export does).
fn measure_book(
    root_store: &SegmentStore,
    plan: &RenderPlan,
    doc: &Document,
    gate: &Gate,
    sound: &SoundPlan,
    trim: &TrimPolicy,
    target: Option<LoudnessTarget>,
) -> Result<Measured, CoreError> {
    let mut findings = check_onml(doc, &gate.profile, gate.narration);
    let mut skipped = Vec::new();
    let missing = plan.speech_nodes().any(|n| {
        root_store
            .record(&n.segment)
            .and_then(|r| r.selected_version())
            .is_none()
    });
    let format = book_format(plan, root_store);
    let (true, Some(format)) = (!missing, format) else {
        skipped.push(Skipped::new(
            &[
                "A-01", "A-02", "A-03", "A-04", "A-05", "A-06", "B-01", "B-02", "B-03", "R-01",
                "R-02", "R-03", "E-01", "E-02",
            ],
            None,
            "segments_missing",
        ));
        return Ok(Measured {
            findings,
            skipped,
            audio: None,
        });
    };
    let target = target.unwrap_or_else(|| AudioCheck::profile_target(&gate.profile));
    let mut audio = AudioCheck::new(&gate.profile, target, true);
    for chapter in &plan.chapters {
        let timed = assemble_chapter_timed(plan, chapter, root_store, trim, format, false, sound)?;
        let spans: Vec<Span> = timed
            .nodes
            .iter()
            .filter_map(|t| {
                let node = plan.node(&t.node)?;
                let NodeKind::Speech(s) = &node.kind else {
                    return None;
                };
                Some(Span {
                    role: sound
                        .groups
                        .get(&s.role)
                        .cloned()
                        .unwrap_or_else(|| s.role.clone()),
                    segment: s.segment.clone(),
                    start_frame: t.start_frame,
                    end_frame: t.end_frame,
                    words: u32::try_from(count_words(&s.speech_text)).unwrap_or(u32::MAX),
                })
            })
            .collect();
        audio.add_scope(&chapter.id, &timed.audio, &spans)?;
    }
    let report = audio.finish();
    findings.extend(report.findings.iter().cloned());
    skipped.extend(report.skipped.iter().cloned());
    Ok(Measured {
        findings,
        skipped,
        audio: Some(report),
    })
}

/// The findings that block an export: errors nobody released. Called by the export after the
/// role gains are set and before anything is written. Empty if the check cannot judge the audio
/// (segments missing; the export gate says so).
pub(super) fn export_gate(
    plan: &RenderPlan,
    doc: &Document,
    gate: &Gate,
    store: &SegmentStore,
    sound: &SoundPlan,
    request: &super::ExportRequest,
) -> Result<Vec<String>, CoreError> {
    let mut m = measure_book(
        store,
        plan,
        doc,
        gate,
        sound,
        &request.trim,
        Some(request.target),
    )?;
    gate.mark_released(&mut m.findings);
    Ok(m.findings
        .iter()
        .filter(|f| f.blocks())
        .map(CheckFinding::key)
        .collect())
}

impl Gate {
    pub(super) async fn for_export<E: Engine + 'static>(
        core: &Core<E>,
        project: ProjectId,
        plan: &RenderPlan,
        root: &Path,
        overlays: &[String],
    ) -> Result<Self, CoreError> {
        let mode = core.casting(project).await?.mode;
        let (root, plan, overlays) = (root.to_path_buf(), plan.clone(), overlays.to_vec());
        tokio::task::spawn_blocking(move || Self::load(&root, &plan, mode, None, &overlays))
            .await
            .map_err(blocking_err)?
    }
}

pub(super) fn blocked_error(keys: Vec<String>) -> CoreError {
    CoreError::CheckBlocked(keys.into_iter().take(MAX_KEYS_IN_ERROR).collect())
}

impl<E: Engine + 'static> Core<E> {
    /// Checks a book: the ONML rules, the audio rules (when every segment has audio) and, with
    /// `asr`, the stored segments against their target text. Read only. Errors:
    /// `plan_findings` (the casting has open findings), `check_profile_*` (an unusable profile).
    pub async fn audiobook_check<T: Transcriber>(
        &self,
        project: ProjectId,
        doc: &Document,
        request: &CheckRequest,
        asr: Option<&T>,
    ) -> Result<CheckReport, CoreError> {
        let plan = self.audiobook_plan(project, doc, request.montage).await?;
        if !plan.ready() {
            return Err(CoreError::PlanBlocked(plan.findings.len()));
        }
        let root = self.open_project(project).await?.root;
        let mode = self.casting(project).await?.mode;
        let mut sound = self.sound_plan(project, &plan).await?;
        let (r, p, d) = (root.clone(), plan.clone(), doc.clone());
        let (genre, overlays, trim, target) = (
            request.genre,
            request.overlays.clone(),
            request.trim,
            request.target,
        );
        let (gate, measured, store) = tokio::task::spawn_blocking(move || {
            let gate = Gate::load(&r, &p, mode, genre, &overlays)?;
            let store = SegmentStore::open(&r)?;
            if let Some(format) = book_format(&p, &store) {
                let t = target.unwrap_or_else(|| AudioCheck::profile_target(&gate.profile));
                set_role_gains(&p, &store, format, &mut sound, &t)?;
            }
            let m = measure_book(&store, &p, &d, &gate, &sound, &trim, target)?;
            Ok::<_, CoreError>((gate, m, store))
        })
        .await
        .map_err(blocking_err)??;
        let Measured {
            mut findings,
            mut skipped,
            audio,
        } = measured;

        let mut transcript = TranscriptStatus {
            status: "not_requested",
            reason: None,
            checked: 0,
            failed: 0,
        };
        if let Some(asr) = asr {
            let store = Arc::new(store);
            let scratch = self.inner.data_dir().join(STAGING_DIR).join("check-asr");
            let language = super::language_of(doc);
            transcript.status = "done";
            for node in plan.speech_nodes() {
                let (st, seg, dir) = (store.clone(), node.segment.clone(), scratch.clone());
                let wav = tokio::task::spawn_blocking(move || write_segment_wav(&st, &seg, &dir))
                    .await
                    .map_err(blocking_err)?;
                let heard = match &wav {
                    Some(path) => asr
                        .transcribe(TranscribeRequest::new(path, language.as_deref()))
                        .await
                        .ok()
                        .map(|t| t.text()),
                    None => None,
                };
                if let Some(path) = &wav {
                    let _ = std::fs::remove_file(path);
                }
                match heard {
                    Some(text) => {
                        transcript.checked += 1;
                        let c = compare_text(&node.speech_text, &text, &request.asr_limits);
                        findings.extend(c.check_findings(&node.segment, &request.asr_limits));
                    }
                    None => {
                        transcript.failed += 1;
                        skipped.push(Skipped::new(
                            &["Q-01", "Q-02", "Q-03"],
                            Some(&format!("segment:{}", node.segment)),
                            "asr_failed",
                        ));
                    }
                }
            }
            let _ = std::fs::remove_dir(&scratch);
            if transcript.checked == 0 {
                transcript.status = "skipped";
                transcript.reason = Some("no segment could be recognized".into());
            }
        } else if let Some(reason) = &request.asr_unavailable {
            transcript.status = "skipped";
            transcript.reason = Some(reason.clone());
            skipped.push(Skipped::new(
                &["Q-01", "Q-02", "Q-03"],
                None,
                "no_asr_model",
            ));
        }

        gate.mark_released(&mut findings);
        let blocking = findings.iter().filter(|f| f.blocks()).count();
        let (scopes, roles, book) = match audio {
            Some(a) => (a.scopes, a.roles, a.book),
            None => (Vec::new(), Vec::new(), None),
        };
        Ok(CheckReport {
            format: "nifelheim-check-report",
            version: 1,
            profile: ProfileInfo {
                name: gate.profile.name.clone(),
                version: gate.profile.version,
                genre: gate.profile.genre,
                sources: gate.sources.clone(),
            },
            state: gate.state.clone(),
            findings,
            skipped,
            scopes,
            roles,
            book,
            transcript,
            blocking,
            passed: blocking == 0,
        })
    }

    /// A person releases one finding of the current state of the book, with a reason. The
    /// release holds until text, voice or montage change. Only a person (`release_requires_human`
    /// for an agent). Errors: `invalid_input` (key or reason).
    pub async fn audiobook_check_release(
        &self,
        project: ProjectId,
        doc: &Document,
        montage: MontageOptions,
        key: &str,
        reason: &str,
        actor: &Actor,
    ) -> Result<CheckRelease, CoreError> {
        actor.require_human("release")?;
        if !valid_key(key) {
            return Err(CoreError::InvalidInput("check finding key"));
        }
        let reason = reason.trim();
        if reason.is_empty() || reason.chars().count() > MAX_REASON_CHARS {
            return Err(CoreError::InvalidInput("release reason"));
        }
        let plan = self.audiobook_plan(project, doc, montage).await?;
        let root = self.open_project(project).await?.root;
        let release = CheckRelease {
            key: key.to_owned(),
            state: state_of(&plan),
            reason: reason.to_owned(),
            by: actor.by(),
            at_ms: now_ms(),
        };
        let entry = release.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = RELEASE_FILE.lock().unwrap_or_else(|e| e.into_inner());
            let mut all = read_releases(&root)?;
            all.retain(|r| r.key != entry.key);
            all.push(entry);
            let mut bytes = serde_json::to_vec_pretty(&ReleaseFile {
                version: RELEASES_VERSION,
                releases: all,
            })
            .map_err(|_| CoreError::InvalidInput("check releases"))?;
            bytes.push(b'\n');
            write_atomic(&root.join(CHECK_RELEASES_FILE), &bytes)?;
            Ok::<_, CoreError>(())
        })
        .await
        .map_err(blocking_err)??;
        Ok(release)
    }

    /// The releases of the project, also those of earlier states (they no longer hold).
    pub async fn audiobook_check_releases(
        &self,
        project: ProjectId,
    ) -> Result<Vec<CheckRelease>, CoreError> {
        let root = self.open_project(project).await?.root;
        tokio::task::spawn_blocking(move || read_releases(&root))
            .await
            .map_err(blocking_err)?
    }
}

/// The selected version of `segment` as a WAV in `dir`; `None` if it cannot be written.
fn write_segment_wav(store: &SegmentStore, segment: &str, dir: &Path) -> Option<PathBuf> {
    let v = store.record(segment)?.selected_version()?;
    let wav = encode_wav(&store.read(v).ok()?).ok()?;
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("{segment}.wav"));
    std::fs::write(&path, wav).ok()?;
    Some(path)
}
