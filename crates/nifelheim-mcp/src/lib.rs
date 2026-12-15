//! MCP adapter over the shared service (ADR 0015).
//!
//! Every tool is one call of [`nifelheim_api::Service`]; rights check (`voice_for_production`),
//! path policy, model integrity and error classes are the service's and the core's, so REST,
//! CLI and MCP agree. A failed call is a tool result with `isError` and the structured error
//! `{class, code, message}`, not a protocol error. Tools return ids and relative paths, never
//! audio. Nothing is written to stdout except the protocol.

use nifelheim_api::{
    Actor, ApiError, Service,
    dto::{
        AnalyzeManuscriptRequest, CheckQualityRequest, CheckQualityResponse, ErrorBody,
        JobAssetsResponse, JobEvent, JobResponse, LocksRequest, LocksResponse, ManuscriptSummary,
        ModelsResponse, PlanBookRequest, PlanBookResponse, ProductionStatusRequest,
        ProductionStatusResponse, RelockRequest, RelockResponse, RenderBookRequest,
        RenderBookResponse, SpeechRequest, SpeechResult, TranscribeAudioRequest,
        TranscribeAudioResponse, UnlockRequest, UnlockResponse, ValidateOnmlRequest,
        ValidateOnmlResponse, VideoDubRequest, VideoDubResponse, VoicesResponse,
    },
};
use nifelheim_engine::Engine;
use rmcp::{
    RoleServer, ServerHandler,
    handler::server::wrapper::{Json, Parameters},
    model::{
        CallToolResult, Implementation, ProgressNotificationParam, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use rmcp;

/// The names of the tools, in the order of the ADR.
pub const TOOLS: [&str; 16] = [
    "list_models",
    "list_voices",
    "generate_speech",
    "transcribe_audio",
    "validate_onml",
    "analyze_manuscript",
    "plan_audiobook",
    "render_audiobook",
    "get_production_status",
    "get_locks",
    "unlock_approved",
    "relock_approved",
    "render_video",
    "check_audio_quality",
    "get_job_status",
    "get_job_assets",
];

/// Input of `get_job_status`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobStatusRequest {
    /// Job id as returned by `generate_speech` or the CLI.
    pub job_id: String,
}

/// The progress notification of a job event: segments done (plus the fraction of the running
/// segment) of the total. Only a value above `last` is sent, as the protocol wants it to rise.
fn progress_note(
    token: &rmcp::model::ProgressToken,
    event: &JobEvent,
    last: f64,
) -> Option<ProgressNotificationParam> {
    let JobEvent::Progress {
        segments_done,
        segments_total,
        step_completed,
        step_total,
        ..
    } = event
    else {
        return None;
    };
    let fraction = if *step_total > 0 {
        f64::from(*step_completed.min(step_total)) / f64::from(*step_total)
    } else {
        0.0
    };
    let progress = f64::from(*segments_done) + fraction.min(0.999);
    if progress <= last {
        return None;
    }
    Some(
        ProgressNotificationParam::new(token.clone(), progress)
            .with_total(f64::from(*segments_total))
            .with_message(format!("segment {segments_done} of {segments_total}")),
    )
}

/// Sends `notifications/progress` of one tool call, in order and before the tool's result: notes
/// are queued synchronously and sent by one task. Exists only if the client asked for progress
/// with a `progressToken` in `_meta`.
struct Notifier {
    token: rmcp::model::ProgressToken,
    tx: tokio::sync::mpsc::UnboundedSender<ProgressNotificationParam>,
    task: tokio::task::JoinHandle<()>,
}

impl Notifier {
    fn start(context: &RequestContext<RoleServer>) -> Option<Self> {
        let token = context.meta.get_progress_token()?;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ProgressNotificationParam>();
        let peer = context.peer.clone();
        let task = tokio::spawn(async move {
            while let Some(note) = rx.recv().await {
                if peer.notify_progress(note).await.is_err() {
                    break;
                }
            }
        });
        Some(Self { token, tx, task })
    }

    fn send(&self, note: ProgressNotificationParam) {
        let _ = self.tx.send(note);
    }

    /// Waits until every queued note is sent.
    async fn finish(self) {
        drop(self.tx);
        let _ = self.task.await;
    }
}

/// The tool error: structured, with `isError`.
fn failed(error: ApiError) -> CallToolResult {
    let body = serde_json::to_value(ErrorBody::from(error)).unwrap_or_default();
    CallToolResult::structured_error(body)
}

fn done<T>(result: Result<T, ApiError>) -> Result<Json<T>, CallToolResult> {
    result.map(Json).map_err(failed)
}

/// The MCP server: a handle on the shared service.
pub struct NifelheimMcp<E: Engine + 'static> {
    service: Service<E>,
}

impl<E: Engine + 'static> Clone for NifelheimMcp<E> {
    fn clone(&self) -> Self {
        Self::new(self.service.clone())
    }
}

impl<E: Engine + 'static> NifelheimMcp<E> {
    pub fn new(service: Service<E>) -> Self {
        Self { service }
    }

    /// The service for the client of this session. Every MCP client is an agent (ADR 0021),
    /// named `mcp:<client name from initialize>`; the name comes from the protocol handshake,
    /// never from a tool argument or a prompt.
    fn acting(&self, context: &RequestContext<RoleServer>) -> Service<E> {
        let client = context
            .peer
            .peer_info()
            .map_or_else(|| "unknown".to_owned(), |i| i.client_info.name.clone());
        self.service
            .acting_as(Actor::agent(&format!("mcp:{client}")))
    }
}

#[tool_router]
impl<E: Engine + 'static> NifelheimMcp<E> {
    #[tool(
        description = "List the catalog models with installation state, license status and compatibility with this Mac.",
        annotations(read_only_hint = true)
    )]
    async fn list_models(&self) -> Result<Json<ModelsResponse>, CallToolResult> {
        Ok(Json(ModelsResponse::new(self.service.list_models().await)))
    }

    #[tool(
        description = "List the voice profiles with their rights state (`production_ready`, `block`). Only a confirmed profile can be used for production, and only after a person accepted the terms of use (`terms_not_accepted`).",
        annotations(read_only_hint = true)
    )]
    async fn list_voices(&self) -> Result<Json<VoicesResponse>, CallToolResult> {
        done(self.service.list_voices().await.map(VoicesResponse::new))
    }

    #[tool(
        description = "Synthesize text with a catalog model and optionally a voice profile (`voice`) or a built-in speaker of the model (`fixed_voice`, ids under `fixed_voices` of `list_models`); waits for the job. Returns the job id, state and the relative path of the audio, never the audio itself. Blank lines separate segments. With a `progressToken` in `_meta` the server sends `notifications/progress` (segments done of total) while the job runs."
    )]
    async fn generate_speech(
        &self,
        Parameters(req): Parameters<SpeechRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<SpeechResult>, CallToolResult> {
        let Some(notifier) = Notifier::start(&context) else {
            return done(self.service.generate_speech(req).await);
        };
        let mut last = -1.0_f64;
        let result = self
            .service
            .generate_speech_watched(req, |event| {
                if let Some(note) = progress_note(&notifier.token, &event, last) {
                    last = note.progress;
                    notifier.send(note);
                }
            })
            .await;
        notifier.finish().await;
        done(result)
    }

    #[tool(
        description = "Transcribe a WAV file below the allowed roots with the configured local recognizer."
    )]
    async fn transcribe_audio(
        &self,
        Parameters(req): Parameters<TranscribeAudioRequest>,
    ) -> Result<Json<TranscribeAudioResponse>, CallToolResult> {
        done(self.service.transcribe_audio(req).await)
    }

    #[tool(
        description = "Validate an ONML 1.0 document (inline or by path). Findings are a result (`valid: false` with diagnostics), not an error.",
        annotations(read_only_hint = true)
    )]
    async fn validate_onml(
        &self,
        Parameters(req): Parameters<ValidateOnmlRequest>,
    ) -> Result<Json<ValidateOnmlResponse>, CallToolResult> {
        done(self.service.validate_onml(req))
    }

    #[tool(
        description = "Import a manuscript (txt, md, epub) and report its structure and hashes. The result contains no manuscript text.",
        annotations(read_only_hint = true)
    )]
    async fn analyze_manuscript(
        &self,
        Parameters(req): Parameters<AnalyzeManuscriptRequest>,
    ) -> Result<Json<ManuscriptSummary>, CallToolResult> {
        done(self.service.analyze_manuscript(req).await)
    }

    #[tool(
        description = "Plan an audiobook render from ONML and casting: chapters, segments, cache ids and blocking findings (missing voice confirmation, missing voice). Nothing is synthesized.",
        annotations(read_only_hint = true)
    )]
    async fn plan_audiobook(
        &self,
        Parameters(req): Parameters<PlanBookRequest>,
    ) -> Result<Json<PlanBookResponse>, CallToolResult> {
        done(self.service.plan_audiobook(req).await)
    }

    #[tool(
        description = "Render an audiobook project (resumable, with quality check). Blocked by the same findings as `plan_audiobook`. Runs in the call; with a `progressToken` in `_meta` the server sends `notifications/progress` (speech parts finished of those planned, once per model batch). Approved parts are locked: they are left out (`skipped_locked`) and naming one in `allow_replace` or `rerender` fails with `approved_locked` until `unlock_approved` lifted the lock."
    )]
    async fn render_audiobook(
        &self,
        Parameters(req): Parameters<RenderBookRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<RenderBookResponse>, CallToolResult> {
        let service = self.acting(&context);
        let Some(notifier) = Notifier::start(&context) else {
            return done(service.render_audiobook(req).await);
        };
        let mut last = -1.0_f64;
        let result = service
            .render_audiobook_watched(req, |segments_done, segments_total| {
                let progress = f64::from(segments_done);
                if progress > last {
                    last = progress;
                    notifier.send(
                        ProgressNotificationParam::new(notifier.token.clone(), progress)
                            .with_total(f64::from(segments_total))
                            .with_message(format!("part {segments_done} of {segments_total}")),
                    );
                }
            })
            .await;
        notifier.finish().await;
        done(result)
    }

    #[tool(
        description = "Production state of an audiobook project: progress (0 to 100 %, weighted by characters of the spoken text) per work, chapter, role, model and pass, the state of every part (planned, rendered, checked, approved, stale, faulty, rejected) and whether the export is open. Reads only; contains ids and percentages, no text.",
        annotations(read_only_hint = true)
    )]
    async fn get_production_status(
        &self,
        Parameters(req): Parameters<ProductionStatusRequest>,
    ) -> Result<Json<ProductionStatusResponse>, CallToolResult> {
        done(self.service.production_status(req).await)
    }

    #[tool(
        description = "Lock state of an audiobook project: per part, chapter and work `locked` (approved, agents may not change it), `unlocked` (the lock was lifted and can be set again while the part is unchanged) or `open` (not approved). Reads only; ids, states and counts, no text.",
        annotations(read_only_hint = true)
    )]
    async fn get_locks(
        &self,
        Parameters(req): Parameters<LocksRequest>,
    ) -> Result<Json<LocksResponse>, CallToolResult> {
        done(self.service.production_locks(req).await)
    }

    #[tool(
        description = "Lift the lock of approved parts (`scope`: `segment:<id>`, `chapter:<id>`, `pass:<id>` or `all`) so they can be changed. An explicit step of its own, never part of another tool; a `reason` is required and goes to the project protocol and the Studio notice. A text snapshot is taken first. Limited per hour. The release of a part stays with a person: changed parts have to be approved again by one."
    )]
    async fn unlock_approved(
        &self,
        Parameters(req): Parameters<UnlockRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<UnlockResponse>, CallToolResult> {
        done(self.acting(&context).unlock_approved(req).await)
    }

    #[tool(
        description = "Set the lock of approved parts again (`scope` as in `unlock_approved`). Works only for parts that are unchanged since the unlock; changed parts are reported in `changed`."
    )]
    async fn relock_approved(
        &self,
        Parameters(req): Parameters<RelockRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<RelockResponse>, CallToolResult> {
        done(self.acting(&context).relock_approved(req).await)
    }

    #[tool(
        description = "Synthesize the voice-over track of a video project directory and mix it. Runs in the call. With a `progressToken` in `_meta` the server sends `notifications/progress` (lines synthesized so far, total unknown)."
    )]
    async fn render_video(
        &self,
        Parameters(req): Parameters<VideoDubRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<VideoDubResponse>, CallToolResult> {
        let Some(notifier) = Notifier::start(&context) else {
            return done(self.service.dub_video(req).await);
        };
        let result = self
            .service
            .dub_video_watched(req, &|n| {
                notifier.send(
                    ProgressNotificationParam::new(notifier.token.clone(), f64::from(n))
                        .with_message(format!("line {n} synthesized")),
                );
            })
            .await;
        notifier.finish().await;
        done(result)
    }

    #[tool(
        description = "Measure a WAV file (duration, peak, loudness, silence, clipping) and report findings.",
        annotations(read_only_hint = true)
    )]
    async fn check_audio_quality(
        &self,
        Parameters(req): Parameters<CheckQualityRequest>,
    ) -> Result<Json<CheckQualityResponse>, CallToolResult> {
        done(self.service.check_audio_quality(req).await)
    }

    #[tool(
        description = "State and progress of a job. The id is the same as in the CLI and the REST API.",
        annotations(read_only_hint = true)
    )]
    async fn get_job_status(
        &self,
        Parameters(req): Parameters<JobStatusRequest>,
    ) -> Result<Json<JobResponse>, CallToolResult> {
        done(
            self.service
                .get_job(&req.job_id)
                .await
                .map(JobResponse::new),
        )
    }

    #[tool(
        description = "The assets a job confirmed so far: relative path, SHA-256 and size of each audio file, ordered by path, plus the job summary. Reads only; never the audio itself.",
        annotations(read_only_hint = true)
    )]
    async fn get_job_assets(
        &self,
        Parameters(req): Parameters<JobStatusRequest>,
    ) -> Result<Json<JobAssetsResponse>, CallToolResult> {
        done(self.service.job_assets(&req.job_id).await)
    }
}

#[tool_handler]
impl<E: Engine + 'static> ServerHandler for NifelheimMcp<E> {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("nifelheim", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Local speech production. Tools return ids and relative paths, never audio. \
                 Voices need the confirmation of their rights, and a person must have accepted the terms of use (`nifelheim terms accept`), before production.",
            )
    }
}

/// Serves `service` on stdin/stdout until the client leaves.
pub async fn serve_stdio<E: Engine + 'static>(service: Service<E>) -> std::io::Result<()> {
    use rmcp::ServiceExt;
    let running = NifelheimMcp::new(service)
        .serve(rmcp::transport::stdio())
        .await
        .map_err(std::io::Error::other)?;
    running.waiting().await.map_err(std::io::Error::other)?;
    Ok(())
}

/// The streamable HTTP service for `/mcp`. The router that mounts it must be behind the REST
/// guard (loopback peer, Host, token); `port` is the one the listener is bound to.
pub fn http_service<E: Engine + 'static>(
    service: Service<E>,
    port: u16,
) -> rmcp::transport::streamable_http_server::tower::StreamableHttpService<
    NifelheimMcp<E>,
    rmcp::transport::streamable_http_server::session::local::LocalSessionManager,
> {
    use rmcp::transport::streamable_http_server::{
        session::local::LocalSessionManager,
        tower::{StreamableHttpServerConfig, StreamableHttpService},
    };
    let hosts = ["127.0.0.1", "localhost", "[::1]"]
        .into_iter()
        .map(|h| format!("{h}:{port}"));
    StreamableHttpService::new(
        move || Ok(NifelheimMcp::new(service.clone())),
        std::sync::Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default().with_allowed_hosts(hosts),
    )
}
