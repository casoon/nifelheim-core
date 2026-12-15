//! Contract tests of the REST adapter (`API-03`): valid and invalid requests per endpoint,
//! the unified error and the five error classes, job states, SSE order. The router is driven
//! in process; the guard sees a loopback peer. Synthetic text, synthetic audio, mock engine.

mod common;

use std::{net::SocketAddr, time::Duration};

use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use common::{BAD_BOOK, BOOK, Env, WavEngine, book, tone_wav_bytes, tree_digest, voice};
use nifelheim_api::{
    Service, ServiceOptions,
    auth::Token,
    dto::ErrorBody,
    rest::{Guard, router},
};
use nifelheim_audio::decode_wav;
use nifelheim_core::Core;
use nifelheim_domain::{Capability, ModelVariant};
use nifelheim_models::{CommercialStatus, FixedVoice, FixedVoiceProvenance};
use serde_json::{Value, json};
use tower::ServiceExt;

const PORT: u16 = 7878;

struct Api {
    env: Env,
    core: Core<WavEngine>,
    router: Router,
    token: String,
}

impl Api {
    async fn new(per_job_ms: u64) -> Self {
        Self::with(per_job_ms, ServiceOptions::default()).await
    }

    async fn with(per_job_ms: u64, options: ServiceOptions) -> Self {
        let env = Env::new().await;
        let core = env.core(Duration::from_millis(per_job_ms)).await;
        let service = Service::new(core.clone(), options).unwrap();
        let token = Token::generate().unwrap();
        let secret = token.secret().to_owned();
        let guard = Guard::new(token, SocketAddr::from(([127, 0, 0, 1], PORT))).unwrap();
        Self {
            router: router(service, guard),
            env,
            core,
            token: secret,
        }
    }

    /// A catalog with the mock model and `mock-cv`, a CustomVoice model with the built-in
    /// speakers serena (default) and ryan.
    async fn with_fixed_voices() -> Self {
        let mut env = Env::new().await;
        env.add_model("mock-cv", CommercialStatus::Allowed, true)
            .await;
        let voice = |id: &str, default| FixedVoice {
            id: id.into(),
            display_name: id.into(),
            languages: vec!["en".into()],
            gender: None,
            default,
            provenance: FixedVoiceProvenance::VendorSynthetic,
        };
        let cv = &mut env.extra[0];
        cv.variant = ModelVariant::CustomVoice;
        cv.capabilities = vec![Capability::Tts, Capability::FixedVoice];
        cv.fixed_voices = vec![voice("serena", true), voice("ryan", false)];
        let core = env.core(Duration::ZERO).await;
        let service = Service::new(core.clone(), ServiceOptions::default()).unwrap();
        let token = Token::generate().unwrap();
        let secret = token.secret().to_owned();
        let guard = Guard::new(token, SocketAddr::from(([127, 0, 0, 1], PORT))).unwrap();
        Self {
            router: router(service, guard),
            env,
            core,
            token: secret,
        }
    }

    async fn call(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        self.raw(method, uri, body.map(|b| b.to_string()), Some(&self.token))
            .await
    }

    async fn raw(
        &self,
        method: Method,
        uri: &str,
        body: Option<String>,
        token: Option<&str>,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, format!("127.0.0.1:{PORT}"));
        if let Some(t) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        if body.is_some() {
            req = req.header(header::CONTENT_TYPE, "application/json");
        }
        let mut req = req.body(Body::from(body.unwrap_or_default())).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_000))));
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let (parts, body) = resp.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts.status, parts.headers, bytes.to_vec())
    }

    async fn json(&self, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (status, _, bytes) = self.call(method, uri, body).await;
        let value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("not json: {}", String::from_utf8_lossy(&bytes)));
        (status, value)
    }

    async fn post(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.json(Method::POST, uri, Some(body)).await
    }

    async fn get(&self, uri: &str) -> (StatusCode, Value) {
        self.json(Method::GET, uri, None).await
    }

    /// A request with an arbitrary content type and body (multipart tests).
    async fn upload(&self, content_type: &str, body: Vec<u8>) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/v1/audio/transcriptions")
            .header(header::HOST, format!("127.0.0.1:{PORT}"))
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body))
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_000))));
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let (parts, body) = resp.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        let doc = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("not json: {}", String::from_utf8_lossy(&bytes)));
        (parts.status, doc)
    }

    /// Files left in the upload staging directory (must be none after every request).
    fn leftover_uploads(&self) -> usize {
        std::fs::read_dir(self.env.data.join("staging").join("uploads"))
            .map(|d| d.count())
            .unwrap_or(0)
    }

    async fn wait_state(&self, id: &str, want: &str) -> Value {
        for _ in 0..400 {
            let (_, doc) = self.get(&format!("/v1/jobs/{id}")).await;
            if doc["job"]["state"] == want {
                return doc;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("job {id} never reached {want}");
    }
}

fn assert_error(status: StatusCode, doc: &Value, code: u16, class: &str, detail: &str) {
    assert_eq!(status.as_u16(), code, "{doc}");
    assert_eq!(doc["schema_version"], "v1", "{doc}");
    assert_eq!(doc["error"]["class"], class, "{doc}");
    assert_eq!(doc["error"]["code"], detail, "{doc}");
    assert!(doc["error"]["message"].is_string());
    // The body is the documented error and nothing else.
    let body: ErrorBody = serde_json::from_value(doc.clone()).unwrap();
    assert_eq!(
        body.error.class,
        serde_json::from_value(json!(class)).unwrap()
    );
}

#[tokio::test]
async fn health_models_voices_projects() {
    let api = Api::new(0).await;
    let (status, doc) = api.get("/v1/health").await;
    assert_eq!(
        (
            status,
            doc["status"].as_str(),
            doc["schema_version"].as_str()
        ),
        (StatusCode::OK, Some("ok"), Some("v1"))
    );

    let (status, doc) = api.get("/v1/models").await;
    assert_eq!(status, StatusCode::OK);
    let m = &doc["models"][0];
    assert_eq!(m["id"], "mock-tts");
    assert_eq!(m["installed"], true);
    assert_eq!(m["compatibility"]["status"], "compatible");
    assert!(
        m["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "tts")
    );

    voice(&api.core, api.env.dir.path(), "locked", false).await;
    voice(&api.core, api.env.dir.path(), "ready", true).await;
    let (_, doc) = api.get("/v1/voices").await;
    let voices = doc["voices"].as_array().unwrap();
    assert_eq!(voices.len(), 2);
    let locked = voices.iter().find(|v| v["name"] == "locked").unwrap();
    assert_eq!(
        (locked["production_ready"].clone(), locked["block"].clone()),
        (json!(false), json!("no_consent"))
    );
    let ready = voices.iter().find(|v| v["name"] == "ready").unwrap();
    assert_eq!(ready["production_ready"], true);
    assert!(ready.get("path").is_none(), "no path in a voice");

    let (status, doc) = api.post("/v1/projects", json!({"name": "P1"})).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(doc["project"]["name"], "P1");
    let (_, doc) = api.get("/v1/projects").await;
    assert_eq!(doc["projects"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn validate_onml_valid_invalid_and_unusable_requests() {
    let api = Api::new(0).await;
    let (status, doc) = api.post("/v1/onml/validate", json!({"onml": BOOK})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (doc["valid"].clone(), doc["diagnostics"].clone()),
        (json!(true), json!([]))
    );

    // The legacy namespaces are valid and carry the warnings `legacy_nfml` / `legacy_oaml`.
    for (ns, code) in [
        ("urn:nifelheim:nfml:1", "legacy_nfml"),
        ("urn:ordliva:oaml:1", "legacy_oaml"),
    ] {
        let legacy = BOOK.replace("urn:opennarration:onml:1", ns);
        let (_, doc) = api.post("/v1/onml/validate", json!({"onml": legacy})).await;
        assert_eq!(doc["valid"], true);
        assert_eq!(doc["warnings"][0]["code"], code);
    }

    // Findings are a result: 200 with `valid: false`, code and position, no document text.
    let (status, doc) = api
        .post("/v1/onml/validate", json!({"onml": BAD_BOOK}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(doc["valid"], false);
    assert!(doc["diagnostics"][0]["code"].is_string(), "{doc}");
    assert!(!doc.to_string().contains("nobody\">Text"));

    // The same document as a file below the data directory.
    std::fs::write(api.env.data.join("buch.onml"), BOOK).unwrap();
    let (_, doc) = api
        .post("/v1/onml/validate", json!({"path": "buch.onml"}))
        .await;
    assert_eq!(doc["valid"], true);

    for body in [
        json!({}),
        json!({"onml": BOOK, "path": "buch.onml"}),
        json!({"onml": 3}),
        json!({"onml": BOOK, "extra": 1}),
    ] {
        let (status, doc) = api.post("/v1/onml/validate", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{doc}");
        assert_eq!(doc["error"]["class"], "InvalidInput");
    }
    let (status, _, bytes) = api
        .raw(
            Method::POST,
            "/v1/onml/validate",
            Some("{not json".into()),
            Some(&api.token),
        )
        .await;
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_error(status, &doc, 400, "InvalidInput", "invalid_request");
}

#[tokio::test]
async fn plan_audiobook_ready_blocked_and_invalid() {
    let api = Api::new(0).await;
    let (_, casting) = book(&api.core, api.env.dir.path(), true).await;
    let (status, doc) = api
        .post(
            "/v1/audiobooks/plan",
            json!({"onml": BOOK, "casting": casting}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["ready"], true);
    assert_eq!(doc["plan"]["chapters"].as_array().unwrap().len(), 2);
    assert_eq!(doc["plan"]["segments"].as_array().unwrap().len(), 3);
    assert!(
        !doc.to_string().contains("dritte Satz"),
        "no manuscript text"
    );

    // Deterministic; a longer chapter gap changes only the montage.
    let (_, again) = api
        .post(
            "/v1/audiobooks/plan",
            json!({"onml": BOOK, "casting": casting}),
        )
        .await;
    assert_eq!(doc["plan"], again["plan"]);
    let (_, gap) = api
        .post(
            "/v1/audiobooks/plan",
            json!({"onml": BOOK, "casting": casting, "chapter_gap_ms": 3000}),
        )
        .await;
    assert_ne!(doc["plan"]["montage_id"], gap["plan"]["montage_id"]);
    assert_eq!(doc["plan"]["speech_id"], gap["plan"]["speech_id"]);

    // A voice without consent blocks: findings in the plan, `ready: false`, still 200.
    let (_, locked) = book(&api.core, api.env.dir.path(), false).await;
    let (status, doc) = api
        .post(
            "/v1/audiobooks/plan",
            json!({"onml": BOOK, "casting": locked}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(doc["ready"], false);
    assert!(!doc["plan"]["findings"].as_array().unwrap().is_empty());

    for (body, code) in [
        (
            json!({"onml": BOOK, "casting": {"nonsense": true}}),
            "invalid_casting",
        ),
        (
            json!({"onml": BAD_BOOK, "casting": casting}),
            "invalid_onml",
        ),
        (json!({"onml": BOOK}), "invalid_request"),
    ] {
        let (status, doc) = api.post("/v1/audiobooks/plan", body).await;
        assert_error(status, &doc, 400, "InvalidInput", code);
    }
}

#[tokio::test]
async fn analyze_manuscript_reports_structure_without_text() {
    let api = Api::new(0).await;
    let text = "# Eins\n\nDer erste Absatz.\n\nDer zweite Absatz.\n\n# Zwei\n\nNoch einer.\n";
    let (status, doc) = api
        .post(
            "/v1/manuscripts/analyze",
            json!({"format": "md", "text": text}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["format"], "markdown");
    assert_eq!(doc["chapters"], 2);
    assert!(doc["blocks"].as_u64().unwrap() >= 3);
    assert_eq!(doc["original_sha256"].as_str().unwrap().len(), 64);
    assert!(!doc.to_string().contains("erste Absatz"));
    std::fs::write(api.env.data.join("m.md"), text).unwrap();
    let (_, same) = api
        .post("/v1/manuscripts/analyze", json!({"path": "m.md"}))
        .await;
    assert_eq!(same["extraction_sha256"], doc["extraction_sha256"]);

    for body in [
        json!({"text": "x"}),
        json!({"format": "epub", "text": "x"}),
        json!({"format": "doc", "text": "x"}),
        json!({}),
    ] {
        let (status, doc) = api.post("/v1/manuscripts/analyze", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{doc}");
    }
}

#[tokio::test]
async fn speech_returns_the_wav_and_the_job_id() {
    let api = Api::new(0).await;
    let (status, headers, bytes) = api
        .call(
            Method::POST,
            "/v1/audio/speech",
            Some(json!({"model": "mock-tts", "input": "Hallo Welt.", "response_format": "wav", "speed": 1.0})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(headers[header::CONTENT_TYPE], "audio/wav");
    let id = headers["x-nifelheim-job-id"].to_str().unwrap().to_owned();
    let wav = decode_wav(&bytes).unwrap();
    // The mock produces 60 ms per character.
    assert_eq!(wav.frames() * 1000 / u64::from(wav.sample_rate), 11 * 60);
    // The job exists, is completed and its audio is the same.
    let (_, doc) = api.get(&format!("/v1/jobs/{id}")).await;
    assert_eq!(doc["job"]["state"], "completed");
    assert_eq!(doc["job"]["segments"], 1);
    assert_eq!(doc["job"]["segments_confirmed"], 1);
    let (status, _, again) = api
        .call(Method::GET, &format!("/v1/jobs/{id}/audio"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again, bytes);
    // Two paragraphs are two segments.
    let (_, _, two) = api
        .call(
            Method::POST,
            "/v1/audio/speech",
            Some(json!({"model": "mock-tts", "input": "Eins.\n\nZwei."})),
        )
        .await;
    assert_eq!(decode_wav(&two).unwrap().frames() * 1000 / 24_000, 10 * 60);
}

#[tokio::test]
async fn fixed_voices_are_listed_and_selected_by_the_documented_forms() {
    let api = Api::with_fixed_voices().await;
    let (_, models) = api.get("/v1/models").await;
    let find = |id: &str| {
        models["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .unwrap()
            .clone()
    };
    let cv = find("mock-cv");
    assert_eq!(cv["fixed_voices"][0]["id"], "serena");
    assert_eq!(cv["fixed_voices"][0]["default"], true);
    assert_eq!(cv["fixed_voices"][1]["provenance"], "vendor_synthetic");
    assert!(find("mock-tts").get("fixed_voices").is_none());

    let speak = |body: Value| {
        let api = &api;
        async move {
            let mut body = body;
            body["model"] = json!("mock-cv");
            body["input"] = json!("Hallo.");
            api.call(Method::POST, "/v1/audio/speech", Some(body)).await
        }
    };
    // No voice at all: the model default, named in the header.
    let (status, headers, _) = speak(json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["x-nifelheim-voice"], "fixed:serena");
    // The three accepted forms of `voice`, and the dedicated field.
    for (body, want) in [
        (json!({"voice": "ryan"}), "fixed:ryan"),
        (json!({"voice": "RYAN"}), "fixed:ryan"),
        (json!({"voice": "fixed:ryan"}), "fixed:ryan"),
        (json!({"fixed_voice": "ryan"}), "fixed:ryan"),
    ] {
        let (status, headers, bytes) = speak(body.clone()).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{body}: {}",
            String::from_utf8_lossy(&bytes)
        );
        assert_eq!(headers["x-nifelheim-voice"], want, "{body}");
    }
    // No silent mapping of OpenAI names, and no unknown speaker.
    for (body, code) in [
        (json!({"voice": "alloy"}), "invalid_input"),
        (json!({"voice": "nova"}), "invalid_input"),
        (json!({"voice": "fixed:nobody"}), "fixed_voice_unknown"),
        (json!({"fixed_voice": "nobody"}), "fixed_voice_unknown"),
    ] {
        let (status, _, bytes) = speak(body).await;
        let doc: Value = serde_json::from_slice(&bytes).unwrap();
        assert_error(status, &doc, 400, "InvalidInput", code);
    }
    // `voice` and `fixed_voice` exclude each other.
    let (status, _, bytes) = speak(json!({"voice": "ryan", "fixed_voice": "ryan"})).await;
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_error(status, &doc, 400, "InvalidInput", "voice_conflict");
    // A model without built-in speakers refuses one, also by name.
    let (status, doc) = api
        .post(
            "/v1/audio/speech",
            json!({"model": "mock-tts", "input": "Hallo.", "fixed_voice": "serena"}),
        )
        .await;
    assert_error(
        status,
        &doc,
        501,
        "UnsupportedCapability",
        "unsupported_capability",
    );
    let (status, doc) = api
        .post(
            "/v1/audio/speech",
            json!({"model": "mock-tts", "input": "Hallo.", "voice": "serena"}),
        )
        .await;
    assert_error(status, &doc, 400, "InvalidInput", "invalid_input");

    // Jobs carry the choice (ids only).
    let (status, doc) = api
        .post(
            "/v1/jobs",
            json!({"kind": "tts", "model": "mock-cv", "input": "Hallo.", "fixed_voice": "ryan"}),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{doc}");
    assert_eq!(doc["job"]["voice"], "fixed:ryan");
}

#[tokio::test]
async fn speech_rejects_what_it_does_not_support_with_the_right_class() {
    let api = Api::new(0).await;
    let ok = json!({"model": "mock-tts", "input": "Text."});
    let cases = [
        (
            json!({"model": "mock-tts", "input": "x", "response_format": "mp3"}),
            501,
            "UnsupportedCapability",
            "unsupported_format",
        ),
        (
            json!({"model": "mock-tts", "input": "x", "speed": 1.5}),
            501,
            "UnsupportedCapability",
            "unsupported_speed",
        ),
        (
            json!({"model": "mock-tts", "input": "   "}),
            400,
            "InvalidInput",
            "invalid_input",
        ),
        (
            json!({"model": "mock-tts", "input": "x", "voice": "alloy"}),
            400,
            "InvalidInput",
            "invalid_input",
        ),
        (
            json!({"model": "mock-tts", "input": "x", "project_id": "nope"}),
            400,
            "InvalidInput",
            "invalid_input",
        ),
    ];
    for (body, code, class, detail) in cases {
        let (status, doc) = api.post("/v1/audio/speech", body).await;
        assert_error(status, &doc, code, class, detail);
    }
    let (status, doc) = api
        .post("/v1/audio/speech", json!({"model": "nope", "input": "x"}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{doc}");
    assert_eq!(doc["error"]["class"], "InvalidInput");
    let mut extra = ok.clone();
    extra["loud"] = json!(true);
    let (status, doc) = api.post("/v1/audio/speech", extra).await;
    assert_error(status, &doc, 400, "InvalidInput", "invalid_request");
    // Nothing was created by the refused requests.
    assert!(api.core.jobs(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_voice_without_documented_consent_is_refused_like_in_the_cli() {
    let api = Api::new(0).await;
    let locked = voice(&api.core, api.env.dir.path(), "locked", false).await;
    let ready = voice(&api.core, api.env.dir.path(), "ready", true).await;
    let (status, doc) = api
        .post(
            "/v1/audio/speech",
            json!({"model": "mock-tts", "input": "x", "voice": locked.to_string()}),
        )
        .await;
    assert_error(
        status,
        &doc,
        400,
        "InvalidInput",
        "voice_blocked_no_consent",
    );
    assert!(
        api.core.jobs(None).await.unwrap().is_empty(),
        "no job for a locked voice"
    );
    let (status, _, _) = api
        .call(
            Method::POST,
            "/v1/audio/speech",
            Some(json!({"model": "mock-tts", "input": "x", "voice": ready.to_string()})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn busy_engine_is_resource_exhausted_and_the_other_classes_are_reachable() {
    let api = Api::new(150).await;
    // WorkerFailure: the engine fails.
    *api.core.engine().fail_next.lock().unwrap() =
        Some((nifelheim_domain::ErrorClass::WorkerFailure, 99));
    let (status, doc) = api
        .post(
            "/v1/audio/speech",
            json!({"model": "mock-tts", "input": "x"}),
        )
        .await;
    assert_error(status, &doc, 500, "WorkerFailure", "job_failed");
    assert!(doc["error"]["job_id"].is_string());
    *api.core.engine().fail_next.lock().unwrap() = None;

    // ResourceExhausted: a second job while one runs.
    let (status, doc) = api
        .post(
            "/v1/audio/speech",
            json!({"model": "mock-tts", "input": "Eins.\n\nZwei.\n\nDrei.", "async": true}),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{doc}");
    let first = doc["job"]["job_id"].as_str().unwrap().to_owned();
    let (status, doc) = api
        .post(
            "/v1/audio/speech",
            json!({"model": "mock-tts", "input": "x", "async": true}),
        )
        .await;
    assert_error(status, &doc, 429, "ResourceExhausted", "busy");

    // Cancelled: the owner of a waiting request sees its job cancelled.
    let (status, doc) = api
        .json(Method::DELETE, &format!("/v1/jobs/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        matches!(
            doc["job"]["state"].as_str(),
            Some("cancelling" | "cancelled")
        ),
        "{doc}"
    );
    let again = api.wait_state(&first, "cancelled").await;
    assert_eq!(again["job"]["state"], "cancelled");
    let (status, _, _) = api
        .call(Method::GET, &format!("/v1/jobs/{first}/audio"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_sync_request_whose_job_is_cancelled_answers_cancelled() {
    let api = std::sync::Arc::new(Api::new(200).await);
    let waiting = {
        let api = std::sync::Arc::clone(&api);
        tokio::spawn(async move {
            api.post(
                "/v1/audio/speech",
                json!({"model": "mock-tts", "input": "Eins.\n\nZwei.\n\nDrei."}),
            )
            .await
        })
    };
    let id = loop {
        let (_, doc) = api.get("/v1/jobs").await;
        if let Some(job) = doc["jobs"].as_array().and_then(|j| j.first())
            && job["state"] == "running"
        {
            break job["job_id"].as_str().unwrap().to_owned();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    api.json(Method::DELETE, &format!("/v1/jobs/{id}"), None)
        .await;
    let (status, doc) = waiting.await.unwrap();
    assert_error(status, &doc, 409, "Cancelled", "cancelled");
    assert_eq!(doc["error"]["job_id"], id.as_str());
}

#[tokio::test]
async fn job_lifecycle_pause_resume_cancel_and_the_project_stays() {
    let api = Api::new(120).await;
    let (status, doc) = api
        .post(
            "/v1/jobs",
            json!({"kind": "tts", "model": "mock-tts", "input": "A.\n\nB.\n\nC.\n\nD."}),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{doc}");
    let id = doc["job"]["job_id"].as_str().unwrap().to_owned();
    assert_eq!(doc["job"]["state"], "running");
    assert_eq!(doc["job"]["kind"], "tts");
    assert_eq!(doc["job"]["segments"], 4);

    let (status, doc) = api
        .json(Method::POST, &format!("/v1/jobs/{id}/pause"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["job"]["state"], "paused");
    let confirmed = doc["job"]["segments_confirmed"].as_u64().unwrap();
    assert!(confirmed < 4);
    // Pausing again: the job no longer runs.
    let (status, doc) = api
        .json(Method::POST, &format!("/v1/jobs/{id}/pause"), None)
        .await;
    assert_error(status, &doc, 404, "InvalidInput", "not_found");

    let (status, doc) = api
        .json(Method::POST, &format!("/v1/jobs/{id}/resume"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    let done = api.wait_state(&id, "completed").await;
    assert_eq!(done["job"]["segments_confirmed"], 4);
    // Completed jobs cannot be resumed.
    let (status, doc) = api
        .json(Method::POST, &format!("/v1/jobs/{id}/resume"), None)
        .await;
    assert_error(status, &doc, 400, "InvalidInput", "illegal_state");

    // DELETE on a finished job does not touch assets, project or voices.
    let (_, before) = api.get("/v1/projects").await;
    let assets = api
        .core
        .job_assets(id.parse().unwrap())
        .await
        .unwrap()
        .len();
    api.json(Method::DELETE, &format!("/v1/jobs/{id}"), None)
        .await;
    let (_, after) = api.get("/v1/projects").await;
    assert_eq!(before, after, "the project stays");
    assert_eq!(
        api.core
            .job_assets(id.parse().unwrap())
            .await
            .unwrap()
            .len(),
        assets
    );

    let (_, list) = api.get("/v1/jobs").await;
    assert_eq!(list["jobs"].as_array().unwrap().len(), 1);
    for bad in ["not-an-id", "00000000-0000-0000-0000-000000000000"] {
        let (status, doc) = api.get(&format!("/v1/jobs/{bad}")).await;
        assert_eq!(
            status.as_u16(),
            if bad == "not-an-id" { 400 } else { 404 },
            "{doc}"
        );
        assert_eq!(doc["error"]["class"], "InvalidInput");
    }
}

#[tokio::test]
async fn sse_streams_snapshot_progress_and_the_final_state_in_order() {
    let api = Api::new(60).await;
    let (_, doc) = api
        .post(
            "/v1/audio/speech",
            json!({"model": "mock-tts", "input": "A.\n\nB.\n\nC.", "async": true}),
        )
        .await;
    let id = doc["job"]["job_id"].as_str().unwrap().to_owned();
    let (status, headers, bytes) = api
        .call(Method::GET, &format!("/v1/jobs/{id}/events"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let text = String::from_utf8(bytes).unwrap();
    let events: Vec<(String, Value)> = text
        .split("\n\n")
        .filter_map(|block| {
            let name = block.lines().find_map(|l| l.strip_prefix("event: "))?;
            let data = block.lines().find_map(|l| l.strip_prefix("data: "))?;
            Some((name.to_owned(), serde_json::from_str(data).unwrap()))
        })
        .collect();
    assert_eq!(events[0].0, "snapshot", "{text}");
    assert_eq!(events[0].1["job"]["job_id"], id.as_str());
    let last = events.last().unwrap();
    assert_eq!(
        (last.0.as_str(), last.1["state"].as_str()),
        ("state", Some("completed")),
        "{text}"
    );
    assert!(events.iter().any(|(n, _)| n == "progress"), "{text}");
    // Progress counts only grow.
    let done: Vec<u64> = events
        .iter()
        .filter(|(n, _)| n == "progress")
        .map(|(_, d)| d["segments_done"].as_u64().unwrap())
        .collect();
    assert!(done.windows(2).all(|w| w[0] <= w[1]), "{done:?}");
    assert!(events.iter().all(|(_, d)| d.get("type").is_some()));

    // A job that already rests: snapshot and end.
    let (_, _, bytes) = api
        .call(Method::GET, &format!("/v1/jobs/{id}/events"), None)
        .await;
    let text = String::from_utf8(bytes).unwrap();
    assert_eq!(text.matches("event: ").count(), 1, "{text}");
    assert!(text.contains("\"state\":\"completed\""));
    let (status, _, _) = api
        .call(Method::GET, "/v1/jobs/not-an-id/events", None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn transcription_needs_a_recognizer_and_a_valid_path() {
    let none = Api::new(0).await;
    std::fs::write(none.env.data.join("a.wav"), tone_wav_bytes(1)).unwrap();
    let (status, doc) = none
        .post("/v1/audio/transcriptions", json!({"path": "a.wav"}))
        .await;
    assert_error(
        status,
        &doc,
        501,
        "UnsupportedCapability",
        "asr_not_configured",
    );

    let fake = Api::with(
        0,
        ServiceOptions {
            asr: Some(nifelheim_api::AsrConfig::Fake(
                [("a.wav".to_owned(), "hallo welt".to_owned())].into(),
            )),
            ..ServiceOptions::default()
        },
    )
    .await;
    std::fs::write(fake.env.data.join("a.wav"), tone_wav_bytes(1)).unwrap();
    let (status, doc) = fake
        .post(
            "/v1/audio/transcriptions",
            json!({"path": "a.wav", "language": "de"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["text"], "hallo welt");
    assert_eq!(doc["schema_version"], "v1");
    for (body, class, detail) in [
        (
            json!({"path": "a.wav", "language": "German!"}),
            "InvalidInput",
            "invalid_input",
        ),
        (
            json!({"path": "missing.wav"}),
            "InvalidInput",
            "invalid_path",
        ),
    ] {
        let (status, doc) = fake.post("/v1/audio/transcriptions", body).await;
        assert_error(status, &doc, 400, class, detail);
    }
}

#[tokio::test]
async fn audio_quality_check_measures_and_rejects_garbage() {
    let api = Api::new(0).await;
    std::fs::write(api.env.data.join("tone.wav"), tone_wav_bytes(2)).unwrap();
    std::fs::write(api.env.data.join("noise.wav"), b"RIFF not really").unwrap();
    let (status, doc) = api
        .post("/v1/audio/quality", json!({"path": "tone.wav"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["metrics"]["duration_ms"], 2000);
    assert!(doc["findings"].is_array());
    let (status, doc) = api
        .post("/v1/audio/quality", json!({"path": "noise.wav"}))
        .await;
    assert_error(status, &doc, 400, "InvalidInput", "audio_invalid");
}

#[tokio::test]
async fn voices_clone_and_design_create_locked_profiles() {
    let api = Api::new(0).await;
    std::fs::write(api.env.data.join("ref.wav"), tone_wav_bytes(6)).unwrap();
    let (status, doc) = api
        .post(
            "/v1/voices/clone",
            json!({"name": "Klon", "path": "ref.wav"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{doc}");
    assert_eq!(doc["voice"]["kind"], "clone");
    assert_eq!(
        doc["voice"]["production_ready"], false,
        "consent is documented by a person only"
    );
    assert_eq!(doc["voice"]["block"], "no_consent");
    let (status, doc) = api
        .post(
            "/v1/voices/design",
            json!({"name": "Entwurf", "description": "ruhig und klar", "preset": "sachbuch"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{doc}");
    assert_eq!(doc["voice"]["kind"], "design");
    assert_eq!(doc["voice"]["production_ready"], false);
    let (status, doc) = api
        .post(
            "/v1/voices/design",
            json!({"name": "X", "description": "y", "preset": "nonsense"}),
        )
        .await;
    assert_error(status, &doc, 400, "InvalidInput", "invalid_input");
    // A locked profile cannot speak.
    let id = api.core.list_voices().await.unwrap()[0].id.to_string();
    let (status, doc) = api
        .post(
            "/v1/audio/speech",
            json!({"model": "mock-tts", "input": "x", "voice": id}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{doc}");
    assert!(
        doc["error"]["code"]
            .as_str()
            .unwrap()
            .starts_with("voice_blocked_")
    );
}

#[tokio::test]
async fn production_status_follows_the_render_and_is_read_only() {
    let api = Api::new(0).await;
    let (project, _) = book(&api.core, api.env.dir.path(), true).await;
    let body = json!({"project_id": project.to_string(), "onml": BOOK});
    let (status, doc) = api.post("/v1/audiobooks/production", body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["export_ready"], false);
    assert_eq!(doc["status"]["work"]["rendered_pct"], 0.0);
    assert_eq!(doc["status"]["parts"].as_array().unwrap().len(), 3);
    assert_eq!(
        doc["status"]["passes"].as_array().unwrap().len(),
        0,
        "reading creates nothing"
    );
    assert!(
        !doc.to_string().contains("dritte Satz"),
        "no manuscript text"
    );

    let (_, render) = api
        .post(
            "/v1/audiobooks/render",
            json!({"project_id": project.to_string(), "onml": BOOK, "quality_check": true}),
        )
        .await;
    assert_eq!(render["ok"], true, "{render}");
    assert_eq!(render["awaiting"], json!([]));
    let (_, doc) = api.post("/v1/audiobooks/production", body).await;
    assert_eq!(doc["status"]["work"]["checked_pct"], 100.0);
    assert_eq!(doc["status"]["work"]["approved_pct"], 0.0);
    assert_eq!(doc["export_ready"], false);
    for body in [
        json!({"project_id": "nope", "onml": BOOK}),
        json!({"project_id": project.to_string(), "onml": BOOK, "download": true}),
    ] {
        let (status, doc) = api.post("/v1/audiobooks/production", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{doc}");
    }
}

#[tokio::test]
async fn render_audiobook_runs_in_the_request_and_blocks_on_findings() {
    let api = Api::new(0).await;
    let (project, _) = book(&api.core, api.env.dir.path(), true).await;
    let (status, doc) = api
        .post(
            "/v1/audiobooks/render",
            json!({"project_id": project.to_string(), "onml": BOOK, "quality_check": true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["ok"], true, "{doc}");
    assert_eq!(doc["report"]["rendered"].as_array().unwrap().len(), 3);
    // A second run reuses everything.
    let (_, again) = api
        .post(
            "/v1/audiobooks/render",
            json!({"project_id": project.to_string(), "onml": BOOK, "quality_check": true}),
        )
        .await;
    assert_eq!(again["report"]["rendered"].as_array().unwrap().len(), 0);

    let (blocked, _) = book(&api.core, api.env.dir.path(), false).await;
    let (status, doc) = api
        .post(
            "/v1/audiobooks/render",
            json!({"project_id": blocked.to_string(), "onml": BOOK}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (doc["ok"].clone(), doc["report"].clone()),
        (json!(false), Value::Null)
    );
    assert!(!doc["plan"]["findings"].as_array().unwrap().is_empty());
    for body in [
        json!({"project_id": "nope", "onml": BOOK}),
        json!({"project_id": project.to_string(), "onml": BOOK, "max_attempts": 0}),
    ] {
        let (status, doc) = api.post("/v1/audiobooks/render", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{doc}");
    }
}

#[tokio::test]
async fn video_dub_renders_a_project_directory() {
    let api = Api::new(0).await;
    let dir = api.env.data.join("video");
    std::fs::create_dir_all(&dir).unwrap();
    let project = nifelheim_video::project_from_script(
        nifelheim_video::MediaMeta {
            duration_ms: 10_000,
            frame_rate: None,
            audio_streams: 0,
            copy_to_mp4: true,
            sha256: None,
        },
        "de",
        "[00:00.000 - 00:03.000 | Erzähler | s1] Hallo und willkommen.\n\n[00:04.000 - 00:07.000 | Erzähler | s2] Das war es schon.\n",
        "Erzähler",
    )
    .unwrap();
    project.save(&dir).unwrap();
    let (status, doc) = api
        .post(
            "/v1/video/dub",
            json!({"dir": "video", "track": "de", "model": "mock-tts"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(
        doc["report"]["render"]["rendered"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(dir.join("video.json").is_file());

    for (body, code, detail) in [
        (
            json!({"dir": "nothing", "track": "de", "model": "mock-tts"}),
            400,
            "invalid_path",
        ),
        (
            json!({"dir": "video", "track": "de", "model": "nope"}),
            404,
            "not_found",
        ),
    ] {
        let (status, doc) = api.post("/v1/video/dub", body).await;
        assert_eq!(status.as_u16(), code, "{doc}");
        if !detail.is_empty() {
            assert_eq!(doc["error"]["code"], detail);
        }
    }
}

#[tokio::test]
async fn unknown_routes_and_oversized_bodies_use_the_unified_error() {
    let api = Api::new(0).await;
    let (status, doc) = api.get("/v1/nothing").await;
    assert_error(status, &doc, 404, "InvalidInput", "not_found");
    let big = format!("{{\"onml\":\"{}\"}}", "a".repeat(17 << 20));
    let (status, _, bytes) = api
        .raw(
            Method::POST,
            "/v1/onml/validate",
            Some(big),
            Some(&api.token),
        )
        .await;
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_error(status, &doc, 413, "InvalidInput", "payload_too_large");
}

#[test]
fn error_responses_never_contain_a_path_or_the_token_by_construction() {
    // The messages of the interface are static; the path policy test covers paths. Here the
    // shape: every constructor produces a message that is not empty and has no separator.
    for e in [
        nifelheim_api::ApiError::invalid_path(),
        nifelheim_api::ApiError::unauthorized(),
        nifelheim_api::ApiError::forbidden(),
        nifelheim_api::ApiError::too_large(),
        nifelheim_api::ApiError::bad_request(),
    ] {
        assert!(!e.message.is_empty() && !e.message.contains('/'), "{e}");
    }
}

#[tokio::test]
async fn approved_parts_are_locked_for_a_client_until_it_lifts_the_lock() {
    use nifelheim_core::Actor;
    let api = Api::new(0).await;
    let (project, _) = book(&api.core, api.env.dir.path(), true).await;
    let id = project.to_string();
    let (status, doc) = api
        .post(
            "/v1/audiobooks/render",
            json!({"project_id": id, "onml": BOOK, "quality_check": true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    for s in ["s1", "s2", "s3"] {
        api.core
            .audiobook_approve(project, s, 1, &Actor::human("tester"))
            .await
            .unwrap();
    }
    let (status, doc) = api
        .post(
            "/v1/audiobooks/locks",
            json!({"project_id": id, "onml": BOOK}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(
        (doc["work"].clone(), doc["locked"].clone()),
        (json!("locked"), json!(3))
    );
    assert!(!doc.to_string().contains("Satz"), "no manuscript text");

    // A change the client could slip in through `allow_replace` is refused: 409, ids and hint.
    let changed = BOOK.replace(
        "Der dritte Satz kommt nun.",
        "Der dritte Satz wurde korrigiert.",
    );
    let (status, doc) = api
        .post(
            "/v1/audiobooks/render",
            json!({"project_id": id, "onml": changed, "allow_replace": ["s3"]}),
        )
        .await;
    assert_error(status, &doc, 409, "InvalidInput", "approved_locked");
    assert_eq!(doc["error"]["parts"], json!(["s3"]));
    assert_eq!(doc["error"]["count"], 1);
    assert_eq!(doc["error"]["hint"], "unlock_approved");
    // Without it the part is left out.
    let (status, doc) = api
        .post(
            "/v1/audiobooks/render",
            json!({"project_id": id, "onml": changed}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["skipped_locked"].as_array().unwrap().len(), 3);

    // The lift needs a scope and a reason.
    for body in [
        json!({"project_id": id, "onml": BOOK, "scope": "chapter:c2", "reason": " "}),
        json!({"project_id": id, "onml": BOOK, "scope": "book", "reason": "x"}),
        json!({"project_id": id, "onml": BOOK, "reason": "x"}),
        json!({"project_id": id, "onml": BOOK, "scope": "all", "reason": "x", "override": true}),
    ] {
        let (status, doc) = api.post("/v1/audiobooks/locks/unlock", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{doc}");
    }
    let (status, doc) = api
        .post(
            "/v1/audiobooks/locks/unlock",
            json!({"project_id": id, "onml": BOOK, "scope": "chapter:c2", "reason": "corrected sentence"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(
        (doc["unlocked"].clone(), doc["count"].clone()),
        (json!(["s3"]), json!(1))
    );
    assert!(doc["snapshot"].is_string());
    let (status, doc) = api
        .post(
            "/v1/audiobooks/render",
            json!({"project_id": id, "onml": changed, "quality_check": true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["report"]["rendered"].as_array().unwrap().len(), 1);
    // The part changed: it can no longer be locked again.
    let (status, doc) = api
        .post(
            "/v1/audiobooks/locks/relock",
            json!({"project_id": id, "onml": changed, "scope": "chapter:c2"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(
        (doc["changed"].clone(), doc["count"].clone()),
        (json!(["s3"]), json!(0))
    );
    // The REST client cannot release: there is no route, and the core refuses an agent.
    let (status, _) = api.post("/v1/audiobooks/approve", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// ADR 0021: `speak` makes a job of its own and never writes into the segment store of an
/// audiobook, so it cannot replace an approved part, even with the project of the book named.
/// The lock stays as it was, no protocol entry is made, and the request has no way to name a part.
#[tokio::test]
async fn speech_in_the_project_of_a_book_leaves_approved_parts_and_their_lock_untouched() {
    use nifelheim_core::Actor;
    let api = Api::new(0).await;
    let (project, _) = book(&api.core, api.env.dir.path(), true).await;
    let id = project.to_string();
    let (status, doc) = api
        .post(
            "/v1/audiobooks/render",
            json!({"project_id": id, "onml": BOOK, "quality_check": true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    for s in ["s1", "s2", "s3"] {
        api.core
            .audiobook_approve(project, s, 1, &Actor::human("tester"))
            .await
            .unwrap();
    }
    let root = api.core.open_project(project).await.unwrap().root;
    let before = tree_digest(&root.join("audiobook"));
    let audit = api.core.production_audit(project).await.unwrap().len();
    let locks = json!({"project_id": id, "onml": BOOK});

    let (status, doc) = api.post("/v1/audiobooks/locks", locks.clone()).await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    let locked_before = doc.clone();
    for input in ["Der dritte Satz kommt nun.", "Etwas ganz anderes."] {
        let (status, _, bytes) = api
            .call(
                Method::POST,
                "/v1/audio/speech",
                Some(json!({"model": "mock-tts", "input": input, "project_id": id})),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&bytes)
        );
    }
    // A part cannot even be named: the request has no field for it.
    for extra in [json!({"segment": "s3"}), json!({"replace_approved": true})] {
        let mut body = json!({"model": "mock-tts", "input": "x", "project_id": id});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (status, doc) = api.post("/v1/audio/speech", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{doc}");
    }

    let (status, doc) = api.post("/v1/audiobooks/locks", locks).await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc, locked_before, "the lock report did not change");
    assert_eq!(doc["locked"], 3);
    assert_eq!(
        tree_digest(&root.join("audiobook")),
        before,
        "the audiobook store is byte-identical"
    );
    assert_eq!(
        api.core.production_audit(project).await.unwrap().len(),
        audit
    );
}

const BOUNDARY: &str = "nifelheim-test-boundary";

fn form_type() -> String {
    format!("multipart/form-data; boundary={BOUNDARY}")
}

/// One part of a form; `file` is `(file name, bytes)`.
fn part(name: &str, file: Option<&str>, data: &[u8]) -> Vec<u8> {
    let mut out =
        format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"").into_bytes();
    if let Some(f) = file {
        out.extend(format!("; filename=\"{f}\"\r\nContent-Type: audio/wav").into_bytes());
    }
    out.extend(b"\r\n\r\n");
    out.extend(data);
    out.extend(b"\r\n");
    out
}

fn form(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut out: Vec<u8> = parts.concat();
    out.extend(format!("--{BOUNDARY}--\r\n").into_bytes());
    out
}

/// A WAV header that claims `data` bytes of 16-bit mono at 16 kHz (no samples follow).
fn wav_header(data: u32) -> Vec<u8> {
    let mut b = b"RIFF".to_vec();
    b.extend((36 + data).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(16_000u32.to_le_bytes());
    b.extend(32_000u32.to_le_bytes());
    b.extend(2u16.to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend(data.to_le_bytes());
    b
}

async fn asr_api() -> Api {
    Api::with(
        0,
        ServiceOptions {
            asr: Some(nifelheim_api::AsrConfig::Fake(
                [("audio.wav".to_owned(), "hallo upload".to_owned())].into(),
            )),
            ..ServiceOptions::default()
        },
    )
    .await
}

#[tokio::test]
async fn multipart_transcription_takes_an_upload_and_leaves_nothing_behind() {
    let api = asr_api().await;
    let wav = tone_wav_bytes(1);
    // The client's file name (here a traversal) is never used.
    let body = form(&[
        part("model", None, b"whisper-1"),
        part("language", None, b"de"),
        part("response_format", None, b"json"),
        part("file", Some("../../evil.wav"), &wav),
    ]);
    let (status, doc) = api.upload(&form_type(), body).await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["text"], "hallo upload");
    assert_eq!(doc["schema_version"], "v1");
    assert_eq!(api.leftover_uploads(), 0);
    assert!(!api.env.data.join("evil.wav").exists());

    // Only the content decides the format: a name saying `.mp3` on WAV bytes still works.
    let body = form(&[part("file", Some("x.mp3"), &wav)]);
    let (status, doc) = api.upload(&form_type(), body).await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(api.leftover_uploads(), 0);
}

#[tokio::test]
async fn multipart_transcription_rejects_bad_forms() {
    let api = asr_api().await;
    let wav = tone_wav_bytes(1);
    let file = part("file", Some("a.wav"), &wav);

    // Not multipart at all: the JSON branch refuses it.
    let (status, doc) = api.upload("text/plain", b"hello".to_vec()).await;
    assert_error(status, &doc, 400, "InvalidInput", "invalid_request");
    // Multipart without a boundary, with a boundary that never appears, and cut off.
    let (status, doc) = api
        .upload("multipart/form-data", form(std::slice::from_ref(&file)))
        .await;
    assert_error(status, &doc, 400, "InvalidInput", "invalid_request");
    let (status, doc) = api
        .upload(&form_type(), b"no boundary here at all".to_vec())
        .await;
    assert_error(status, &doc, 400, "InvalidInput", "invalid_request");
    let (status, doc) = api.upload(&form_type(), file.clone()).await;
    assert_error(status, &doc, 400, "InvalidInput", "invalid_request");
    let mut cut = file.clone();
    cut.truncate(cut.len() / 2);
    let (status, doc) = api.upload(&form_type(), cut).await;
    assert_error(status, &doc, 400, "InvalidInput", "invalid_request");

    for (parts, code, class, detail) in [
        // No file.
        (
            vec![part("model", None, b"m")],
            400,
            "InvalidInput",
            "invalid_input",
        ),
        // Two files, an unknown field, an unwanted option.
        (
            vec![file.clone(), file.clone()],
            400,
            "InvalidInput",
            "invalid_field",
        ),
        (
            vec![file.clone(), part("path", None, b"/etc/passwd")],
            400,
            "InvalidInput",
            "invalid_field",
        ),
        (
            vec![file.clone(), part("temperature", None, b"0")],
            400,
            "InvalidInput",
            "invalid_field",
        ),
        // Values.
        (
            vec![file.clone(), part("language", None, b"German!")],
            400,
            "InvalidInput",
            "invalid_input",
        ),
        (
            vec![file.clone(), part("model", None, b"a b;c")],
            400,
            "InvalidInput",
            "invalid_input",
        ),
        (
            vec![file.clone(), part("model", None, &[b'a'; 300])],
            400,
            "InvalidInput",
            "invalid_request",
        ),
        (
            vec![file.clone(), part("response_format", None, b"srt")],
            501,
            "UnsupportedCapability",
            "unsupported_response_format",
        ),
        // Content: not audio, a cut-off WAV, a WAV longer than the duration limit.
        (
            vec![part("file", Some("a.wav"), b"just some text")],
            400,
            "InvalidInput",
            "audio_unsupported",
        ),
        (
            vec![part("file", Some("a.wav"), b"RIFF")],
            400,
            "InvalidInput",
            "audio_unsupported",
        ),
        (
            vec![part("file", Some("a.wav"), &wav_header(u32::MAX / 2))],
            400,
            "InvalidInput",
            "audio_too_long",
        ),
    ] {
        let (status, doc) = api.upload(&form_type(), form(&parts)).await;
        assert_error(status, &doc, code, class, detail);
        assert_eq!(api.leftover_uploads(), 0, "{detail}");
    }
}

#[tokio::test]
async fn multipart_transcription_caps_the_upload_size() {
    let api = asr_api().await;
    let mut big = wav_header(1000);
    big.resize(nifelheim_api::service::MAX_UPLOAD_BYTES as usize + 1024, 0);
    let (status, doc) = api
        .upload(&form_type(), form(&[part("file", Some("a.wav"), &big)]))
        .await;
    assert_error(status, &doc, 413, "InvalidInput", "payload_too_large");
    // Far beyond the cap: the body limit of the route answers the same way.
    big.resize(
        nifelheim_api::service::MAX_UPLOAD_BYTES as usize + (4 << 20),
        0,
    );
    let (status, doc) = api
        .upload(&form_type(), form(&[part("file", Some("a.wav"), &big)]))
        .await;
    assert_error(status, &doc, 413, "InvalidInput", "payload_too_large");
    assert_eq!(api.leftover_uploads(), 0);
    // The other routes keep their 16 MiB limit.
    let (status, doc) = api
        .post("/v1/onml/validate", json!({"onml": "x".repeat(17 << 20)}))
        .await;
    assert_error(status, &doc, 413, "InvalidInput", "payload_too_large");
}

#[tokio::test]
async fn multipart_transcription_without_a_recognizer_is_refused_before_storing() {
    let api = Api::new(0).await;
    let body = form(&[part("file", Some("a.wav"), &tone_wav_bytes(1))]);
    let (status, doc) = api.upload(&form_type(), body).await;
    assert_error(
        status,
        &doc,
        501,
        "UnsupportedCapability",
        "asr_not_configured",
    );
    assert_eq!(api.leftover_uploads(), 0);
    // Without the token the form is not even looked at.
    let (status, _, _) = api
        .raw(
            Method::POST,
            "/v1/audio/transcriptions",
            Some(String::new()),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn job_assets_list_the_confirmed_files_in_order() {
    let api = Api::new(0).await;
    let (status, headers, _) = api
        .call(
            Method::POST,
            "/v1/audio/speech",
            Some(json!({"model": "mock-tts", "input": "Eins.\n\nZwei.\n\nDrei."})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let id = headers["x-nifelheim-job-id"].to_str().unwrap().to_owned();
    let (status, doc) = api.get(&format!("/v1/jobs/{id}/assets")).await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["schema_version"], "v1");
    assert_eq!(doc["job"]["job_id"], id.as_str());
    let assets = doc["assets"].as_array().unwrap();
    assert_eq!(assets.len(), 3);
    let paths: Vec<&str> = assets.iter().map(|a| a["path"].as_str().unwrap()).collect();
    let mut sorted = paths.clone();
    sorted.sort_unstable();
    assert_eq!(paths, sorted);
    for a in assets {
        assert_eq!(a["sha256"].as_str().unwrap().len(), 64);
        assert!(a["size_bytes"].as_u64().unwrap() > 0);
        assert!(!a["path"].as_str().unwrap().starts_with('/'));
    }
    let (status, doc) = api.get("/v1/jobs/not-an-id/assets").await;
    assert_error(status, &doc, 400, "InvalidInput", "invalid_input");
    let (status, doc) = api
        .get(&format!(
            "/v1/jobs/{}/assets",
            nifelheim_domain::JobId::new()
        ))
        .await;
    assert_eq!(status.as_u16(), 404, "{doc}");
}
