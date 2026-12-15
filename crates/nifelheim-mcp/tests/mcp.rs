//! The MCP server driven as a client would: line-delimited JSON-RPC over an in-memory duplex.
//! Tool results are compared with the shared service, so REST, CLI and MCP cannot drift apart.

#[path = "../../nifelheim-api/tests/common/mod.rs"]
mod common;

use std::time::Duration;

use common::{BAD_BOOK, BOOK, Env, WavEngine, book, tree_digest, voice};
use nifelheim_api::{Service, ServiceOptions};
use nifelheim_core::Core;
use nifelheim_mcp::{NifelheimMcp, TOOLS, rmcp::ServiceExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};

struct Client {
    env: Env,
    core: Core<WavEngine>,
    service: Service<WavEngine>,
    reader: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
    next: u64,
    /// Notifications (messages without an id) seen while waiting for a response.
    notes: Vec<Value>,
}

impl Client {
    async fn start() -> Self {
        let env = Env::new().await;
        let core = env.core(Duration::ZERO).await;
        let service = Service::new(core.clone(), ServiceOptions::default()).unwrap();
        let (server_io, client_io) = tokio::io::duplex(1 << 20);
        let handler = NifelheimMcp::new(service.clone());
        tokio::spawn(async move {
            let running = handler.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        });
        let (r, w) = tokio::io::split(client_io);
        let mut c = Self {
            env,
            core,
            service,
            reader: BufReader::new(r),
            writer: w,
            next: 0,
            notes: Vec::new(),
        };
        let init = c
            .request(
                "initialize",
                json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}),
            )
            .await;
        assert_eq!(init["result"]["serverInfo"]["name"], "nifelheim", "{init}");
        assert!(init["result"]["capabilities"]["tools"].is_object());
        c.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        c
    }

    async fn send(&mut self, v: &Value) {
        self.writer
            .write_all(format!("{v}\n").as_bytes())
            .await
            .unwrap();
        self.writer.flush().await.unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        loop {
            let mut line = String::new();
            let n = tokio::time::timeout(Duration::from_secs(20), self.reader.read_line(&mut line))
                .await
                .expect("timeout")
                .unwrap();
            assert!(n > 0, "server closed");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id {
                return v;
            }
            if v.get("id").is_none() {
                self.notes.push(v);
            }
        }
    }

    /// The `tools/call` result (`isError`, `structuredContent`), or the protocol error.
    async fn call(&mut self, tool: &str, args: Value) -> Value {
        let r = self
            .request("tools/call", json!({"name": tool, "arguments": args}))
            .await;
        r.get("result")
            .cloned()
            .unwrap_or_else(|| r["error"].clone())
    }
}

fn structured(result: &Value) -> &Value {
    assert_ne!(result["isError"], true, "{result}");
    &result["structuredContent"]
}

fn tool_read_only(tools: &[Value], name: &str) -> Option<bool> {
    tools.iter().find(|t| t["name"] == name)?["annotations"]["readOnlyHint"].as_bool()
}

fn error_of(result: &Value) -> (&str, &str) {
    assert_eq!(result["isError"], true, "{result}");
    let e = &result["structuredContent"]["error"];
    (e["class"].as_str().unwrap(), e["code"].as_str().unwrap())
}

#[tokio::test]
async fn lists_exactly_the_sixteen_typed_tools() {
    let mut c = Client::start().await;
    let list = c.request("tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    let mut want = TOOLS.to_vec();
    want.sort_unstable();
    assert_eq!(names, want);
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object", "{t}");
        assert!(t["description"].as_str().unwrap().len() > 20, "{t}");
        assert_eq!(
            t["outputSchema"]["type"], "object",
            "{} has a typed output",
            t["name"]
        );
    }
    assert_eq!(names.len(), 16);
    assert_eq!(tool_read_only(tools, "get_job_assets"), Some(true));
    // The lock tools: reading is marked, lifting and setting are separate tools of their own,
    // and no tool can release, nor lift the lock on the side.
    let tool = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap();
    assert_eq!(tool("get_locks")["annotations"]["readOnlyHint"], true);
    for n in ["unlock_approved", "relock_approved"] {
        assert_ne!(tool(n)["annotations"]["readOnlyHint"], true, "{n}");
    }
    let required = |n: &str| -> Vec<String> {
        tool(n)["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    };
    assert!(required("unlock_approved").contains(&"scope".to_owned()));
    assert!(required("unlock_approved").contains(&"reason".to_owned()));
    assert!(required("relock_approved").contains(&"scope".to_owned()));
    assert!(
        names
            .iter()
            .all(|n| !n.contains("approve_") || n.ends_with("_approved"))
    );
    assert!(!names.contains(&"approve") && !names.contains(&"approve_audiobook"));
    for t in tools {
        let props = t["inputSchema"]["properties"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        for bad in ["unlock", "override", "replace_approved", "force"] {
            assert!(!props.contains_key(bad), "{} has {bad}", t["name"]);
        }
    }
    let speech = tools
        .iter()
        .find(|t| t["name"] == "generate_speech")
        .unwrap();
    let required = speech["inputSchema"]["required"].as_array().unwrap();
    assert!(required.iter().any(|r| r == "model") && required.iter().any(|r| r == "input"));
    assert_eq!(speech["inputSchema"]["additionalProperties"], false);
    // A built-in speaker is a field of its own next to `voice` (ADR 0020); the allowed values
    // are not in the schema but in `fixed_voices` of `list_models`.
    let properties = speech["inputSchema"]["properties"].as_object().unwrap();
    assert!(properties.contains_key("voice") && properties.contains_key("fixed_voice"));
    assert!(properties["fixed_voice"].get("enum").is_none());
}

#[tokio::test]
async fn validate_onml_and_plan_audiobook_match_the_service() {
    let mut c = Client::start().await;
    for onml in [BOOK, BAD_BOOK] {
        let got = c.call("validate_onml", json!({"onml": onml})).await;
        let want = serde_json::to_value(
            c.service
                .validate_onml(serde_json::from_value(json!({"onml": onml})).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(structured(&got), &want);
        // The content block carries the same JSON for clients without structured output.
        assert_eq!(
            serde_json::from_str::<Value>(got["content"][0]["text"].as_str().unwrap()).unwrap(),
            want
        );
    }
    assert_eq!(
        structured(&c.call("validate_onml", json!({"onml": BOOK})).await)["valid"],
        true
    );
    assert_eq!(
        structured(&c.call("validate_onml", json!({"onml": BAD_BOOK})).await)["valid"],
        false
    );

    let (_, casting) = book(&c.core, c.env.dir.path(), true).await;
    let args = json!({"onml": BOOK, "casting": casting});
    let got = c.call("plan_audiobook", args.clone()).await;
    let want = serde_json::to_value(
        c.service
            .plan_audiobook(serde_json::from_value(args).unwrap())
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(structured(&got), &want);
    assert_eq!(want["ready"], true);
    assert!(
        !got.to_string().contains("dritte Satz"),
        "no manuscript text"
    );

    let (_, locked) = book(&c.core, c.env.dir.path(), false).await;
    let blocked = c
        .call("plan_audiobook", json!({"onml": BOOK, "casting": locked}))
        .await;
    assert_eq!(
        structured(&blocked)["ready"],
        false,
        "findings are a result, not an error"
    );
}

#[tokio::test]
async fn production_status_matches_the_service_and_carries_no_text() {
    let mut c = Client::start().await;
    let (project, _) = book(&c.core, c.env.dir.path(), true).await;
    let args = json!({"project_id": project.to_string(), "onml": BOOK});
    let got = c.call("get_production_status", args.clone()).await;
    let want = serde_json::to_value(
        c.service
            .production_status(serde_json::from_value(args).unwrap())
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(structured(&got), &want);
    assert_eq!(want["export_ready"], false);
    assert_eq!(want["status"]["work"]["rendered_pct"], 0.0);
    assert_eq!(want["status"]["parts"].as_array().unwrap().len(), 3);
    assert!(
        !got.to_string().contains("dritte Satz"),
        "no manuscript text"
    );
    // The tool only reads: no argument asks for a download or a change.
    let bad = c
        .call(
            "get_production_status",
            json!({"project_id": "nope", "onml": BOOK}),
        )
        .await;
    assert_eq!(bad["isError"], true);
}

#[tokio::test]
async fn generate_speech_returns_ids_and_a_relative_path_never_audio() {
    let mut c = Client::start().await;
    let got = c
        .call(
            "generate_speech",
            json!({"model": "mock-tts", "input": "Hallo Welt."}),
        )
        .await;
    let out = structured(&got);
    let id = out["job"]["job_id"].as_str().unwrap();
    assert_eq!(out["job"]["state"], "completed");
    assert_eq!(out["audio_ms"], 11 * 60);
    let path = out["assets"][0]["path"].as_str().unwrap();
    assert!(!path.starts_with('/') && !path.contains(".."), "{path}");
    assert!(!got.to_string().contains("RIFF"), "no audio bytes");
    assert!(got.to_string().len() < 4000);

    // The id is the core's and the CLI's: same id, same state.
    let status = c.call("get_job_status", json!({"job_id": id})).await;
    assert_eq!(structured(&status)["job"]["job_id"], id);
    assert_eq!(structured(&status)["job"]["state"], "completed");
    // The assets of the job: the same files `generate_speech` named, ordered, no audio.
    let assets = c.call("get_job_assets", json!({"job_id": id})).await;
    let listed = structured(&assets);
    assert_eq!(listed["job"]["job_id"], id);
    assert_eq!(listed["assets"], out["assets"]);
    assert!(!assets.to_string().contains("RIFF"), "no audio bytes");
    let none = c.call("get_job_assets", json!({"job_id": "nope"})).await;
    assert_eq!(error_of(&none), ("InvalidInput", "invalid_input"));
    let core_job = c.core.job(id.parse().unwrap()).await.unwrap();
    assert_eq!(core_job.id.to_string(), id);
    let list = c.core.jobs(None).await.unwrap();
    assert_eq!(list.len(), 1);
}

#[tokio::test]
async fn rights_and_errors_are_classified_like_rest() {
    let mut c = Client::start().await;
    let locked = voice(&c.core, c.env.dir.path(), "locked", false).await;
    let r = c
        .call(
            "generate_speech",
            json!({"model": "mock-tts", "input": "x", "voice": locked.to_string()}),
        )
        .await;
    assert_eq!(error_of(&r), ("InvalidInput", "voice_blocked_no_consent"));
    assert!(
        c.core.jobs(None).await.unwrap().is_empty(),
        "no job for a locked voice"
    );

    let r = c
        .call(
            "generate_speech",
            json!({"model": "mock-tts", "input": "x", "response_format": "mp3"}),
        )
        .await;
    assert_eq!(
        error_of(&r),
        ("UnsupportedCapability", "unsupported_format")
    );
    // The mock model has no built-in speakers: refused before any job exists.
    let r = c
        .call(
            "generate_speech",
            json!({"model": "mock-tts", "input": "x", "fixed_voice": "serena"}),
        )
        .await;
    assert_eq!(
        error_of(&r),
        ("UnsupportedCapability", "unsupported_capability")
    );
    let r = c.call("get_job_status", json!({"job_id": "nope"})).await;
    assert_eq!(error_of(&r).0, "InvalidInput");
    let r = c.call("transcribe_audio", json!({"path": "a.wav"})).await;
    assert_eq!(
        error_of(&r),
        ("UnsupportedCapability", "asr_not_configured")
    );

    // A consented voice passes, which is the only difference to the first call.
    let ready = voice(&c.core, c.env.dir.path(), "ready", true).await;
    let r = c
        .call(
            "generate_speech",
            json!({"model": "mock-tts", "input": "x", "voice": ready.to_string()}),
        )
        .await;
    assert_eq!(structured(&r)["job"]["state"], "completed");

    let voices = c.call("list_voices", json!({})).await;
    let list = structured(&voices)["voices"].as_array().unwrap().clone();
    assert_eq!(
        list.iter()
            .filter(|v| v["production_ready"] == true)
            .count(),
        1
    );
    let models = c.call("list_models", json!({})).await;
    assert_eq!(structured(&models)["models"][0]["id"], "mock-tts");
}

#[tokio::test]
async fn invalid_parameters_and_traversal_are_refused_tool_calls() {
    let mut c = Client::start().await;
    for (tool, args) in [
        ("generate_speech", json!({"model": "mock-tts"})),
        (
            "generate_speech",
            json!({"model": "mock-tts", "input": "x", "loud": true}),
        ),
        ("validate_onml", json!({"onml": 3})),
        ("get_job_status", json!({})),
        ("get_job_assets", json!({})),
        ("get_job_assets", json!({"job_id": "x", "all": true})),
    ] {
        // rmcp reports unusable arguments as a failed tool call with the serde message.
        let r = c.call(tool, args.clone()).await;
        assert_eq!(r["isError"], true, "{tool} {args}: {r}");
        assert!(
            r["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("deserialize"),
            "{r}"
        );
        assert!(c.core.jobs(None).await.unwrap().is_empty());
    }
    let r = c
        .request(
            "tools/call",
            json!({"name": "format_disk", "arguments": {}}),
        )
        .await;
    assert!(r.get("error").is_some(), "{r}");

    let outside = c.env.outside();
    std::fs::write(outside.join("secret.onml"), "<book/>").unwrap();
    std::fs::write(outside.join("secret.wav"), common::tone_wav_bytes(1)).unwrap();
    let abs = outside.join("secret.onml").to_string_lossy().into_owned();
    let before = tree_digest(c.env.dir.path());
    for (tool, args) in [
        ("validate_onml", json!({"path": "../outside/secret.onml"})),
        ("validate_onml", json!({"path": abs})),
        (
            "check_audio_quality",
            json!({"path": "../outside/secret.wav"}),
        ),
        (
            "analyze_manuscript",
            json!({"path": "../outside/secret.md"}),
        ),
        (
            "render_video",
            json!({"dir": "..", "track": "de", "model": "mock-tts"}),
        ),
    ] {
        let r = c.call(tool, args.clone()).await;
        assert_eq!(
            error_of(&r),
            ("InvalidInput", "invalid_path"),
            "{tool} {args}"
        );
        assert!(
            !r.to_string().contains("secret") && !r.to_string().contains("outside"),
            "{r}"
        );
    }
    assert_eq!(before, tree_digest(c.env.dir.path()));
}

#[tokio::test]
async fn render_audiobook_runs_in_the_call_and_blocks_on_findings_like_rest() {
    let mut c = Client::start().await;
    let (project, _) = book(&c.core, c.env.dir.path(), true).await;
    let args = json!({"project_id": project.to_string(), "onml": BOOK, "quality_check": true});
    let got = c.call("render_audiobook", args.clone()).await;
    let out = structured(&got);
    assert_eq!(out["ok"], true, "{got}");
    assert_eq!(out["report"]["rendered"].as_array().unwrap().len(), 3);
    assert!(
        !got.to_string().contains("dritte Satz"),
        "no manuscript text"
    );
    assert!(!got.to_string().contains("RIFF"), "no audio bytes");

    // A second run reuses every part (resumable), as over REST.
    let again = c.call("render_audiobook", args).await;
    assert_eq!(
        structured(&again)["report"]["rendered"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Locked voices block the render with findings (a result, not an error).
    let (blocked, _) = book(&c.core, c.env.dir.path(), false).await;
    let got = c
        .call(
            "render_audiobook",
            json!({"project_id": blocked.to_string(), "onml": BOOK}),
        )
        .await;
    let out = structured(&got);
    assert_eq!(
        (out["ok"].clone(), out["report"].clone()),
        (json!(false), Value::Null)
    );
    assert!(!out["plan"]["findings"].as_array().unwrap().is_empty());

    for args in [
        json!({"project_id": "nope", "onml": BOOK}),
        json!({"project_id": project.to_string(), "onml": BOOK, "max_attempts": 0}),
    ] {
        let r = c.call("render_audiobook", args.clone()).await;
        assert_eq!(error_of(&r).0, "InvalidInput", "{args}: {r}");
    }
}

#[tokio::test]
async fn check_audio_quality_matches_the_service_and_render_video_refuses_a_missing_dir() {
    let mut c = Client::start().await;
    std::fs::write(c.env.data.join("tone.wav"), common::tone_wav_bytes(2)).unwrap();
    std::fs::write(c.env.data.join("noise.wav"), b"RIFF not really").unwrap();
    let got = c
        .call("check_audio_quality", json!({"path": "tone.wav"}))
        .await;
    let want = serde_json::to_value(
        c.service
            .check_audio_quality(serde_json::from_value(json!({"path": "tone.wav"})).unwrap())
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(structured(&got), &want);
    assert_eq!(want["metrics"]["duration_ms"], 2000);
    let r = c
        .call("check_audio_quality", json!({"path": "noise.wav"}))
        .await;
    assert_eq!(error_of(&r), ("InvalidInput", "audio_invalid"));

    // A missing project directory is refused like over REST.
    let r = c
        .call(
            "render_video",
            json!({"dir": "nothing", "track": "de", "model": "mock-tts"}),
        )
        .await;
    assert_eq!(error_of(&r), ("InvalidInput", "invalid_path"));
}

#[tokio::test]
async fn render_video_renders_a_project_directory_like_the_service() {
    let mut c = Client::start().await;
    let dir = c.env.data.join("video");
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
    let got = c
        .call(
            "render_video",
            json!({"dir": "video", "track": "de", "model": "mock-tts"}),
        )
        .await;
    let out = structured(&got);
    assert_eq!(
        out["report"]["render"]["rendered"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{got}"
    );
    assert_eq!(out["schema_version"], "v1");
    assert!(dir.join("video.json").is_file());
    assert!(!got.to_string().contains("RIFF"), "no audio bytes");

    let r = c
        .call(
            "render_video",
            json!({"dir": "video", "track": "de", "model": "nope"}),
        )
        .await;
    assert_eq!(error_of(&r), ("InvalidInput", "not_found"));
}

#[tokio::test]
async fn generate_speech_sends_progress_notifications_only_with_a_token() {
    let mut c = Client::start().await;
    let input = "Erster Satz.\n\nZweiter Satz.\n\nDritter Satz.";

    // Without a progress token nothing is sent.
    let got = c
        .call(
            "generate_speech",
            json!({"model": "mock-tts", "input": input}),
        )
        .await;
    assert_eq!(structured(&got)["job"]["state"], "completed");
    assert!(c.notes.is_empty(), "{:?}", c.notes);

    let r = c
        .request(
            "tools/call",
            json!({
                "name": "generate_speech",
                "arguments": {"model": "mock-tts", "input": input},
                "_meta": {"progressToken": "p1"}
            }),
        )
        .await;
    assert_eq!(structured(&r["result"])["job"]["state"], "completed");
    let progress: Vec<&Value> = c
        .notes
        .iter()
        .filter(|n| n["method"] == "notifications/progress")
        .collect();
    assert!(!progress.is_empty(), "{:?}", c.notes);
    let mut last = -1.0;
    for n in &progress {
        let p = &n["params"];
        assert_eq!(p["progressToken"], "p1");
        assert_eq!(p["total"], 3.0);
        let now = p["progress"].as_f64().unwrap();
        assert!(now > last, "progress rises: {last} then {now}");
        last = now;
    }
    assert_eq!(last, 3.0, "the last notification reports all segments");
    assert!(!r.to_string().contains("RIFF"));
}

#[tokio::test]
async fn approved_parts_are_locked_for_an_agent_and_the_error_says_how_to_go_on() {
    use nifelheim_core::Actor;
    let mut c = Client::start().await;
    let (project, _) = book(&c.core, c.env.dir.path(), true).await;
    let id = project.to_string();
    let got = c
        .call(
            "render_audiobook",
            json!({"project_id": id, "onml": BOOK, "quality_check": true}),
        )
        .await;
    assert_eq!(structured(&got)["ok"], true, "{got}");
    for s in ["s1", "s2", "s3"] {
        c.core
            .audiobook_approve(project, s, 1, &Actor::human("tester"))
            .await
            .unwrap();
    }
    let got = c
        .call("get_locks", json!({"project_id": id, "onml": BOOK}))
        .await;
    let out = structured(&got);
    assert_eq!(
        (out["work"].clone(), out["locked"].clone()),
        (json!("locked"), json!(3))
    );
    assert!(!got.to_string().contains("Satz"));

    // The bypass of the render request fails with the structured error and its hint.
    let changed = BOOK.replace(
        "Der dritte Satz kommt nun.",
        "Der dritte Satz wurde korrigiert.",
    );
    let got = c
        .call(
            "render_audiobook",
            json!({"project_id": id, "onml": changed, "allow_replace": ["s3"]}),
        )
        .await;
    assert_eq!(error_of(&got), ("InvalidInput", "approved_locked"));
    let e = &got["structuredContent"]["error"];
    assert_eq!(
        (e["parts"].clone(), e["count"].clone(), e["hint"].clone()),
        (json!(["s3"]), json!(1), json!("unlock_approved"))
    );
    assert!(!got.to_string().contains("Satz"));

    // The step of its own: a reason is required, and so is a scope.
    let got = c
        .call(
            "unlock_approved",
            json!({"project_id": id, "onml": BOOK, "scope": "chapter:c2", "reason": ""}),
        )
        .await;
    assert_eq!(error_of(&got).0, "InvalidInput");
    let got = c
        .call(
            "unlock_approved",
            json!({"project_id": id, "onml": BOOK, "reason": "x"}),
        )
        .await;
    assert_eq!(got["isError"], true, "{got}");
    assert!(got.to_string().contains("scope"), "{got}");
    let got = c
        .call(
            "unlock_approved",
            json!({"project_id": id, "onml": BOOK, "scope": "chapter:c2", "reason": "corrected sentence"}),
        )
        .await;
    let out = structured(&got);
    assert_eq!(out["unlocked"], json!(["s3"]));
    assert!(out["snapshot"].is_string());
    let got = c
        .call(
            "render_audiobook",
            json!({"project_id": id, "onml": changed, "allow_replace": ["s3"], "quality_check": true}),
        )
        .await;
    assert_eq!(
        structured(&got)["report"]["rendered"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{got}"
    );
    // The part changed meanwhile; relocking reports it, and the other chapter stays locked.
    let got = c
        .call(
            "relock_approved",
            json!({"project_id": id, "onml": changed, "scope": "chapter:c2"}),
        )
        .await;
    assert_eq!(structured(&got)["changed"], json!(["s3"]));
    // The client name of the handshake is in the protocol, not anything from the arguments.
    let audit = c.core.production_audit(project).await.unwrap();
    assert!(
        audit.iter().all(|e| e.actor == "agent:mcp:test"),
        "{audit:?}"
    );
    assert!(
        audit
            .iter()
            .any(|e| e.reason.as_deref() == Some("corrected sentence"))
    );
}

/// ADR 0021: `generate_speech` makes a job of its own and cannot reach an approved part; the
/// lock and the protocol stay as they were, and the tool has no argument that names a part.
#[tokio::test]
async fn generate_speech_in_the_project_of_a_book_leaves_approved_parts_untouched() {
    use nifelheim_core::Actor;
    let mut c = Client::start().await;
    let (project, _) = book(&c.core, c.env.dir.path(), true).await;
    let id = project.to_string();
    let got = c
        .call(
            "render_audiobook",
            json!({"project_id": id, "onml": BOOK, "quality_check": true}),
        )
        .await;
    assert_eq!(structured(&got)["ok"], true, "{got}");
    for s in ["s1", "s2", "s3"] {
        c.core
            .audiobook_approve(project, s, 1, &Actor::human("tester"))
            .await
            .unwrap();
    }
    let root = c.core.open_project(project).await.unwrap().root;
    let before = tree_digest(&root.join("audiobook"));
    let audit = c.core.production_audit(project).await.unwrap().len();
    let locks = c
        .call("get_locks", json!({"project_id": id, "onml": BOOK}))
        .await;

    let got = c
        .call(
            "generate_speech",
            json!({"model": "mock-tts", "input": "Der dritte Satz kommt nun.", "project_id": id}),
        )
        .await;
    assert_eq!(structured(&got)["job"]["state"], "completed", "{got}");
    let got = c
        .call(
            "generate_speech",
            json!({"model": "mock-tts", "input": "x", "project_id": id, "segment": "s3"}),
        )
        .await;
    assert_eq!(got["isError"], true, "{got}");

    let after = c
        .call("get_locks", json!({"project_id": id, "onml": BOOK}))
        .await;
    assert_eq!(structured(&after), structured(&locks));
    assert_eq!(structured(&after)["locked"], 3);
    assert_eq!(tree_digest(&root.join("audiobook")), before);
    assert_eq!(c.core.production_audit(project).await.unwrap().len(), audit);
}

/// The progress notifications of a tool call with `progressToken` `token`.
fn progress_of<'a>(c: &'a Client, token: &str) -> Vec<&'a Value> {
    c.notes
        .iter()
        .filter(|n| n["method"] == "notifications/progress")
        .map(|n| &n["params"])
        .inspect(|p| assert_eq!(p["progressToken"], token))
        .collect()
}

fn assert_rising(progress: &[&Value]) -> f64 {
    let mut last = -1.0;
    for p in progress {
        let now = p["progress"].as_f64().unwrap();
        assert!(now > last, "progress rises: {last} then {now}");
        last = now;
    }
    last
}

#[tokio::test]
async fn render_audiobook_sends_progress_notifications_only_with_a_token() {
    let mut c = Client::start().await;
    let (project, _) = book(&c.core, c.env.dir.path(), true).await;
    let args = json!({"project_id": project.to_string(), "onml": BOOK, "quality_check": true});

    let r = c
        .request(
            "tools/call",
            json!({
                "name": "render_audiobook",
                "arguments": args,
                "_meta": {"progressToken": "r1"}
            }),
        )
        .await;
    assert_eq!(structured(&r["result"])["ok"], true, "{r}");
    let progress = progress_of(&c, "r1");
    assert!(!progress.is_empty(), "{:?}", c.notes);
    assert_eq!(assert_rising(&progress), 3.0, "all three parts reported");
    assert!(progress.iter().all(|p| p["total"] == 3.0));
    assert!(!r.to_string().contains("dritte Satz"), "no manuscript text");
    assert!(
        !c.notes.iter().any(|n| n.to_string().contains("Satz")),
        "no text in notifications"
    );

    // Without a token (a second, reusing run) nothing more is sent.
    let before = c.notes.len();
    let again = c.call("render_audiobook", args).await;
    assert_eq!(structured(&again)["ok"], true, "{again}");
    assert_eq!(c.notes.len(), before, "{:?}", c.notes);
}

#[tokio::test]
async fn render_video_sends_progress_notifications_only_with_a_token() {
    let mut c = Client::start().await;
    let dir = c.env.data.join("video");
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
    let r = c
        .request(
            "tools/call",
            json!({
                "name": "render_video",
                "arguments": {"dir": "video", "track": "de", "model": "mock-tts"},
                "_meta": {"progressToken": "v1"}
            }),
        )
        .await;
    assert_eq!(
        structured(&r["result"])["report"]["render"]["rendered"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{r}"
    );
    let progress = progress_of(&c, "v1");
    assert_eq!(assert_rising(&progress), 2.0, "{:?}", c.notes);
    assert!(progress.iter().all(|p| p.get("total").is_none()));

    // A failing call sends nothing and still answers with the error.
    let before = c.notes.len();
    let r = c
        .request(
            "tools/call",
            json!({
                "name": "render_video",
                "arguments": {"dir": "video", "track": "de", "model": "nope"},
                "_meta": {"progressToken": "v2"}
            }),
        )
        .await;
    assert_eq!(error_of(&r["result"]), ("InvalidInput", "not_found"));
    assert_eq!(c.notes.len(), before);
}
