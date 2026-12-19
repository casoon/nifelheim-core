//! `nifelheim voices design` end to end with the mock engine and a local model entry.
//! Only synthetic text and audio; no download, no real model.

use std::{path::PathBuf, process::Command};

use nifelheim_domain::{Capability, ModelVariant, SafePath};
use nifelheim_models::{
    CommercialStatus, License, Manifest, ManifestFile, RuntimeRequirement, sha256_file,
};
use serde_json::Value;

const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const WEIGHTS: &[u8] = b"mock model weights";
/// About 8 s with the mock (60 ms per character): long enough for a reference clip.
const SAMPLE: &str = "Dies ist ein synthetischer Beispielsatz fuer die Probe einer entworfenen Stimme, \
                      lang genug fuer ein Referenzstueck.";

struct Env {
    _dir: tempfile::TempDir,
    data: PathBuf,
    manifests: PathBuf,
}

impl Env {
    async fn new(capabilities: Vec<Capability>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let manifests = dir.path().join("manifests");
        std::fs::create_dir_all(&manifests).unwrap();
        nifelheim_core::terms::accept(
            &data,
            &nifelheim_core::Actor::human("test"),
            nifelheim_core::terms::TermsLang::De,
        )
        .unwrap();
        let model_dir = data.join("models/mock--tts").join(REVISION);
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("weights.bin"), WEIGHTS).unwrap();
        let m = Manifest {
            schema_version: 1,
            id: "mock-design".into(),
            variant: ModelVariant::Base,
            quantization: "8bit".into(),
            display_name: "Mock".into(),
            source_repo: "mock/tts".into(),
            revision: REVISION.into(),
            files: vec![ManifestFile {
                path: SafePath::new("weights.bin").unwrap(),
                size_bytes: Some(WEIGHTS.len() as u64),
                sha256: Some(sha256_file(&model_dir.join("weights.bin")).await.unwrap()),
            }],
            size_bytes: Some(WEIGHTS.len() as u64),
            license: License {
                spdx: "Apache-2.0".into(),
                notice: String::new(),
            },
            commercial_status: CommercialStatus::Allowed,
            languages: vec!["en".into()],
            capabilities,
            peak_ram_mb: 100,
            runtime: RuntimeRequirement {
                name: "mock".into(),
                tested_version: "1".into(),
            },
            min_macos: None,
            fixed_voices: Vec::new(),
            components: Vec::new(),
            remote: None,
        };
        std::fs::write(manifests.join("mock.json"), m.to_json().unwrap()).unwrap();
        Self {
            _dir: dir,
            data,
            manifests,
        }
    }

    fn run(&self, args: &[&str]) -> (i32, Value, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_nifelheim"))
            .arg("--json")
            .arg("--data-dir")
            .arg(&self.data)
            .env("NIFELHEIM_MANIFEST_DIR", &self.manifests)
            .env_remove("NIFELHEIM_MOCK_DELAY_MS")
            .env_remove("NIFELHEIM_MOCK_AUDIO")
            .args(args)
            .output()
            .unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        let first = stdout
            .lines()
            .next()
            .or_else(|| stderr.lines().next())
            .unwrap_or("null");
        (
            out.status.code().unwrap(),
            serde_json::from_str(first).unwrap_or(Value::Null),
            stderr,
        )
    }
}

fn create(env: &Env, consent: bool) -> String {
    let mut args = vec![
        "voices",
        "design",
        "create",
        "--name",
        "Erzaehler",
        "--description",
        "tiefe, ruhige Stimme",
        "--preset",
        "erzaehlung",
        "--style",
        "pace=slow",
    ];
    if consent {
        args.extend([
            "--subject",
            "Synthetic test voice",
            "--origin",
            "described in a test",
            "--authorization",
            "own test material",
        ]);
    }
    let (code, doc, err) = env.run(&args);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["voice"]["kind"], "design");
    assert_eq!(doc["voice"]["design"]["preset"], "erzaehlung");
    assert_eq!(doc["voice"]["design"]["style"]["pace"], "slow");
    assert_eq!(
        doc["voice"]["design"]["variants"],
        serde_json::json!([null, null, null])
    );
    doc["voice"]["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn three_variants_choice_and_save_as_clone_profile() {
    let env = Env::new(vec![Capability::Tts, Capability::VoiceDesign]).await;
    let id = create(&env, true);

    let (code, doc, err) = env.run(&[
        "voices",
        "design",
        "generate",
        &id,
        "--model",
        "mock-design",
        "--text",
        SAMPLE,
        "--engine",
        "mock",
    ]);
    assert_eq!(code, 0, "{err}");
    let variants = doc["voice"]["design"]["variants"].as_array().unwrap();
    assert_eq!(variants.len(), 3);
    assert!(variants.iter().all(|v| v.is_string()));
    assert_eq!(doc["voice"]["references"].as_array().unwrap().len(), 3);
    assert!(!err.contains("synthetischer"), "text must not be echoed");

    // Choosing needs a slot of 1 to 3; saving needs a choice.
    let (code, _, _) = env.run(&["voices", "design", "choose", &id, "0"]);
    assert_eq!(code, 3);
    let (code, _, _) = env.run(&["voices", "design", "choose", &id, "4"]);
    assert_eq!(code, 3);
    let (code, _, _) = env.run(&["voices", "design", "save", &id, "--name", "Fix"]);
    assert_eq!(code, 3);
    let (code, doc, err) = env.run(&["voices", "design", "choose", &id, "3"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["voice"]["design"]["chosen"], 3);

    let (code, doc, err) = env.run(&["voices", "design", "save", &id, "--name", "Erzaehler fix"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["voice"]["kind"], "clone");
    assert_eq!(doc["voice"]["references"].as_array().unwrap().len(), 1);
    assert_eq!(doc["voice"]["locked"], false);
    assert_eq!(doc["voice"]["consent"]["subject"], "Synthetic test voice");
    let clone = doc["voice"]["id"].as_str().unwrap().to_owned();
    let (code, _, err) = env.run(&["voices", "check", &clone]);
    assert_eq!(code, 0, "{err}");

    // A second generate run finds no free slot and keeps the variants.
    let (code, doc2, _) = env.run(&[
        "voices",
        "design",
        "generate",
        &id,
        "--model",
        "mock-design",
        "--text",
        SAMPLE,
        "--engine",
        "mock",
    ]);
    assert_eq!(code, 0);
    assert_eq!(
        doc2["voice"]["design"]["variants"],
        env.run(&["voices", "show", &id]).1["voice"]["design"]["variants"]
    );
}

#[tokio::test]
async fn generating_without_consent_or_capability_is_refused_before_any_worker_call() {
    let env = Env::new(vec![Capability::Tts, Capability::VoiceDesign]).await;
    let id = create(&env, false);
    let (code, doc, _) = env.run(&[
        "voices",
        "design",
        "generate",
        &id,
        "--model",
        "mock-design",
        "--text",
        SAMPLE,
        "--engine",
        "mock",
    ]);
    assert_eq!(code, 3);
    assert_eq!(doc["error"]["code"], "voice_blocked_no_consent");
    let (_, doc, _) = env.run(&["voices", "show", &id]);
    assert_eq!(doc["voice"]["locked_reason"], "no_consent");
    assert_eq!(doc["voice"]["references"].as_array().unwrap().len(), 0);

    // Documented consent unlocks, but the model must support voice design.
    let plain = Env::new(vec![Capability::Tts]).await;
    let id = create(&plain, true);
    let (code, doc, _) = plain.run(&[
        "voices",
        "design",
        "generate",
        &id,
        "--model",
        "mock-design",
        "--text",
        SAMPLE,
        "--engine",
        "mock",
    ]);
    assert_eq!(code, 3);
    assert_eq!(doc["error"]["code"], "unsupported_capability");

    // Saved without consent, the clone profile stays locked.
    let env = Env::new(vec![Capability::Tts, Capability::VoiceDesign]).await;
    let id = create(&env, true);
    env.run(&[
        "voices",
        "design",
        "generate",
        &id,
        "--model",
        "mock-design",
        "--text",
        SAMPLE,
        "--engine",
        "mock",
    ]);
    env.run(&["voices", "design", "choose", &id, "1"]);
    env.run(&["voices", "consent", &id, "--revoke"]);
    let (code, doc, err) = env.run(&["voices", "design", "save", &id, "--name", "Ohne"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc["voice"]["locked"], true);
    assert_eq!(doc["voice"]["locked_reason"], "no_consent");

    // Bad input is a usage or input error.
    let (code, _, _) = env.run(&[
        "voices",
        "design",
        "create",
        "--name",
        "X",
        "--description",
        "d",
        "--preset",
        "nope",
    ]);
    assert_eq!(code, 2);
    let (code, _, _) = env.run(&[
        "voices",
        "design",
        "create",
        "--name",
        "X",
        "--description",
        "d",
        "--style",
        "kaputt",
    ]);
    assert_eq!(code, 3);
}
