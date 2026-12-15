use std::time::Duration;

use nifelheim_domain::{Capability, ErrorClass, JobId, ModelRef, SafePath};

use crate::{
    CancellationToken, Engine, EngineError, GenerateRequest, ensure_within,
    protocol::GenerateOutput,
};

/// Marker used as request text; must never show up in error or debug output.
const SECRET_TEXT: &str = "contract-secret-text";

/// A violated contract rule. `check` is a static identifier, never request content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("engine contract violated: {check}")]
pub struct ContractFailure {
    pub check: &'static str,
}

fn fail<T>(check: &'static str) -> Result<T, ContractFailure> {
    Err(ContractFailure { check })
}

fn expect_class<T>(
    res: Result<T, EngineError>,
    class: ErrorClass,
    check: &'static str,
) -> Result<(), ContractFailure> {
    match res {
        Err(e) if e.class() == class => {
            let shown = format!("{e} {e:?}");
            if shown.contains(SECRET_TEXT) {
                return fail("error_leaks_request_text");
            }
            Ok(())
        }
        _ => fail(check),
    }
}

/// Runs the behavioural contract every `Engine` must satisfy (mock and real worker alike).
///
/// The engine must advertise at least one model variant with `Tts`; that variant is loaded,
/// exercised and unloaded again. Output files are not written or inspected.
pub async fn run_contract_suite<E: Engine>(engine: &E) -> Result<(), ContractFailure> {
    let caps = engine.capabilities();
    let Some(entry) = caps
        .entries
        .iter()
        .find(|e| e.capabilities.contains(&Capability::Tts))
    else {
        return fail("capabilities_advertise_tts");
    };
    let Ok(model) = ModelRef::new(entry.model_id.clone(), entry.variant, "contract") else {
        return fail("capabilities_valid_model_ref");
    };
    let Ok(output_dir) = SafePath::new("contract-out") else {
        return fail("fixture");
    };
    let request = |capability, text: &str| GenerateRequest {
        job_id: JobId::new(),
        model: model.clone(),
        capability,
        text: text.to_owned(),
        voice: None,
        reference_audio_path: None,
        reference_text: None,
        voice_design_prompt: None,
        speaker: None,
        style: None,
        style_intensity: None,
        output_dir: output_dir.clone(),
    };

    // Health before use.
    match engine.health().await {
        Ok(h) if h.ok && h.loaded.is_empty() => {}
        _ => return fail("health_ok_and_empty_before_load"),
    }

    // Generate without load.
    let req = request(Capability::Tts, SECRET_TEXT);
    if format!("{req:?}").contains(SECRET_TEXT) {
        return fail("request_debug_leaks_text");
    }
    expect_class(
        engine.generate(req, CancellationToken::new(), None).await,
        ErrorClass::InvalidInput,
        "generate_requires_load",
    )?;

    if engine.load(&model).await.is_err() {
        return fail("load_advertised_model");
    }
    match engine.health().await {
        Ok(h) if h.loaded.contains(&model) => {}
        _ => return fail("health_lists_loaded_model"),
    }

    // Unsupported capability (only checkable if some capability is not advertised).
    let all = [
        Capability::VoiceConversion,
        Capability::Asr,
        Capability::VoiceCloning,
        Capability::VoiceDesign,
        Capability::Streaming,
    ];
    if let Some(missing) = all.iter().find(|c| !entry.capabilities.contains(c)) {
        expect_class(
            engine
                .generate(request(*missing, "x"), CancellationToken::new(), None)
                .await,
            ErrorClass::UnsupportedCapability,
            "unsupported_capability_rejected",
        )?;
    }

    // A speaker needs the fixed voice capability; never a silent default voice.
    if !entry.capabilities.contains(&Capability::FixedVoice) {
        let mut req = request(Capability::Tts, "x");
        req.speaker = Some("contract".to_owned());
        expect_class(
            engine.generate(req, CancellationToken::new(), None).await,
            ErrorClass::UnsupportedCapability,
            "speaker_without_capability_rejected",
        )?;
    }

    // Empty text.
    expect_class(
        engine
            .generate(request(Capability::Tts, ""), CancellationToken::new(), None)
            .await,
        ErrorClass::InvalidInput,
        "empty_text_rejected",
    )?;

    // Successful run with progress.
    let req = request(Capability::Tts, "contract run");
    let job_id = req.job_id;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let out: GenerateOutput = match engine
        .generate(req, CancellationToken::new(), Some(tx))
        .await
    {
        Ok(o) => o,
        Err(_) => return fail("generate_succeeds"),
    };
    if ensure_within(&output_dir, &out.audio_path).is_err() {
        return fail("output_inside_output_dir");
    }
    if out.meta.sample_rate == 0 || out.meta.channels == 0 || out.meta.duration_ms == 0 {
        return fail("output_metadata_plausible");
    }
    let mut last = 0;
    while let Ok(p) = rx.try_recv() {
        if p.job_id != job_id || p.total == 0 || p.completed > p.total || p.completed < last {
            return fail("progress_monotonic_and_bounded");
        }
        last = p.completed;
    }

    // Pre-cancelled token.
    let token = CancellationToken::new();
    token.cancel();
    expect_class(
        engine
            .generate(request(Capability::Tts, "x"), token, None)
            .await,
        ErrorClass::Cancelled,
        "pre_cancelled_token_cancels",
    )?;

    // Cancel during the run: finishing or being cancelled are both fine, anything else is not.
    let req = request(Capability::Tts, "x");
    let job = req.job_id;
    let (res, cancel_res) = tokio::join!(
        engine.generate(req, CancellationToken::new(), None),
        async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            engine.cancel(job).await
        }
    );
    if cancel_res.is_err() {
        return fail("cancel_running_job_succeeds");
    }
    if let Err(e) = res
        && e.class() != ErrorClass::Cancelled
    {
        return fail("cancel_yields_only_cancelled");
    }

    // Cancelling an unknown job is a no-op.
    if engine.cancel(JobId::new()).await.is_err() {
        return fail("cancel_unknown_job_is_noop");
    }

    // Unload.
    if engine.unload(&model).await.is_err() {
        return fail("unload_succeeds");
    }
    expect_class(
        engine
            .generate(
                request(Capability::Tts, "x"),
                CancellationToken::new(),
                None,
            )
            .await,
        ErrorClass::InvalidInput,
        "generate_after_unload_rejected",
    )?;
    match engine.health().await {
        Ok(h) if !h.loaded.contains(&model) => Ok(()),
        _ => fail("health_forgets_unloaded_model"),
    }
}
