//! The REST adapter (ADR 0014): routes, the loopback and token guard, and SSE.
//!
//! Handlers only decode, call [`Service`] and encode. Everything else is the service's and the
//! core's.

use std::{collections::HashSet, convert::Infallible, net::SocketAddr, sync::Arc};

use axum::{
    Json, Router,
    extract::{
        ConnectInfo, DefaultBodyLimit, FromRequest, Path, Request, State,
        multipart::{Field, Multipart, MultipartError},
    },
    http::{HeaderName, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event as SseEvent, KeepAlive, Sse},
    },
    routing::{get, post},
};
use nifelheim_engine::Engine;
use tokio::sync::{broadcast, mpsc};
use tokio_stream::wrappers::ReceiverStream;

use crate::{
    auth::{Token, validate_bind},
    dto::{
        AnalyzeManuscriptRequest, ApiError, CheckQualityRequest, CloneVoiceRequest,
        CreateProjectRequest, DesignVoiceRequest, ErrorBody, HealthResponse, JobAssetsResponse,
        JobEvent, JobRequest, JobResponse, JobsResponse, LocksRequest, ModelsResponse,
        PlanBookRequest, ProductionStatusRequest, ProjectResponse, ProjectsResponse, RelockRequest,
        RenderBookRequest, SpeechRequest, TranscribeAudioRequest, UnlockRequest,
        ValidateOnmlRequest, VideoDubRequest, VoiceResponse, VoicesResponse, is_resting,
    },
    limit::{Limiter, RateLimit, refusal},
    service::{MAX_UPLOAD_BYTES, Service},
};

/// Largest request body.
pub const MAX_BODY_BYTES: usize = 16 << 20;

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
        let mut response = (status, Json(ErrorBody::from(self))).into_response();
        if status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }
}

/// JSON body whose rejection is the unified error, not axum's plain text.
pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, ApiError> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                Err(ApiError::too_large())
            }
            Err(_) => Err(ApiError::bad_request()),
        }
    }
}

/// What the guard checks of every request.
#[derive(Clone)]
pub struct Guard {
    token: Arc<Token>,
    hosts: Arc<HashSet<String>>,
    limiter: Option<Arc<Limiter>>,
}

impl Guard {
    /// `bound` is the address the listener is bound to; it must be loopback. The default
    /// request limit applies (see [`Guard::with_rate_limit`]).
    pub fn new(token: Token, bound: SocketAddr) -> Result<Self, ApiError> {
        validate_bind(bound)?;
        let port = bound.port();
        let hosts = ["127.0.0.1", "localhost", "[::1]"]
            .into_iter()
            .map(|h| format!("{h}:{port}"))
            .collect();
        Ok(Self {
            token: Arc::new(token),
            hosts: Arc::new(hosts),
            limiter: Some(Arc::new(Limiter::new(RateLimit::default()))),
        })
    }

    /// Sets the request limit of this process (`None`: no limit). Clones of the guard share it.
    pub fn with_rate_limit(mut self, limit: Option<RateLimit>) -> Self {
        self.limiter = limit.map(|l| Arc::new(Limiter::new(l)));
        self
    }
}

/// The unlimited health route.
const HEALTH_PATH: &str = "/v1/health";

/// Peer must be loopback, `Host` must be a loopback name with the bound port (DNS rebinding),
/// and the bearer token must match. Then the request limit applies (not to health). Nothing
/// past this layer runs otherwise.
async fn guard(State(g): State<Guard>, req: Request, next: Next) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    if !peer.is_some_and(|a| a.ip().is_loopback()) {
        return ApiError::forbidden().into_response();
    }
    if let Some(host) = req.headers().get(header::HOST) {
        let allowed = host
            .to_str()
            .is_ok_and(|h| g.hosts.contains(&h.to_ascii_lowercase()));
        if !allowed {
            return ApiError::forbidden().into_response();
        }
    }
    let presented = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if !presented.is_some_and(|t| g.token.verify(t)) {
        return ApiError::unauthorized().into_response();
    }
    if let Some(limiter) = &g.limiter
        && req.uri().path() != HEALTH_PATH
        && let Err(wait) = limiter.check()
    {
        let (error, seconds) = refusal(wait);
        let mut response = error.into_response();
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        return response;
    }
    next.run(req).await
}

/// Puts the guard in front of every route of `router` (also of nested services such as MCP).
pub fn protect(router: Router, guard_config: Guard) -> Router {
    router.layer(middleware::from_fn_with_state(guard_config, guard))
}

/// The routes of the API without the guard (see [`router`]).
pub fn routes<E: Engine + 'static>(service: Service<E>) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/models", get(models::<E>))
        .route("/v1/voices", get(voices::<E>))
        .route("/v1/voices/clone", post(clone_voice::<E>))
        .route("/v1/voices/design", post(design_voice::<E>))
        .route(
            "/v1/projects",
            get(list_projects::<E>).post(create_project::<E>),
        )
        .route("/v1/audio/speech", post(speech::<E>))
        .route(
            "/v1/audio/transcriptions",
            // Room for the upload and its form around it; the file itself is capped by the
            // service. The JSON branch is limited to `MAX_BODY_BYTES` in the handler.
            post(transcribe::<E>)
                .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES as usize + (1 << 20))),
        )
        .route("/v1/audio/quality", post(quality::<E>))
        .route("/v1/onml/validate", post(validate_onml::<E>))
        .route("/v1/manuscripts/analyze", post(analyze_manuscript::<E>))
        .route("/v1/audiobooks/plan", post(plan_audiobook::<E>))
        .route("/v1/audiobooks/render", post(render_audiobook::<E>))
        .route("/v1/audiobooks/production", post(production_status::<E>))
        .route("/v1/audiobooks/locks", post(production_locks::<E>))
        .route("/v1/audiobooks/locks/unlock", post(unlock_approved::<E>))
        .route("/v1/audiobooks/locks/relock", post(relock_approved::<E>))
        .route("/v1/video/dub", post(dub_video::<E>))
        .route("/v1/jobs", get(list_jobs::<E>).post(submit_job::<E>))
        .route("/v1/jobs/{id}", get(get_job::<E>).delete(cancel_job::<E>))
        .route("/v1/jobs/{id}/assets", get(job_assets::<E>))
        .route("/v1/jobs/{id}/audio", get(job_audio::<E>))
        .route("/v1/jobs/{id}/pause", post(pause_job::<E>))
        .route("/v1/jobs/{id}/resume", post(resume_job::<E>))
        .route("/v1/jobs/{id}/events", get(job_events::<E>))
        .route("/v1/events", get(all_events::<E>))
        .fallback(|| async { ApiError::not_found("route") })
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(service)
}

/// The API behind the guard.
pub fn router<E: Engine + 'static>(service: Service<E>, guard_config: Guard) -> Router {
    protect(routes(service), guard_config)
}

/// Binds a loopback address; anything else is refused before a socket is opened.
pub async fn bind(addr: SocketAddr) -> Result<tokio::net::TcpListener, ApiError> {
    validate_bind(addr)?;
    tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|_| ApiError::failure("bind_failed", "the address cannot be bound"))
}

/// Serves `router` until `shutdown` resolves. The peer address is what the guard checks.
pub async fn serve(
    listener: tokio::net::TcpListener,
    router: Router,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

type Svc<E> = State<Service<E>>;

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse::ok())
}

async fn models<E: Engine + 'static>(State(s): Svc<E>) -> Json<ModelsResponse> {
    Json(ModelsResponse::new(s.list_models().await))
}

async fn voices<E: Engine + 'static>(State(s): Svc<E>) -> Result<Json<VoicesResponse>, ApiError> {
    Ok(Json(VoicesResponse::new(s.list_voices().await?)))
}

async fn clone_voice<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<CloneVoiceRequest>,
) -> Result<(StatusCode, Json<VoiceResponse>), ApiError> {
    Ok((
        StatusCode::CREATED,
        Json(VoiceResponse::new(s.clone_voice(req).await?)),
    ))
}

async fn design_voice<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<DesignVoiceRequest>,
) -> Result<(StatusCode, Json<VoiceResponse>), ApiError> {
    Ok((
        StatusCode::CREATED,
        Json(VoiceResponse::new(s.design_voice(req).await?)),
    ))
}

async fn list_projects<E: Engine + 'static>(
    State(s): Svc<E>,
) -> Result<Json<ProjectsResponse>, ApiError> {
    Ok(Json(ProjectsResponse::new(s.list_projects().await?)))
}

async fn create_project<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<CreateProjectRequest>,
) -> Result<(StatusCode, Json<ProjectResponse>), ApiError> {
    Ok((
        StatusCode::CREATED,
        Json(ProjectResponse::new(s.create_project(&req.name).await?)),
    ))
}

fn job_id_header(id: &str) -> Result<HeaderValue, ApiError> {
    HeaderValue::from_str(id).map_err(|_| ApiError::failure("internal", "invalid job id"))
}

fn wav_response(job_id: &str, voice: Option<&str>, wav: Vec<u8>) -> Result<Response, ApiError> {
    let mut response = (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("audio/wav")),
            (
                HeaderName::from_static("x-nifelheim-job-id"),
                job_id_header(job_id)?,
            ),
        ],
        wav,
    )
        .into_response();
    // `profile:<id>` or `fixed:<id>`: ids only, never names or text.
    if let Some(voice) = voice {
        response.headers_mut().insert(
            HeaderName::from_static("x-nifelheim-voice"),
            HeaderValue::from_str(voice)
                .map_err(|_| ApiError::failure("internal", "invalid voice id"))?,
        );
    }
    Ok(response)
}

/// OpenAI-compatible subset: the answer is the audio. With `"async": true` it is the job.
async fn speech<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<SpeechRequest>,
) -> Result<Response, ApiError> {
    if req.run_async == Some(true) {
        let job = s.submit_speech(req).await?;
        return Ok((StatusCode::ACCEPTED, Json(JobResponse::new(job))).into_response());
    }
    let out = s.speak(req).await?;
    wav_response(&out.job.job_id, out.job.voice.as_deref(), out.audio.wav)
}

/// `POST /v1/audio/transcriptions`: either JSON with a validated path (as before) or the
/// OpenAI-compatible `multipart/form-data` upload (`file`, optional `model`, `language`,
/// `response_format`). Anything else in the form is refused.
async fn transcribe<E: Engine + 'static>(
    State(s): Svc<E>,
    req: Request,
) -> Result<Response, ApiError> {
    let multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().starts_with("multipart/form-data"));
    if !multipart {
        let bytes = axum::body::to_bytes(req.into_body(), MAX_BODY_BYTES)
            .await
            .map_err(|_| ApiError::too_large())?;
        let body: TranscribeAudioRequest =
            serde_json::from_slice(&bytes).map_err(|_| ApiError::bad_request())?;
        return Ok(Json(s.transcribe_audio(body).await?).into_response());
    }
    let mut form = Multipart::from_request(req, &())
        .await
        .map_err(|_| ApiError::bad_request())?;
    let mut upload = None;
    let (mut language, mut model, mut format) = (None, None, None);
    let mut fields = 0;
    while let Some(mut field) = form.next_field().await.map_err(multipart_error)? {
        fields += 1;
        if fields > MAX_FORM_FIELDS {
            return Err(ApiError::bad_request());
        }
        let name = field.name().unwrap_or_default().to_owned();
        match name.as_str() {
            "file" if upload.is_none() => {
                // Refused before the first byte is stored when nothing can transcribe.
                let mut up = s.begin_upload().await?;
                while let Some(chunk) = field.chunk().await.map_err(multipart_error)? {
                    up.push(&chunk).await?;
                }
                upload = Some(up);
            }
            "model" if model.is_none() => model = Some(text_field(&mut field).await?),
            "language" if language.is_none() => language = Some(text_field(&mut field).await?),
            "response_format" if format.is_none() => format = Some(text_field(&mut field).await?),
            _ => {
                return Err(ApiError::invalid(
                    "invalid_field",
                    "a form field is not allowed",
                ));
            }
        }
    }
    // The recognizer of the gateway answers; `model` is accepted for client compatibility only.
    if model.is_some_and(|m| m.is_empty() || m.len() > 128 || !m.chars().all(is_model_char)) {
        return Err(ApiError::invalid_argument("model"));
    }
    if format.is_some_and(|f| f != "json") {
        return Err(ApiError::unsupported(
            "unsupported_response_format",
            "only response_format json is supported",
        ));
    }
    let upload = upload.ok_or_else(|| ApiError::invalid_argument("file"))?;
    Ok(Json(s.transcribe_upload(upload, language.as_deref()).await?).into_response())
}

/// Most fields a transcription form may carry.
const MAX_FORM_FIELDS: usize = 8;
/// Longest text field of a form.
const MAX_FORM_TEXT: usize = 256;

fn is_model_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/')
}

/// A cut-off, malformed or oversized form is the client's error, never the server's.
fn multipart_error(e: MultipartError) -> ApiError {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::too_large()
    } else {
        ApiError::bad_request()
    }
}

async fn text_field(field: &mut Field<'_>) -> Result<String, ApiError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(multipart_error)? {
        if bytes.len() + chunk.len() > MAX_FORM_TEXT {
            return Err(ApiError::bad_request());
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| ApiError::bad_request())
}

async fn quality<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<CheckQualityRequest>,
) -> Result<Response, ApiError> {
    Ok(Json(s.check_audio_quality(req).await?).into_response())
}

async fn validate_onml<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<ValidateOnmlRequest>,
) -> Result<Response, ApiError> {
    Ok(Json(s.validate_onml(req)?).into_response())
}

async fn analyze_manuscript<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<AnalyzeManuscriptRequest>,
) -> Result<Response, ApiError> {
    Ok(Json(s.analyze_manuscript(req).await?).into_response())
}

async fn plan_audiobook<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<PlanBookRequest>,
) -> Result<Response, ApiError> {
    Ok(Json(s.plan_audiobook(req).await?).into_response())
}

async fn render_audiobook<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<RenderBookRequest>,
) -> Result<Response, ApiError> {
    Ok(Json(s.render_audiobook(req).await?).into_response())
}

async fn production_status<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<ProductionStatusRequest>,
) -> Result<Response, ApiError> {
    Ok(Json(s.production_status(req).await?).into_response())
}

async fn production_locks<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<LocksRequest>,
) -> Result<Response, ApiError> {
    Ok(Json(s.production_locks(req).await?).into_response())
}

async fn unlock_approved<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<UnlockRequest>,
) -> Result<Response, ApiError> {
    Ok(Json(s.unlock_approved(req).await?).into_response())
}

async fn relock_approved<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<RelockRequest>,
) -> Result<Response, ApiError> {
    Ok(Json(s.relock_approved(req).await?).into_response())
}

async fn dub_video<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<VideoDubRequest>,
) -> Result<Response, ApiError> {
    Ok(Json(s.dub_video(req).await?).into_response())
}

async fn list_jobs<E: Engine + 'static>(State(s): Svc<E>) -> Result<Json<JobsResponse>, ApiError> {
    Ok(Json(JobsResponse::new(s.list_jobs().await?)))
}

async fn submit_job<E: Engine + 'static>(
    State(s): Svc<E>,
    ApiJson(req): ApiJson<JobRequest>,
) -> Result<(StatusCode, Json<JobResponse>), ApiError> {
    Ok((
        StatusCode::ACCEPTED,
        Json(JobResponse::new(s.submit_job(req).await?)),
    ))
}

async fn get_job<E: Engine + 'static>(
    State(s): Svc<E>,
    Path(id): Path<String>,
) -> Result<Json<JobResponse>, ApiError> {
    Ok(Json(JobResponse::new(s.get_job(&id).await?)))
}

async fn job_assets<E: Engine + 'static>(
    State(s): Svc<E>,
    Path(id): Path<String>,
) -> Result<Json<JobAssetsResponse>, ApiError> {
    Ok(Json(s.job_assets(&id).await?))
}

async fn job_audio<E: Engine + 'static>(
    State(s): Svc<E>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let audio = s.job_audio(&id).await?;
    wav_response(&id, None, audio.wav)
}

async fn pause_job<E: Engine + 'static>(
    State(s): Svc<E>,
    Path(id): Path<String>,
) -> Result<Json<JobResponse>, ApiError> {
    Ok(Json(JobResponse::new(s.pause_job(&id).await?)))
}

async fn resume_job<E: Engine + 'static>(
    State(s): Svc<E>,
    Path(id): Path<String>,
) -> Result<Json<JobResponse>, ApiError> {
    Ok(Json(JobResponse::new(s.resume_job(&id).await?)))
}

/// Cancels the job. It does not delete the project, the assets or any voice.
async fn cancel_job<E: Engine + 'static>(
    State(s): Svc<E>,
    Path(id): Path<String>,
) -> Result<Json<JobResponse>, ApiError> {
    Ok(Json(JobResponse::new(s.cancel_job(&id).await?)))
}

fn sse_event(event: &JobEvent) -> Result<SseEvent, Infallible> {
    Ok(SseEvent::default()
        .event(event.name())
        .json_data(event)
        .unwrap_or_else(|_| SseEvent::default().event("error").data("{}")))
}

/// Progress of one job (`API-04`): a `snapshot` first, then `state`, `progress` and `retry`
/// until the job rests (paused, completed, failed, cancelled).
async fn job_events<E: Engine + 'static>(
    State(s): Svc<E>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let (job_id, snapshot, mut rx) = s.watch_job(&id).await?;
    let (tx, out) = mpsc::channel(64);
    let resting_now = snapshot.is_resting();
    let service = s.clone();
    tokio::spawn(async move {
        let first = JobEvent::Snapshot { job: snapshot };
        if tx.send(sse_event(&first)).await.is_err() || resting_now {
            return;
        }
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let Some((event_job, dto, state)) = JobEvent::from_core(&event) else {
                        continue;
                    };
                    if event_job != job_id {
                        continue;
                    }
                    if tx.send(sse_event(&dto)).await.is_err() {
                        return;
                    }
                    if state.is_some_and(is_resting) {
                        return;
                    }
                }
                // Events were dropped: say where the job stands now.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let Ok(job) = service.get_job(&job_id.to_string()).await else {
                        return;
                    };
                    let rest = job.is_resting();
                    if tx
                        .send(sse_event(&JobEvent::Snapshot { job }))
                        .await
                        .is_err()
                        || rest
                    {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });
    Ok(Sse::new(ReceiverStream::new(out)).keep_alive(KeepAlive::default()))
}

/// Events of all jobs, until the client leaves.
async fn all_events<E: Engine + 'static>(State(s): Svc<E>) -> impl IntoResponse {
    let mut rx = s.subscribe();
    let (tx, out) = mpsc::channel(64);
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    if let Some((_, dto, _)) = JobEvent::from_core(&event)
                        && tx.send(sse_event(&dto)).await.is_err()
                    {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });
    Sse::new(ReceiverStream::new(out)).keep_alive(KeepAlive::default())
}
