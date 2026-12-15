//! Translation engine contract (`DUB-05`, KANN): only a trait. The default is local or manual
//! (`VideoProject::add_track` with texts the user supplies). An engine that sends text off the
//! machine ([`EngineKind::External`]) runs only after the user confirmed exactly the
//! [`Disclosure`] it produces: the engine, the languages and the number of segments and
//! characters that would leave. Without a matching [`Consent`] nothing is sent, and the engine
//! is not even called.

use std::{
    collections::BTreeMap,
    fmt,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use serde::{Deserialize, Serialize};

use crate::{TranslationRecord, VideoError, VideoProject, codes};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    /// Runs on this machine; no text leaves it.
    Local,
    /// Sends the text to a service outside this machine.
    External,
}

#[derive(Clone, PartialEq, Eq)]
pub struct TranslateRequest {
    pub source: String,
    pub target: String,
    /// Segment id and text. User content: redacted from `Debug`.
    pub items: Vec<(String, String)>,
}

impl fmt::Debug for TranslateRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TranslateRequest")
            .field("source", &self.source)
            .field("target", &self.target)
            .field("items", &self.items.len())
            .finish()
    }
}

/// A translation engine. `translate` returns the text per segment id.
pub trait Translator: Send + Sync {
    /// Short stable name shown in the disclosure and recorded in the project.
    fn id(&self) -> &str;
    fn kind(&self) -> EngineKind;
    fn translate(
        &self,
        request: TranslateRequest,
    ) -> impl std::future::Future<Output = Result<BTreeMap<String, String>, VideoError>> + Send;
}

/// What a translation run would hand to the engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Disclosure {
    pub engine: String,
    pub external: bool,
    pub source: String,
    pub target: String,
    pub segments: u32,
    pub characters: u64,
}

/// The user's confirmation of one [`Disclosure`]. It covers exactly that engine, those
/// languages and at most that much text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Consent(Disclosure);

impl Consent {
    /// To be created by the adapter only after the user saw the disclosure and said yes.
    pub fn confirm(disclosure: &Disclosure) -> Self {
        Self(disclosure.clone())
    }
}

/// The disclosure of translating `from` into `to` with `engine`.
pub fn disclosure<T: Translator>(
    project: &VideoProject,
    from: &str,
    to: &str,
    engine: &T,
) -> Result<Disclosure, VideoError> {
    let t = project.track(from)?;
    Ok(Disclosure {
        engine: engine.id().to_owned(),
        external: engine.kind() == EngineKind::External,
        source: from.to_owned(),
        target: to.to_owned(),
        segments: u32::try_from(t.segments.len()).unwrap_or(u32::MAX),
        characters: t
            .segments
            .iter()
            .map(|s| s.text.chars().count() as u64)
            .sum(),
    })
}

/// Translates track `from` into the new track `to`. A local engine runs without further ado.
/// An external engine needs a `consent` that equals the disclosure of this very run; otherwise
/// the result is `consent_required` and the engine is not called.
pub async fn translate_track<T: Translator>(
    project: &mut VideoProject,
    from: &str,
    to: &str,
    engine: &T,
    consent: Option<&Consent>,
) -> Result<(), VideoError> {
    let d = disclosure(project, from, to, engine)?;
    if d.external && consent.is_none_or(|c| c.0 != d) {
        return Err(VideoError::invalid(codes::CONSENT_REQUIRED));
    }
    let source = project.track(from)?;
    let request = TranslateRequest {
        source: from.to_owned(),
        target: to.to_owned(),
        items: source
            .segments
            .iter()
            .map(|s| (s.id.clone(), s.text.clone()))
            .collect(),
    };
    let texts = engine.translate(request).await?;
    project
        .add_track(to, from, &texts, BTreeMap::new())
        .map_err(|e| {
            if e.code() == codes::SCRIPT_INVALID {
                VideoError::failure(codes::TRANSLATION_FAILED)
            } else {
                e
            }
        })?;
    project.translations.push(TranslationRecord {
        track: to.to_owned(),
        from: from.to_owned(),
        engine: d.engine,
        external: d.external,
        segments: d.segments,
        characters: d.characters,
    });
    Ok(())
}

/// Translator for tests: answers `<target>: <text>` and counts what it received. Says nothing
/// about translation quality.
pub struct FakeTranslator {
    id: String,
    kind: EngineKind,
    calls: AtomicUsize,
    received_chars: AtomicUsize,
    log: Mutex<Vec<String>>,
}

impl FakeTranslator {
    pub fn new(id: &str, kind: EngineKind) -> Self {
        Self {
            id: id.to_owned(),
            kind,
            calls: AtomicUsize::new(0),
            received_chars: AtomicUsize::new(0),
            log: Mutex::default(),
        }
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Characters the engine received in total: what "went out".
    pub fn received_chars(&self) -> usize {
        self.received_chars.load(Ordering::SeqCst)
    }
}

impl Translator for FakeTranslator {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> EngineKind {
        self.kind
    }

    async fn translate(
        &self,
        request: TranslateRequest,
    ) -> Result<BTreeMap<String, String>, VideoError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.log.lock().expect("lock").push(request.target.clone());
        self.received_chars.fetch_add(
            request.items.iter().map(|(_, t)| t.chars().count()).sum(),
            Ordering::SeqCst,
        );
        Ok(request
            .items
            .into_iter()
            .map(|(id, t)| (id, format!("{}: {t}", request.target)))
            .collect())
    }
}
