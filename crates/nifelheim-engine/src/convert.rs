//! The contract of direct voice conversion (`VC-02`, ADR 0011): a type and a trait, nothing
//! more. No model is chosen and nothing converts: a manual gate (concrete model, license,
//! timing on a German clip, release by the user) has to pass first.
//!
//! Until then every request is refused with the code [`VC_UNSUPPORTED`]. A model counts as
//! supported only if *both* hold: its manifest advertises `Capability::VoiceConversion` (the
//! capability matrix) and its id is on the list of models that passed the gate
//! ([`VERIFIED_VC_MODELS`], empty today). The replacement workflow *transcription +
//! re-voicing* (`VC-03`) does not use this contract.

use std::{collections::BTreeSet, future::Future};

use nifelheim_domain::{Capability, ErrorClass, JobId, ModelRef, SafePath, VoiceId};
use serde::{Deserialize, Serialize};

use crate::{CancellationToken, CapabilityMatrix, EngineError, GenerateOutput, ProgressSender};

/// Error code of a refused conversion.
pub const VC_UNSUPPORTED: &str = "vc_unsupported";

/// Source ids of models that passed the manual gate of `VC-02`. Empty: no model was chosen,
/// licensed and released for direct conversion. Adding an entry is the recorded outcome of the
/// gate, not a technical switch.
pub const VERIFIED_VC_MODELS: &[&str] = &[];

/// What to convert: a source recording into the voice of a target profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConvertRequest {
    pub job_id: JobId,
    pub model: ModelRef,
    /// The source recording, relative to the worker's working directory. Never modified.
    pub source_audio_path: SafePath,
    /// The target voice profile.
    pub target_voice: VoiceId,
    /// Reference recording of the target voice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_audio_path: Option<SafePath>,
    /// Directory the worker must write into; the result lies strictly inside it.
    pub output_dir: SafePath,
}

/// Converts a recording into another voice. Implemented only once a model has passed the gate;
/// callers go through [`GuardedConverter`].
pub trait VoiceConverter: Send + Sync {
    fn convert(
        &self,
        request: ConvertRequest,
        cancel: CancellationToken,
        progress: ProgressSender,
    ) -> impl Future<Output = Result<GenerateOutput, EngineError>> + Send;
}

/// Which models may be asked to convert.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConversionSupport {
    verified: BTreeSet<String>,
}

impl ConversionSupport {
    /// The models that passed the gate ([`VERIFIED_VC_MODELS`]).
    pub fn from_gate() -> Self {
        Self::assume_verified(VERIFIED_VC_MODELS)
    }

    /// Treats these model ids as verified. For tests of the contract and for the day the gate
    /// has passed; production code uses [`from_gate`](Self::from_gate).
    pub fn assume_verified(ids: &[&str]) -> Self {
        Self {
            verified: ids.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    /// `Ok` only if the model advertises voice conversion and passed the gate; otherwise the
    /// refusal `vc_unsupported` (class `UnsupportedCapability`).
    pub fn check(&self, matrix: &CapabilityMatrix, model: &ModelRef) -> Result<(), EngineError> {
        if matrix.supports(model, Capability::VoiceConversion) && self.verified.contains(model.id())
        {
            Ok(())
        } else {
            Err(EngineError::new(
                ErrorClass::UnsupportedCapability,
                VC_UNSUPPORTED,
            ))
        }
    }
}

/// A converter behind the capability check: refuses before the inner one is asked.
pub struct GuardedConverter<C> {
    inner: C,
    matrix: CapabilityMatrix,
    support: ConversionSupport,
}

impl<C: VoiceConverter> GuardedConverter<C> {
    pub fn new(inner: C, matrix: CapabilityMatrix, support: ConversionSupport) -> Self {
        Self {
            inner,
            matrix,
            support,
        }
    }
}

impl<C: VoiceConverter> VoiceConverter for GuardedConverter<C> {
    async fn convert(
        &self,
        request: ConvertRequest,
        cancel: CancellationToken,
        progress: ProgressSender,
    ) -> Result<GenerateOutput, EngineError> {
        self.support.check(&self.matrix, &request.model)?;
        self.inner.convert(request, cancel, progress).await
    }
}

/// The converter that exists today: it converts nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnsupportedConverter;

impl VoiceConverter for UnsupportedConverter {
    async fn convert(
        &self,
        _request: ConvertRequest,
        _cancel: CancellationToken,
        _progress: ProgressSender,
    ) -> Result<GenerateOutput, EngineError> {
        Err(EngineError::new(
            ErrorClass::UnsupportedCapability,
            VC_UNSUPPORTED,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use nifelheim_domain::ModelVariant;

    use super::*;
    use crate::AudioMeta;

    fn model() -> ModelRef {
        ModelRef::new("org/vc", ModelVariant::Base, "r1").unwrap()
    }

    fn request() -> ConvertRequest {
        ConvertRequest {
            job_id: JobId::new(),
            model: model(),
            source_audio_path: SafePath::new("in/source.wav").unwrap(),
            target_voice: VoiceId::new(),
            reference_audio_path: None,
            output_dir: SafePath::new("staging/out").unwrap(),
        }
    }

    #[derive(Default)]
    struct Counting(AtomicUsize);

    impl VoiceConverter for Counting {
        async fn convert(
            &self,
            _: ConvertRequest,
            _: CancellationToken,
            _: ProgressSender,
        ) -> Result<GenerateOutput, EngineError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(GenerateOutput {
                audio_path: SafePath::new("staging/out/x.wav").unwrap(),
                meta: AudioMeta {
                    sample_rate: 24_000,
                    channels: 1,
                    duration_ms: 1,
                },
            })
        }
    }

    fn matrix(advertised: bool) -> CapabilityMatrix {
        CapabilityMatrix::new().with(
            "org/vc",
            ModelVariant::Base,
            if advertised {
                &[Capability::VoiceConversion]
            } else {
                &[Capability::Tts]
            },
        )
    }

    #[test]
    fn no_model_has_passed_the_gate() {
        assert!(VERIFIED_VC_MODELS.is_empty());
        assert_eq!(ConversionSupport::from_gate(), ConversionSupport::default());
    }

    #[tokio::test]
    async fn without_verified_support_every_request_is_refused_before_the_converter_runs() {
        // Even a manifest that claims voice conversion is not enough.
        for (adv, support) in [
            (true, ConversionSupport::from_gate()),
            (false, ConversionSupport::from_gate()),
            (false, ConversionSupport::assume_verified(&["org/vc"])),
        ] {
            let g = GuardedConverter::new(Counting::default(), matrix(adv), support);
            let e = g
                .convert(request(), CancellationToken::new(), None)
                .await
                .unwrap_err();
            assert_eq!(e.code(), VC_UNSUPPORTED);
            assert_eq!(e.class(), ErrorClass::UnsupportedCapability);
            assert!(!e.retryable());
            assert_eq!(g.inner.0.load(Ordering::SeqCst), 0, "never reached");
        }
    }

    #[tokio::test]
    async fn only_advertised_and_verified_together_reach_the_converter() {
        let g = GuardedConverter::new(
            Counting::default(),
            matrix(true),
            ConversionSupport::assume_verified(&["org/vc"]),
        );
        g.convert(request(), CancellationToken::new(), None)
            .await
            .unwrap();
        assert_eq!(g.inner.0.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_converter_that_exists_converts_nothing() {
        let e = UnsupportedConverter
            .convert(request(), CancellationToken::new(), None)
            .await
            .unwrap_err();
        assert_eq!(e.code(), VC_UNSUPPORTED);
    }
}
