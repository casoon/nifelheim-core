//! AT-07 security tests of the REST adapter: token, loopback, Host, tampered model, path
//! traversal. Real sockets where the transport matters, in-process where the peer is faked.

mod common;

use std::{net::SocketAddr, time::Duration};

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, header},
};
use common::{Env, tone_wav_bytes, tree_digest};
use nifelheim_api::{
    Service, ServiceOptions,
    auth::{Token, validate_bind},
    limit::RateLimit,
    rest::{self, Guard},
};
use serde_json::{Value, json};
use tower::ServiceExt;

struct Live {
    env: Env,
    base: String,
    token: String,
    port: u16,
    _stop: tokio::sync::oneshot::Sender<()>,
}

async fn live() -> Live {
    live_with(Token::generate().unwrap(), |g| g).await
}

async fn live_limited(per_second: u32, burst: u32) -> Live {
    let limit = RateLimit::new(per_second, burst).unwrap();
    live_with(Token::generate().unwrap(), move |g| {
        g.with_rate_limit(Some(limit))
    })
    .await
}

async fn live_with(token: Token, tweak: impl FnOnce(Guard) -> Guard) -> Live {
    let env = Env::new().await;
    let core = env.core(Duration::ZERO).await;
    let service = Service::new(
        core,
        ServiceOptions {
            asr: Some(nifelheim_api::AsrConfig::Fake(Default::default())),
            ..ServiceOptions::default()
        },
    )
    .unwrap();
    let secret = token.secret().to_owned();
    let listener = rest::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let guard = tweak(Guard::new(token, addr).unwrap());
    let (stop, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(rest::serve(listener, rest::router(service, guard), async {
        let _ = rx.await;
    }));
    Live {
        env,
        base: format!("http://{addr}"),
        token: secret,
        port: addr.port(),
        _stop: stop,
    }
}

#[tokio::test]
async fn no_token_or_a_wrong_token_is_401_and_the_right_one_passes() {
    let l = live().await;
    let c = reqwest::Client::new();
    let url = format!("{}/v1/models", l.base);
    for auth in [
        None,
        Some("Bearer wrong".to_owned()),
        Some("Basic abc".to_owned()),
        Some(format!("Bearer {}x", l.token)),
        Some(format!("bearer {}", l.token)),
        Some("Bearer ".to_owned()),
    ] {
        let mut r = c.get(&url);
        if let Some(a) = auth {
            r = r.header(header::AUTHORIZATION, a);
        }
        let resp = r.send().await.unwrap();
        assert_eq!(resp.status(), 401);
        assert_eq!(resp.headers()[header::WWW_AUTHENTICATE], "Bearer");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["code"], "unauthorized");
        assert!(!body.to_string().contains(&l.token));
    }
    // Writes and streams are guarded as well.
    for (m, p) in [
        ("POST", "/v1/audio/speech"),
        ("GET", "/v1/jobs"),
        ("GET", "/v1/events"),
        ("DELETE", "/v1/jobs/x"),
        ("GET", "/v1/unknown"),
    ] {
        let resp = c
            .request(m.parse().unwrap(), format!("{}{p}", l.base))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 401, "{m} {p}");
    }
    let ok = c.get(&url).bearer_auth(&l.token).send().await.unwrap();
    assert_eq!(ok.status(), 200);
}

#[tokio::test]
async fn a_foreign_host_header_is_refused_even_with_the_token() {
    let l = live().await;
    let c = reqwest::Client::new();
    for host in [
        "evil.example",
        "evil.example:80",
        &format!("evil.example:{}", l.port),
        "127.0.0.1:1",
        "0.0.0.0",
    ] {
        let resp = c
            .get(format!("{}/v1/health", l.base))
            .bearer_auth(&l.token)
            .header(header::HOST, host)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 403, "{host}");
    }
    let ok = c
        .get(format!("{}/v1/health", l.base))
        .bearer_auth(&l.token)
        .header(header::HOST, format!("localhost:{}", l.port))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
}

#[tokio::test]
async fn non_loopback_binds_and_peers_are_rejected() {
    for bad in [
        "0.0.0.0:7000",
        "192.168.1.5:7000",
        "10.0.0.1:0",
        "[::]:7000",
        "8.8.8.8:80",
    ] {
        let addr: SocketAddr = bad.parse().unwrap();
        assert!(validate_bind(addr).is_err(), "{bad}");
        assert!(rest::bind(addr).await.is_err(), "{bad}");
        assert!(
            Guard::new(Token::generate().unwrap(), addr).is_err(),
            "{bad}"
        );
    }
    for ok in ["127.0.0.1:0", "[::1]:0", "127.0.0.2:0"] {
        validate_bind(ok.parse().unwrap()).unwrap();
    }

    // A request that arrives from a non-loopback peer, or from an unknown one, is refused
    // before the token is even looked at.
    let env = Env::new().await;
    let service = Service::new(env.core(Duration::ZERO).await, ServiceOptions::default()).unwrap();
    let token = Token::generate().unwrap();
    let secret = token.secret().to_owned();
    let router = rest::router(
        service,
        Guard::new(token, "127.0.0.1:7878".parse().unwrap()).unwrap(),
    );
    for peer in [Some("10.1.2.3:5000"), Some("[2001:db8::1]:5000"), None] {
        let mut req = Request::builder()
            .uri("/v1/health")
            .header(header::HOST, "127.0.0.1:7878")
            .header(header::AUTHORIZATION, format!("Bearer {secret}"))
            .body(Body::empty())
            .unwrap();
        if let Some(p) = peer {
            req.extensions_mut()
                .insert(ConnectInfo(p.parse::<SocketAddr>().unwrap()));
        }
        let resp = router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), 403, "{peer:?}");
    }
}

#[tokio::test]
async fn a_tampered_model_is_refused_and_no_job_produces_audio() {
    let l = live().await;
    let c = reqwest::Client::new();
    let speech = || {
        c.post(format!("{}/v1/audio/speech", l.base))
            .bearer_auth(&l.token)
            .json(&json!({"model": "mock-tts", "input": "Hallo."}))
    };
    assert_eq!(speech().send().await.unwrap().status(), 200);
    // One byte changes in the installed weights.
    let mut bytes = std::fs::read(l.env.weights()).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(l.env.weights(), bytes).unwrap();
    let resp = speech().send().await.unwrap();
    assert_ne!(resp.status(), 200);
    let status = resp.status();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(
        body["error"]["code"], "checksum_mismatch",
        "{status} {body}"
    );
    assert!(
        !body.to_string().contains("models/")
            && !body
                .to_string()
                .contains(&l.env.data.to_string_lossy().to_string()),
        "no path in the error"
    );
}

#[tokio::test]
async fn path_traversal_is_rejected_and_nothing_on_disk_changes() {
    let l = live().await;
    let outside = l.env.outside();
    std::fs::write(outside.join("secret.onml"), "<book/>").unwrap();
    std::fs::write(outside.join("secret.wav"), tone_wav_bytes(1)).unwrap();
    std::fs::write(l.env.data.join("ok.wav"), tone_wav_bytes(1)).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, l.env.data.join("link")).unwrap();
    let abs_secret = outside.join("secret.onml").to_string_lossy().into_owned();
    let abs_wav = outside.join("secret.wav").to_string_lossy().into_owned();

    let before = tree_digest(l.env.dir.path());
    let c = reqwest::Client::new();
    let attempts: Vec<(&str, Value)> = vec![
        (
            "/v1/onml/validate",
            json!({"path": "../outside/secret.onml"}),
        ),
        ("/v1/onml/validate", json!({"path": abs_secret})),
        ("/v1/onml/validate", json!({"path": "link/secret.onml"})),
        (
            "/v1/onml/validate",
            json!({"path": "a/../../outside/secret.onml"}),
        ),
        ("/v1/onml/validate", json!({"path": "bad\u{0}name"})),
        ("/v1/onml/validate", json!({"path": "/etc/passwd"})),
        (
            "/v1/manuscripts/analyze",
            json!({"path": "../outside/secret.md"}),
        ),
        ("/v1/audio/quality", json!({"path": abs_wav})),
        (
            "/v1/audio/quality",
            json!({"path": "../outside/secret.wav"}),
        ),
        (
            "/v1/audio/transcriptions",
            json!({"path": "link/secret.wav"}),
        ),
        (
            "/v1/voices/clone",
            json!({"name": "X", "path": "../outside/secret.wav"}),
        ),
        ("/v1/voices/clone", json!({"name": "X", "path": abs_wav})),
        (
            "/v1/video/dub",
            json!({"dir": "..", "track": "de", "model": "mock-tts"}),
        ),
        (
            "/v1/video/dub",
            json!({"dir": "link", "track": "de", "model": "mock-tts"}),
        ),
    ];
    for (p, body) in attempts {
        let resp = c
            .post(format!("{}{p}", l.base))
            .bearer_auth(&l.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let text = resp.text().await.unwrap();
        assert!(status.is_client_error(), "{p} {body}: {status} {text}");
        let doc: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(doc["error"]["class"], "InvalidInput", "{p} {body}: {text}");
        assert_eq!(doc["error"]["code"], "invalid_path", "{p} {body}: {text}");
        assert!(
            !text.contains("outside") && !text.contains("secret") && !text.contains("passwd"),
            "no echo: {text}"
        );
    }
    assert_eq!(before, tree_digest(l.env.dir.path()), "no file changed");
    // A file inside the data directory still works.
    let ok = c
        .post(format!("{}/v1/audio/quality", l.base))
        .bearer_auth(&l.token)
        .json(&json!({"path": "ok.wav"}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
}

#[tokio::test]
async fn a_size_limit_protects_the_file_readers() {
    let l = live().await;
    // Just over the ONML limit as a file.
    let big = vec![b'a'; nifelheim_onml::MAX_INPUT_BYTES + 1];
    std::fs::write(l.env.data.join("big.onml"), big).unwrap();
    let resp = reqwest::Client::new()
        .post(format!("{}/v1/onml/validate", l.base))
        .bearer_auth(&l.token)
        .json(&json!({"path": "big.onml"}))
        .send()
        .await
        .unwrap();
    // The reader refuses it like any unusable path; nothing of it is read into memory.
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "invalid_path");
}

#[cfg(unix)]
#[tokio::test]
async fn rotating_the_token_voids_the_old_one_for_the_next_server() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("gateway.token");
    let old = Token::load_or_create(&file).unwrap();
    let c = reqwest::Client::new();

    let first = live_with(Token::read(&file).unwrap(), |g| g).await;
    let url = format!("{}/v1/models", first.base);
    assert_eq!(
        c.get(&url)
            .bearer_auth(old.secret())
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let new = Token::rotate(&file).unwrap();
    assert_ne!(old.secret(), new.secret());
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // A running server keeps the token it read at start (no hot reload) ...
    assert_eq!(
        c.get(&url)
            .bearer_auth(old.secret())
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    // ... the next one reads the new file: the old token is void, the new one passes.
    let second = live_with(Token::read(&file).unwrap(), |g| g).await;
    let url = format!("{}/v1/models", second.base);
    let resp = c.get(&url).bearer_auth(old.secret()).send().await.unwrap();
    assert_eq!(resp.status(), 401);
    assert!(!resp.text().await.unwrap().contains(new.secret()));
    assert_eq!(
        c.get(&url)
            .bearer_auth(new.secret())
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}

#[tokio::test]
async fn the_limit_answers_429_with_retry_after_in_the_unified_error_shape() {
    let l = live_limited(1, 3).await;
    let c = reqwest::Client::new();
    let get = || c.get(format!("{}/v1/models", l.base)).bearer_auth(&l.token);
    for _ in 0..3 {
        assert_eq!(get().send().await.unwrap().status(), 200);
    }
    let resp = get().send().await.unwrap();
    assert_eq!(resp.status(), 429);
    let retry: u64 = resp.headers()[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=2).contains(&retry), "{retry}");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["schema_version"], "v1");
    assert_eq!(body["error"]["class"], "ResourceExhausted");
    assert_eq!(body["error"]["code"], "rate_limited");
    assert!(body["error"]["message"].is_string());
    assert!(!body.to_string().contains(&l.token));
    // Writes are limited as well, and the refusal has no side effect on the route.
    let post = c
        .post(format!("{}/v1/audio/speech", l.base))
        .bearer_auth(&l.token)
        .json(&json!({"model": "mock-tts", "input": "Hallo."}))
        .send()
        .await
        .unwrap();
    assert_eq!(post.status(), 429);
}

#[tokio::test]
async fn the_limit_recovers_and_spares_health() {
    let l = live_limited(20, 2).await;
    let c = reqwest::Client::new();
    let get = || c.get(format!("{}/v1/jobs", l.base)).bearer_auth(&l.token);
    assert_eq!(get().send().await.unwrap().status(), 200);
    assert_eq!(get().send().await.unwrap().status(), 200);
    assert_eq!(get().send().await.unwrap().status(), 429);
    // Health is never limited, and does not use up what is left.
    for _ in 0..20 {
        let h = c
            .get(format!("{}/v1/health", l.base))
            .bearer_auth(&l.token)
            .send()
            .await
            .unwrap();
        assert_eq!(h.status(), 200);
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(get().send().await.unwrap().status(), 200);
}

#[tokio::test]
async fn requests_without_the_token_do_not_use_up_the_limit() {
    let l = live_limited(1, 2).await;
    let c = reqwest::Client::new();
    for _ in 0..10 {
        let resp = c.get(format!("{}/v1/jobs", l.base)).send().await.unwrap();
        assert_eq!(resp.status(), 401);
    }
    let ok = c
        .get(format!("{}/v1/jobs", l.base))
        .bearer_auth(&l.token)
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
}
