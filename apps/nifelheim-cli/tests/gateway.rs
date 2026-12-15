//! The gateway, the MCP server and the CLI against each other, as real processes.
//! Acceptance: a second `nifelheim` process pauses and resumes a job through the gateway; REST,
//! MCP and CLI agree on `validate_onml`, `plan_audiobook` and on job ids. Mock engine,
//! synthetic text and audio, nothing leaves the machine.

#[path = "../../../crates/nifelheim-api/tests/common/mod.rs"]
mod api_common;

use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

use api_common::{BAD_BOOK, BOOK, book};
use nifelheim_api::{auth::Token, gateway};
use reqwest::Method;
use serde_json::{Value, json};

struct Env {
    inner: api_common::Env,
    manifests: PathBuf,
}

impl Env {
    async fn new() -> Self {
        let inner = api_common::Env::new().await;
        let manifests = inner.dir.path().join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        std::fs::write(
            manifests.join("mock.json"),
            inner.manifest.to_json().unwrap(),
        )
        .unwrap();
        nifelheim_core::terms::accept(
            &inner.data,
            &nifelheim_core::Actor::human("test"),
            nifelheim_core::terms::TermsLang::De,
        )
        .unwrap();
        Self { inner, manifests }
    }

    fn data(&self) -> &Path {
        &self.inner.data
    }

    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nifelheim"));
        c.arg("--data-dir")
            .arg(self.data())
            .env("NIFELHEIM_MANIFEST_DIR", &self.manifests)
            .env_remove("NIFELHEIM_MOCK_DELAY_MS")
            .env_remove("NIFELHEIM_MOCK_AUDIO")
            .env_remove("NIFELHEIM_DATA_DIR");
        c
    }

    /// Runs `nifelheim --json <args>` to the end: (exit code, first stdout line as JSON, stderr).
    fn run(&self, args: &[&str]) -> (i32, Value, String) {
        let out = self
            .command()
            .arg("--json")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        let doc = stdout
            .lines()
            .next()
            .and_then(|l| serde_json::from_str(l).ok())
            .unwrap_or(Value::Null);
        (
            out.status.code().unwrap(),
            doc,
            String::from_utf8(out.stderr).unwrap(),
        )
    }

    fn path(&self, name: &str) -> String {
        self.inner
            .dir
            .path()
            .join(name)
            .to_str()
            .unwrap()
            .to_owned()
    }
}

/// A running `nifelheim serve`. Dropping it kills the process.
struct Server {
    child: Child,
    url: String,
    token: String,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
}

impl Server {
    /// Starts `serve` with `extra` flags. A sibling test thread that forks at the same moment can
    /// hold the lock file of a core this process dropped a moment ago for a few milliseconds:
    /// that exit (code 5) is retried, nothing else.
    fn start(env: &Env, delay_ms: u64, extra: &[&str]) -> Self {
        for _ in 0..100 {
            let mut c = env.command();
            c.args(["serve", "--engine", "mock"])
                .args(extra)
                .env("NIFELHEIM_MOCK_DELAY_MS", delay_ms.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            let mut child = c.spawn().unwrap();
            let stdin = child.stdin.take();
            let stdout = child.stdout.take().map(BufReader::new);
            if !extra.contains(&"--rest") {
                return Self {
                    child,
                    url: String::new(),
                    token: String::new(),
                    stdin,
                    stdout,
                };
            }
            let started = Instant::now();
            loop {
                if let Some(info) = gateway::read(env.data())
                    && let Ok(token) = Token::read(&env.data().join(&info.token_file))
                    && info.pid == child.id()
                {
                    return Self {
                        child,
                        url: info.url,
                        token: token.secret().to_owned(),
                        stdin,
                        stdout,
                    };
                }
                if let Some(status) = child.try_wait().unwrap() {
                    assert_eq!(status.code(), Some(5), "serve exited early: {status}");
                    break;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(30),
                    "serve did not start"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the data directory stayed locked");
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let client = reqwest::Client::new();
        let mut req = client
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(&self.token);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status().as_u16();
        (status, resp.json().await.unwrap_or(Value::Null))
    }

    async fn rest(&self, path: &str, body: Value) -> Value {
        let (status, doc) = self.call(Method::POST, path, Some(body)).await;
        assert!(status < 300, "{path}: {status} {doc}");
        doc
    }

    /// SIGTERM, then wait: the server shuts down cleanly and removes `gateway.json`.
    fn terminate(mut self) -> i32 {
        drop(self.stdin.take());
        Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .unwrap();
        self.child.wait().unwrap().code().unwrap_or(-1)
    }

    /// One MCP request over stdio; notifications are skipped.
    fn mcp(&mut self, id: u64, method: &str, params: Value) -> Value {
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        let stdout = self.stdout.as_mut().unwrap();
        loop {
            let mut buf = String::new();
            assert!(stdout.read_line(&mut buf).unwrap() > 0, "server closed");
            let v: Value = serde_json::from_str(&buf)
                .unwrap_or_else(|_| panic!("stdout carries more than the protocol: {buf}"));
            if v["id"] == id {
                return v;
            }
        }
    }

    fn mcp_init(&mut self) {
        let r = self.mcp(
            1,
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}),
        );
        assert_eq!(r["result"]["serverInfo"]["name"], "nifelheim", "{r}");
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
        )
        .unwrap();
        stdin.flush().unwrap();
    }

    fn tool(&mut self, id: u64, name: &str, args: Value) -> Value {
        let r = self.mcp(id, "tools/call", json!({"name": name, "arguments": args}));
        r["result"].clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn wait_state(env: &Env, id: &str, want: &str) -> Value {
    for _ in 0..400 {
        let (code, doc, err) = env.run(&["jobs", "status", id]);
        assert_eq!(code, 0, "{err}");
        if doc["state"] == want {
            return doc;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("job {id} never reached {want}");
}

#[tokio::test]
async fn a_second_process_pauses_and_resumes_a_job_through_the_gateway() {
    let env = Env::new().await;
    let server = Server::start(&env, 150, &["--rest", "--bind", "127.0.0.1:0"]);

    let doc = server
        .rest(
            "/v1/jobs",
            json!({"kind": "tts", "model": "mock-tts", "input": "A.\n\nB.\n\nC.\n\nD.\n\nE.\n\nF."}),
        )
        .await;
    let id = doc["job"]["job_id"].as_str().unwrap().to_owned();

    // Same id in the CLI list: CLI, REST and core share one job id.
    let (code, list, err) = env.run(&["jobs", "list"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .any(|j| j["job_id"] == id.as_str()),
        "{list}"
    );

    let (code, doc, err) = env.run(&["jobs", "pause", &id]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        (doc["ok"].clone(), doc["state"].as_str()),
        (json!(true), Some("paused"))
    );
    let paused = wait_state(&env, &id, "paused").await;
    let confirmed = paused["segments_confirmed"].as_u64().unwrap();
    assert!(confirmed < 6, "paused before the end: {paused}");

    // The REST view of the same job says the same.
    let (_, rest) = server
        .call(Method::GET, &format!("/v1/jobs/{id}"), None)
        .await;
    assert_eq!(rest["job"]["state"], "paused");
    assert_eq!(rest["job"]["segments_confirmed"], confirmed);

    let (code, doc, err) = env.run(&["jobs", "resume", &id]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["job_id"], id.as_str());
    let done = wait_state(&env, &id, "completed").await;
    assert_eq!(done["segments_confirmed"], 6);
    // Through the gateway `jobs status --json` lists the assets, like the local command.
    assert_eq!(done["assets"].as_array().map(Vec::len), Some(6), "{done}");
    assert!(done["assets"][0]["sha256"].is_string());

    // A cancelled job keeps its project; the exit code of a bad id is 3.
    let (code, ..) = env.run(&["jobs", "pause", "not-an-id"]);
    assert_eq!(code, 3);
    let (code, doc, _) = env.run(&["jobs", "pause", &id]);
    assert_eq!(code, 3, "a completed job cannot be paused: {doc}");

    // Shut down cleanly: the gateway file goes, the data directory is free again and the
    // CLI works on it directly with the same job.
    assert_eq!(server.terminate(), 0);
    assert!(gateway::read(env.data()).is_none());
    let (code, status, err) = env.run(&["jobs", "status", &id]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(status["job_id"], id.as_str());
    assert_eq!(status["state"], "completed");
}

#[tokio::test]
async fn a_stale_gateway_file_is_ignored() {
    let env = Env::new().await;
    let server = Server::start(&env, 0, &["--rest", "--bind", "127.0.0.1:0"]);
    let info = gateway::read(env.data()).unwrap();
    drop(server); // killed: the file stays behind
    assert!(gateway::read(env.data()).is_some());
    let (code, list, err) = env.run(&["jobs", "list"]);
    assert_eq!(code, 0, "{err} {info:?}");
    assert_eq!(list, json!([]));
}

#[tokio::test]
async fn serve_refuses_unusable_flags_before_it_takes_the_lock() {
    let env = Env::new().await;
    for (args, want) in [
        (vec!["serve", "--engine", "mock"], 2),
        (vec!["serve", "--engine", "mock", "--mcp-http"], 2),
        (
            vec![
                "serve",
                "--engine",
                "mock",
                "--rest",
                "--bind",
                "0.0.0.0:7878",
            ],
            3,
        ),
        (
            vec![
                "serve",
                "--engine",
                "mock",
                "--rest",
                "--bind",
                "192.168.1.5:7878",
            ],
            3,
        ),
        (
            vec!["serve", "--engine", "mock", "--rest", "--bind", "[::]:7878"],
            3,
        ),
        (
            vec!["serve", "--engine", "mock", "--rest", "--bind", "localhost"],
            3,
        ),
    ] {
        let out = env
            .command()
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(want), "{args:?}");
    }
    assert!(gateway::read(env.data()).is_none());
    assert!(
        !env.data().join("gateway.token").exists(),
        "no token without a listener"
    );
    // The data directory was never held.
    assert_eq!(env.run(&["jobs", "list"]).0, 0);
}

#[tokio::test]
async fn the_token_file_is_private_and_the_gateway_needs_it() {
    let env = Env::new().await;
    let server = Server::start(&env, 0, &["--rest", "--bind", "127.0.0.1:0"]);
    let file = env.data().join("gateway.token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let info = std::fs::read_to_string(env.data().join("gateway.json")).unwrap();
    assert!(
        !info.contains(&server.token),
        "gateway.json names the file, not the token"
    );
    assert!(server.url.starts_with("http://127.0.0.1:"));
    let bare = reqwest::get(format!("{}/v1/models", server.url))
        .await
        .unwrap();
    assert_eq!(bare.status(), 401);
}

#[tokio::test]
async fn cli_rest_and_mcp_agree_on_validate_onml_and_plan_audiobook() {
    let env = Env::new().await;
    // Setup through the core (project, voices, casting), then everything through processes.
    let core = env.inner.core(Duration::ZERO).await;
    let (_, casting) = book(&core, env.inner.dir.path(), true).await;
    let (_, locked) = book(&core, env.inner.dir.path(), false).await;
    drop(core);
    let files = [("ok.onml", BOOK), ("bad.onml", BAD_BOOK)];
    for (n, t) in files {
        std::fs::write(env.inner.dir.path().join(n), t).unwrap();
    }
    std::fs::write(
        env.inner.dir.path().join("casting.json"),
        casting.to_string(),
    )
    .unwrap();
    std::fs::write(env.inner.dir.path().join("locked.json"), locked.to_string()).unwrap();

    // CLI first: it opens the core itself, so no service may hold it.
    let mut cli_validate = Vec::new();
    for n in ["ok.onml", "bad.onml"] {
        let (code, doc, _) = env.run(&["onml", "validate", &env.path(n)]);
        assert_eq!(code, if n == "ok.onml" { 0 } else { 3 });
        cli_validate.push((doc["valid"].clone(), doc["diagnostics"].clone()));
    }
    let mut cli_plan = Vec::new();
    for c in ["casting.json", "locked.json"] {
        let (code, doc, err) = env.run(&[
            "audiobook",
            "plan",
            &env.path("ok.onml"),
            "--casting",
            &env.path(c),
        ]);
        assert_eq!(code, if c == "casting.json" { 0 } else { 3 }, "{err}");
        cli_plan.push(doc["plan"].clone());
    }
    assert_eq!(cli_validate[0].0, true);
    assert_eq!(cli_validate[1].0, false);
    assert!(!cli_plan[1]["findings"].as_array().unwrap().is_empty());

    let mut server = Server::start(&env, 0, &["--rest", "--bind", "127.0.0.1:0", "--mcp-stdio"]);
    server.mcp_init();
    for (i, n) in ["ok.onml", "bad.onml"].iter().enumerate() {
        let text = std::fs::read_to_string(env.path(n)).unwrap();
        let rest = server
            .rest("/v1/onml/validate", json!({"onml": text}))
            .await;
        let mcp = server.tool(10 + i as u64, "validate_onml", json!({"onml": text}));
        let mcp = &mcp["structuredContent"];
        assert_eq!(rest["valid"], cli_validate[i].0, "{n}");
        assert_eq!(rest["diagnostics"], cli_validate[i].1, "{n}");
        assert_eq!(mcp["valid"], rest["valid"]);
        assert_eq!(mcp["diagnostics"], rest["diagnostics"]);
    }
    for (i, (c, want_ready)) in [("casting.json", true), ("locked.json", false)]
        .iter()
        .enumerate()
    {
        let casting: Value = serde_json::from_slice(&std::fs::read(env.path(c)).unwrap()).unwrap();
        let args = json!({"onml": BOOK, "casting": casting});
        let rest = server.rest("/v1/audiobooks/plan", args.clone()).await;
        let mcp = server.tool(20 + i as u64, "plan_audiobook", args);
        assert_eq!(rest["ready"], *want_ready);
        assert_eq!(rest["plan"], cli_plan[i], "REST and CLI plan of {c}");
        assert_eq!(
            mcp["structuredContent"]["plan"], cli_plan[i],
            "MCP and CLI plan of {c}"
        );
    }
}

#[tokio::test]
async fn job_ids_are_the_same_in_cli_rest_and_mcp() {
    let env = Env::new().await;
    // A job made by the CLI ...
    let out = env.path("cli.wav");
    let (code, spoken, err) = env.run(&[
        "speak", "Vom CLI.", "--model", "mock-tts", "--engine", "mock", "--out", &out,
    ]);
    assert_eq!(code, 0, "{err}");
    let cli_job = spoken["job_id"].as_str().unwrap().to_owned();

    let mut server = Server::start(&env, 0, &["--rest", "--bind", "127.0.0.1:0", "--mcp-stdio"]);
    server.mcp_init();
    // ... is a job of the gateway ...
    let (_, rest) = server
        .call(Method::GET, &format!("/v1/jobs/{cli_job}"), None)
        .await;
    assert_eq!(rest["job"]["job_id"], cli_job.as_str());
    assert_eq!(rest["job"]["state"], "completed");
    let status = server.tool(5, "get_job_status", json!({"job_id": cli_job}));
    assert_eq!(status["structuredContent"]["job"], rest["job"]);

    // ... and one made over MCP is one of REST and, after shutdown, of the CLI.
    let made = server.tool(
        6,
        "generate_speech",
        json!({"model": "mock-tts", "input": "Über MCP."}),
    );
    let mcp_job = made["structuredContent"]["job"]["job_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_, rest) = server
        .call(Method::GET, &format!("/v1/jobs/{mcp_job}"), None)
        .await;
    assert_eq!(rest["job"], made["structuredContent"]["job"]);
    let (code, list, _) = env.run(&["jobs", "list"]);
    assert_eq!(code, 0);
    let ids: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["job_id"].as_str().unwrap())
        .collect();
    assert!(
        ids.contains(&cli_job.as_str()) && ids.contains(&mcp_job.as_str()),
        "{ids:?}"
    );
    assert_eq!(server.terminate(), 0);
    let (code, local, _) = env.run(&["jobs", "status", &mcp_job]);
    assert_eq!(code, 0);
    assert_eq!(local["state"], "completed");
    assert_eq!(local["segments"], rest["job"]["segments"]);
}

#[tokio::test]
async fn serve_mcp_stdio_writes_nothing_but_the_protocol() {
    let env = Env::new().await;
    let mut server = Server::start(&env, 0, &["--mcp-stdio"]);
    server.mcp_init();
    let list = server.mcp(2, "tools/list", json!({}));
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 16, "{names:?}");
    // Every line was parsed as JSON-RPC by `mcp`; the protocol has an unknown tool as an error.
    let r = server.mcp(3, "tools/call", json!({"name": "rm_rf", "arguments": {}}));
    assert!(r.get("error").is_some(), "{r}");
    // No REST without --rest: no gateway file, no token.
    assert!(gateway::read(env.data()).is_none());
    // The client leaves: the server ends by itself with 0.
    drop(server.stdin.take());
    let status = server.child.wait().unwrap();
    assert_eq!(status.code(), Some(0));
}

#[tokio::test]
async fn mcp_over_http_sits_behind_the_same_guard() {
    let env = Env::new().await;
    let server = Server::start(&env, 0, &["--rest", "--mcp-http", "--bind", "127.0.0.1:0"]);
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}});
    let client = reqwest::Client::new();
    let post = |token: Option<&str>| {
        let mut r = client
            .post(format!("{}/mcp", server.url))
            .header("accept", "application/json, text/event-stream")
            .json(&init);
        if let Some(t) = token {
            r = r.bearer_auth(t);
        }
        r
    };
    assert_eq!(post(None).send().await.unwrap().status(), 401);
    assert_eq!(post(Some("0000")).send().await.unwrap().status(), 401);
    // A foreign Host is refused even with the token.
    let foreign = post(Some(&server.token))
        .header("host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), 403);
    let ok = post(Some(&server.token)).send().await.unwrap();
    assert_eq!(ok.status(), 200);
    let body = ok.text().await.unwrap();
    assert!(
        body.contains("\"serverInfo\"") && body.contains("nifelheim"),
        "{body}"
    );
}

#[tokio::test]
async fn rotate_token_voids_the_old_token_for_the_next_server() {
    let env = Env::new().await;
    let first = Server::start(&env, 0, &["--rest", "--bind", "127.0.0.1:0"]);
    let old = first.token.clone();
    let file = env.data().join("gateway.token");

    // The running server keeps the token it read at start; rotation needs no lock.
    let (code, doc, err) = env.run(&["serve", "--rotate-token"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["rotated"], true);
    assert!(
        err.contains("warning") && err.contains("only after a restart"),
        "{err}"
    );
    assert_eq!(doc["token_file"], "gateway.token");
    let new = Token::read(&file).unwrap().secret().to_owned();
    assert_ne!(new, old);
    assert!(!doc.to_string().contains(&new) && !doc.to_string().contains(&old));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(first.terminate(), 0);

    let second = Server::start(&env, 0, &["--rest", "--bind", "127.0.0.1:0"]);
    assert_eq!(second.token, new);
    let c = reqwest::Client::new();
    let url = format!("{}/v1/models", second.url);
    let denied = c.get(&url).bearer_auth(&old).send().await.unwrap();
    assert_eq!(denied.status(), 401);
    let ok = c.get(&url).bearer_auth(&new).send().await.unwrap();
    assert_eq!(ok.status(), 200);
}

#[tokio::test]
async fn rotate_token_stands_alone_and_creates_a_missing_file() {
    let env = Env::new().await;
    for conflicting in ["--rest", "--mcp-stdio"] {
        let out = env
            .command()
            .args(["serve", "--rotate-token", conflicting])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{conflicting}");
    }
    assert!(!env.data().join("gateway.token").exists());
    let (code, _, err) = env.run(&["serve", "--rotate-token"]);
    assert_eq!(code, 0, "{err}");
    assert!(Token::read(&env.data().join("gateway.token")).is_ok());
}

#[tokio::test]
async fn rate_limit_zero_warns_at_start() {
    let env = Env::new().await;
    let mut c = env.command();
    let mut child = c
        .args([
            "serve",
            "--engine",
            "mock",
            "--rest",
            "--bind",
            "127.0.0.1:0",
        ])
        .args(["--rate-limit", "0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let mut seen = String::new();
    while let Some(Ok(line)) = lines.next() {
        seen.push_str(&line);
        seen.push('\n');
        if line.contains("listening on") {
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        seen.contains("--rate-limit 0 switches the rate limit off"),
        "{seen}"
    );
    assert!(seen.contains("token file gateway.token"), "{seen}");
}

#[tokio::test]
async fn the_rate_limit_covers_rest_and_mcp_over_http_but_not_health() {
    let env = Env::new().await;
    let server = Server::start(
        &env,
        0,
        &[
            "--rest",
            "--mcp-http",
            "--bind",
            "127.0.0.1:0",
            "--rate-limit",
            "1",
            "--rate-burst",
            "3",
        ],
    );
    let c = reqwest::Client::new();
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}});
    let mcp = || {
        c.post(format!("{}/mcp", server.url))
            .header("accept", "application/json, text/event-stream")
            .bearer_auth(&server.token)
            .json(&init)
    };
    // The bucket is shared: two MCP calls and one REST call use the burst up ...
    assert_eq!(mcp().send().await.unwrap().status(), 200);
    assert_eq!(mcp().send().await.unwrap().status(), 200);
    let rest = || {
        c.get(format!("{}/v1/models", server.url))
            .bearer_auth(&server.token)
    };
    assert_eq!(rest().send().await.unwrap().status(), 200);
    // ... and both transports are refused afterwards, in the ADR 0014 shape.
    for resp in [mcp().send().await.unwrap(), rest().send().await.unwrap()] {
        assert_eq!(resp.status(), 429);
        assert!(resp.headers().contains_key("retry-after"));
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["schema_version"], "v1");
        assert_eq!(body["error"]["class"], "ResourceExhausted");
        assert_eq!(body["error"]["code"], "rate_limited");
    }
    let health = c
        .get(format!("{}/v1/health", server.url))
        .bearer_auth(&server.token)
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), 200);
}

#[tokio::test]
async fn speak_goes_through_the_running_gateway_with_the_same_rights_checks() {
    let env = Env::new().await;
    // Setup through the core, then the service holds the data directory.
    let core = env.inner.core(Duration::ZERO).await;
    let blocked = api_common::voice(&core, env.inner.dir.path(), "gesperrt", false).await;
    drop(core);
    let server = Server::start(&env, 0, &["--rest", "--bind", "127.0.0.1:0"]);
    let out = env.path("gw.wav");
    let (code, doc, err) = env.run(&[
        "speak",
        "Hallo Welt.\n\nNoch ein Absatz.",
        "--model",
        "mock-tts",
        "--out",
        &out,
    ]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        (doc["ok"].clone(), doc["engine"].clone()),
        (true.into(), "gateway".into())
    );
    // The mock produces 60 ms per character: 11 + 16.
    assert_eq!(doc["audio_ms"], 27 * 60);
    assert_eq!(doc["segments"], 2);
    let wav = nifelheim_audio::decode_wav(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(wav.frames() * 1000 / u64::from(wav.sample_rate), 27 * 60);
    // The job is the gateway's: the same id is in its list and in the CLI list.
    let job = doc["job_id"].as_str().unwrap();
    let (_, rest) = server
        .call(Method::GET, &format!("/v1/jobs/{job}"), None)
        .await;
    assert_eq!(rest["job"]["state"], "completed");
    let (code, list, err) = env.run(&["jobs", "list"]);
    assert_eq!(code, 0, "{err}");
    assert!(list.as_array().unwrap().iter().any(|j| j["job_id"] == job));

    // The rights path of `generate_speech`: a voice without consent is refused, no file is written.
    let refused = env.path("refused.wav");
    let (code, doc, _) = env.run(&[
        "speak",
        "x",
        "--model",
        "mock-tts",
        "--voice",
        &blocked.to_string(),
        "--out",
        &refused,
    ]);
    assert_eq!(code, 3, "{doc}");
    assert!(!Path::new(&refused).exists());
    // Only WAV and no local-run flags through the gateway.
    for extra in [vec!["--out", "x.mp3"], vec!["--out", "x.wav", "--stats"]] {
        let target = env.path(extra[1]);
        let mut args = vec!["speak", "x", "--model", "mock-tts", "--out", &target];
        args.extend(&extra[2..]);
        let (code, ..) = env.run(&args);
        assert_eq!(code, 3, "{extra:?}");
    }
    assert_eq!(server.terminate(), 0);
}
