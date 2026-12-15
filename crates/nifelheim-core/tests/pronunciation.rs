//! Pronunciation dictionary: global and project rules, persistence, source text untouched.

mod common;

use std::time::Duration;

use common::*;
use nifelheim_core::{
    CoreError,
    manuscript::ImportFormat,
    pronunciation::{DictionaryScope, FindingCode, NewRule, Scope, check_rules},
};

fn rule(search: &str, replacement: &str) -> NewRule {
    NewRule {
        search: search.into(),
        replacement: replacement.into(),
        whole_word: true,
        case_sensitive: true,
        priority: 0,
    }
}

#[tokio::test]
async fn rules_persist_and_merge_with_project_first() {
    let dir = tempfile::tempdir().unwrap();
    let project;
    {
        let f = open(dir.path(), Duration::ZERO, |_| {}).await;
        project = f.project;
        let g = f
            .core
            .add_pronunciation(DictionaryScope::Global, rule("API", "A P I"))
            .await
            .unwrap();
        assert_eq!(g.id, "r0001");
        f.core
            .add_pronunciation(DictionaryScope::Global, rule("SQL", "Sequel"))
            .await
            .unwrap();
        f.core
            .add_pronunciation(DictionaryScope::Project(project), rule("API", "ei pi ai"))
            .await
            .unwrap();
        let root = f.core.open_project(project).await.unwrap().root;
        assert!(root.join("pronunciation/dictionary.json").is_file());
        assert!(dir.path().join("pronunciation/dictionary.json").is_file());
        assert!(temp_files(dir.path()).is_empty());
    }
    // After a restart the same rules apply; the project rule beats the global one.
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let applied = f
        .core
        .apply_pronunciation(Some(project), "Die API und SQL.")
        .await
        .unwrap();
    assert_eq!(applied.text, "Die ei pi ai und Sequel.");
    assert_eq!(applied.replacements[0].0, "project:r0001");
    assert_eq!(applied.findings.len(), 1);
    assert_eq!(applied.findings[0].code, FindingCode::Overlap);
    // Without the project only global rules count.
    let global = f
        .core
        .apply_pronunciation(None, "Die API und SQL.")
        .await
        .unwrap();
    assert_eq!(global.text, "Die A P I und Sequel.");
    // The overridden global rule is reported statically.
    let rules = f.core.pronunciation_rules(Some(project)).await.unwrap();
    assert!(rules.iter().any(|r| r.scope == Scope::Project));
    let findings = check_rules(&rules);
    assert!(
        findings
            .iter()
            .any(|f| f.code == FindingCode::OverriddenByProject)
    );

    f.core
        .remove_pronunciation(DictionaryScope::Project(project), "r0001")
        .await
        .unwrap();
    assert!(matches!(
        f.core
            .remove_pronunciation(DictionaryScope::Project(project), "r0001")
            .await,
        Err(CoreError::NotFound(_))
    ));
    let after = f
        .core
        .apply_pronunciation(Some(project), "API")
        .await
        .unwrap();
    assert_eq!(after.text, "A P I");
}

#[tokio::test]
async fn source_text_stays_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let source = "# Kapitel\n\nDie API nutzt SQL.\n";
    f.core
        .import_manuscript(
            f.project,
            ImportFormat::Markdown,
            source.as_bytes().to_vec(),
        )
        .await
        .unwrap();
    for (s, r) in [("API", "A P I"), ("SQL", "Sequel")] {
        f.core
            .add_pronunciation(DictionaryScope::Project(f.project), rule(s, r))
            .await
            .unwrap();
    }
    let root = f.core.open_project(f.project).await.unwrap().root;
    let snapshot = |root: &std::path::Path| {
        [
            "manuscript/original.md",
            "manuscript/extracted.txt",
            "manuscript/manuscript.json",
        ]
        .map(|p| std::fs::read(root.join(p)).unwrap())
    };
    let before = snapshot(&root);
    let manuscript = f.core.manuscript(f.project).await.unwrap();
    let speech = manuscript.text.clone();
    let applied = f
        .core
        .apply_pronunciation(Some(f.project), &speech)
        .await
        .unwrap();
    assert!(applied.text.contains("Die A P I nutzt Sequel."));
    assert_ne!(applied.text, speech);
    // Applying never writes: the archive, the frozen text and the input string are unchanged.
    assert_eq!(snapshot(&root), before);
    assert_eq!(speech, manuscript.text.clone());
    assert_eq!(
        std::fs::read(root.join("manuscript/original.md")).unwrap(),
        source.as_bytes()
    );
    f.core.verify_manuscript(f.project).await.unwrap();
}

#[tokio::test]
async fn invalid_rules_and_unknown_projects_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    for bad in [rule("", "x"), rule("a", ""), rule("a\u{0}", "x")] {
        assert!(matches!(
            f.core.add_pronunciation(DictionaryScope::Global, bad).await,
            Err(CoreError::InvalidInput(_))
        ));
    }
    assert!(
        f.core
            .add_pronunciation(
                DictionaryScope::Project(nifelheim_domain::ProjectId::new()),
                rule("a", "b")
            )
            .await
            .is_err()
    );
    // A dictionary from a newer version is not silently rewritten.
    std::fs::create_dir_all(dir.path().join("pronunciation")).unwrap();
    std::fs::write(
        dir.path().join("pronunciation/dictionary.json"),
        br#"{"version":99,"rules":[]}"#,
    )
    .unwrap();
    assert!(
        f.core
            .list_pronunciation(DictionaryScope::Global)
            .await
            .is_err()
    );
}

fn job_segments(job: &nifelheim_store::Job) -> Vec<String> {
    serde_json::from_value(job.params["segments"].clone()).unwrap()
}

#[tokio::test]
async fn job_freezes_the_speech_text_at_submission() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |c| c.max_retries = 2).await;
    f.core
        .add_pronunciation(DictionaryScope::Project(f.project), rule("API", "A P I"))
        .await
        .unwrap();
    let mut new = new_job(f.project, 1);
    new.segments = vec!["Die API laeuft.".into()];
    let job = f.core.create_tts_job(new).await.unwrap();
    assert_eq!(job_segments(&job), ["Die A P I laeuft."]);

    // Later dictionary changes do not touch the stored job; a retry sends the same text.
    f.core
        .remove_pronunciation(DictionaryScope::Project(f.project), "r0001")
        .await
        .unwrap();
    f.failures
        .lock()
        .unwrap()
        .push_back(nifelheim_domain::ErrorClass::WorkerFailure);
    f.core.start_job(job.id).await.unwrap();
    f.core.wait_job(job.id).await.unwrap();
    let stored = f.core.job(job.id).await.unwrap();
    assert_eq!(job_segments(&stored), ["Die A P I laeuft."]);
    let requests = f.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|r| r.text == "Die A P I laeuft."));
}

#[tokio::test]
async fn job_without_rules_keeps_the_text() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    let job = f.core.create_tts_job(new_job(f.project, 2)).await.unwrap();
    assert_eq!(job_segments(&job), ["segment number 0", "segment number 1"]);
}

#[tokio::test]
async fn job_is_refused_when_the_speech_gets_too_long() {
    let dir = tempfile::tempdir().unwrap();
    let f = open(dir.path(), Duration::ZERO, |_| {}).await;
    f.core
        .add_pronunciation(
            DictionaryScope::Project(f.project),
            rule("X", &"y".repeat(1_000)),
        )
        .await
        .unwrap();
    // 30 x 1000 characters exceed the limit of 20000 although the source is short.
    let mut new = new_job(f.project, 1);
    new.segments = vec!["X ".repeat(30)];
    assert!(matches!(
        f.core.create_tts_job(new).await,
        Err(CoreError::InvalidInput("pronunciation result"))
    ));
    assert!(f.core.jobs(Some(f.project)).await.unwrap().is_empty());
}
