//! Casting, capability evaluation and selective invalidation. Synthetic documents only.

use std::collections::BTreeMap;

use nifelheim_audiobook::{
    Casting, Code, Mode, PlanInput, Target, UnsupportedStyle, VoiceFlavor, VoiceStatus, build_plan,
    load_casting, save_casting, stale_between,
};
use nifelheim_domain::{DirectionSupport, ModelRef, ModelVariant, VoiceId};
use nifelheim_onml::{Document, parse, write};

const BOOK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <meta><title>Probe</title></meta>
  <roles>
    <role id="narrator" name="Erzaehler"/>
    <role id="anna" name="Anna"/>
    <role id="bertram" name="Bertram"/>
  </roles>
  <body>
    <chapter id="c1" title="Eins">
      <skip id="t1" type="toc" reason="navigation">Inhalt</skip>
      <heading id="h1" speak="true">Eins</heading>
      <pause ms="500"/>
      <say id="s1" role="narrator">Der erste Satz.</say>
      <say id="s2" role="anna" style="friendly">Hallo.</say>
      <pause ms="300"/>
      <say id="s3" role="bertram" style="whispered">Psst.</say>
      <say id="s4" role="anna" rate="0.9">Noch einer.</say>
      <direction id="d1">Er geht.</direction>
    </chapter>
  </body>
</book>"#;

fn doc() -> Document {
    parse(BOOK).unwrap()
}

fn model(variant: ModelVariant, revision: &str) -> ModelRef {
    ModelRef::new("org/model", variant, revision).unwrap()
}

/// What the engine matrix derives for a clone model (the crate may not depend on the engine).
fn clone_support() -> DirectionSupport {
    DirectionSupport {
        voice_cloning: true,
        voice_design: false,
        style_prompt: false,
        intensity: false,
        rate: false,
        pitch: false,
        gain: false,
        pause: true,
    }
}

/// What the engine matrix derives for a VoiceDesign model.
fn style_support() -> DirectionSupport {
    DirectionSupport {
        voice_cloning: false,
        voice_design: true,
        style_prompt: true,
        ..clone_support()
    }
}

fn ok_voice(revision: &str) -> VoiceStatus {
    VoiceStatus {
        flavor: VoiceFlavor::Clone,
        blocked: None,
        revision: revision.into(),
    }
}

struct Fx {
    narrator: VoiceId,
    anna: VoiceId,
    bertram: VoiceId,
    voices: BTreeMap<VoiceId, VoiceStatus>,
}

fn fx() -> Fx {
    let (narrator, anna, bertram) = (VoiceId::new(), VoiceId::new(), VoiceId::new());
    Fx {
        narrator,
        anna,
        bertram,
        voices: BTreeMap::from([
            (narrator, ok_voice("n1")),
            (anna, ok_voice("a1")),
            (bertram, ok_voice("b1")),
        ]),
    }
}

fn ensemble(fx: &Fx, m: ModelRef) -> Casting {
    let mut c = Casting::new();
    c.set_mode(Mode::Ensemble);
    c.set_model(Some(m));
    c.set_manual(&Target::Role("narrator".into()), fx.narrator);
    c.set_manual(&Target::Role("anna".into()), fx.anna);
    c.set_manual(&Target::Role("bertram".into()), fx.bertram);
    c
}

fn plan_of(
    d: &Document,
    c: &Casting,
    voices: &BTreeMap<VoiceId, VoiceStatus>,
    support: Option<&DirectionSupport>,
) -> nifelheim_audiobook::CastPlan {
    let mut supports = BTreeMap::new();
    if let (Some(m), Some(s)) = (c.model.as_ref(), support) {
        supports.insert(nifelheim_audiobook::model_key(m), *s);
    }
    build_plan(&PlanInput {
        doc: d,
        casting: c,
        voices,
        supports: &supports,
    })
}

fn codes(entries: &[nifelheim_audiobook::Entry]) -> Vec<&'static str> {
    entries.iter().map(|e| e.code.as_str()).collect()
}

#[test]
fn switching_mode_changes_only_bindings_onml_and_roles_stay_identical() {
    let dir = tempfile::tempdir().unwrap();
    let onml_path = dir.path().join("buch.onml");
    let d = doc();
    std::fs::write(&onml_path, write(&d)).unwrap();
    let bytes_before = std::fs::read(&onml_path).unwrap();
    let roles_before: Vec<_> = d.roles.iter().map(|r| r.id.clone()).collect();

    let fx = fx();
    let m = model(ModelVariant::Base, "r1");
    let mut c = ensemble(&fx, m);
    c.set_manual(&Target::Single, fx.narrator);
    save_casting(dir.path(), &c).unwrap();

    let support = clone_support();
    let ens = plan_of(&d, &c, &fx.voices, Some(&support));
    c.set_mode(Mode::SingleNarrator);
    save_casting(dir.path(), &c).unwrap();
    let single = plan_of(&d, &c, &fx.voices, Some(&support));

    // The document and its role ids are untouched; casting.json is a separate file.
    assert_eq!(std::fs::read(&onml_path).unwrap(), bytes_before);
    assert_eq!(
        parse(std::str::from_utf8(&bytes_before).unwrap())
            .unwrap()
            .roles
            .iter()
            .map(|r| r.id.clone())
            .collect::<Vec<_>>(),
        roles_before
    );
    assert!(dir.path().join("casting.json").exists());

    // Same segments, same roles, same ids; only the bound voice differs.
    let ids = |p: &nifelheim_audiobook::CastPlan| {
        p.segments
            .iter()
            .map(|s| (s.id.clone(), s.role.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&ens), ids(&single));
    assert!(single.segments.iter().all(|s| s.voice == Some(fx.narrator)));
    assert_eq!(ens.segments[2].voice, Some(fx.anna));

    // Ensemble bindings survive the round trip through single narrator and back.
    c = load_casting(dir.path()).unwrap().unwrap();
    c.set_mode(Mode::Ensemble);
    assert_eq!(c.voices["anna"], fx.anna);
    assert_eq!(
        plan_of(&d, &c, &fx.voices, Some(&support)).segments,
        ens.segments
    );
}

#[test]
fn findings_for_unknown_role_missing_voice_blocked_profile_and_model() {
    let fx = fx();
    let d = doc();
    let support = clone_support();

    let mut c = ensemble(&fx, model(ModelVariant::Base, "r1"));
    c.set_manual(&Target::Role("ghost".into()), fx.anna);
    let p = plan_of(&d, &c, &fx.voices, Some(&support));
    assert_eq!(
        codes(&p.findings),
        ["unknown_role", "style_unsupported", "param_unsupported"]
    );
    assert_eq!(p.findings[0].role.as_deref(), Some("ghost"));

    // A voice the library does not have, a blocked one, an unbound role.
    let mut voices = fx.voices.clone();
    voices.remove(&fx.anna);
    voices.get_mut(&fx.bertram).unwrap().blocked = Some("no_consent".into());
    let mut c = ensemble(&fx, model(ModelVariant::Base, "r1"));
    c.clear_manual(&Target::Role("narrator".into()));
    let p = plan_of(&d, &c, &voices, Some(&support));
    let found: Vec<_> = p
        .findings
        .iter()
        .map(|e| (e.code, e.role.as_deref(), e.detail.as_deref()))
        .collect();
    assert!(found.contains(&(Code::RoleUnbound, Some("narrator"), None)));
    assert!(found.contains(&(Code::VoiceMissing, Some("anna"), None)));
    assert!(found.contains(&(Code::VoiceBlocked, Some("bertram"), Some("no_consent"))));
    assert!(!p.render_ready());

    // No model, an unknown revision.
    let mut c = ensemble(&fx, model(ModelVariant::Base, "r1"));
    c.set_model(None);
    assert!(codes(&plan_of(&d, &c, &fx.voices, None).findings).contains(&"model_unset"));
    c.set_model(Some(model(ModelVariant::Base, "r9")));
    let p = plan_of(&d, &c, &fx.voices, None);
    assert!(codes(&p.findings).contains(&"model_unknown"));

    // Single narrator without a voice.
    let mut c = Casting::new();
    c.set_model(Some(model(ModelVariant::Base, "r1")));
    let p = plan_of(&d, &c, &fx.voices, Some(&support));
    assert!(codes(&p.findings).contains(&"single_voice_unset"));
}

#[test]
fn voice_kind_must_match_the_model_capability() {
    let fx = fx();
    let d = doc();
    let mut voices = fx.voices.clone();
    voices.get_mut(&fx.anna).unwrap().flavor = VoiceFlavor::Design;
    let c = ensemble(&fx, model(ModelVariant::Base, "r1"));
    let support = clone_support();
    let p = plan_of(&d, &c, &voices, Some(&support));
    let incompatible: Vec<_> = p
        .findings
        .iter()
        .filter(|e| e.code == Code::VoiceModelIncompatible)
        .collect();
    assert_eq!(incompatible.len(), 1);
    assert_eq!(incompatible[0].role.as_deref(), Some("anna"));
    assert_eq!(incompatible[0].detail.as_deref(), Some("design"));
}

#[test]
fn unsupported_style_on_a_clone_model_goes_to_review_and_styles_stay_locked() {
    let fx = fx();
    let d = doc();
    let c = ensemble(&fx, model(ModelVariant::Base, "r1"));
    let support = clone_support();
    let p = plan_of(&d, &c, &fx.voices, Some(&support));

    let style: Vec<_> = p
        .findings
        .iter()
        .filter(|e| e.code == Code::StyleUnsupported)
        .collect();
    assert_eq!(style.len(), 1);
    assert_eq!(style[0].element.as_deref(), Some("s3"));
    assert_eq!(style[0].detail.as_deref(), Some("whispered"));
    // The unsupported rate of s4 is a finding too, never applied silently.
    assert!(
        p.findings
            .iter()
            .any(|e| e.code == Code::ParamUnsupported && e.element.as_deref() == Some("s4"))
    );
    assert_eq!(p.locked_styles, ["whispered", "shouted"]);
    // Review mode keeps the requested values; nothing was replaced.
    let s3 = p.segments.iter().find(|s| s.id == "s3").unwrap();
    assert_eq!(s3.id, "s3");
    assert_eq!(s3.style.style, "whispered");
    assert!(s3.fallbacks.is_empty());

    // A model with style prompt takes whispered; rate is still undocumented.
    let support = style_support();
    let c = ensemble(&fx, model(ModelVariant::VoiceDesign, "r2"));
    let p = plan_of(&d, &c, &fx.voices, Some(&support));
    assert!(p.findings.iter().all(|e| e.code != Code::StyleUnsupported));
    assert!(p.locked_styles.is_empty());
}

#[test]
fn fallback_is_reported_and_never_swaps_the_voice() {
    let fx = fx();
    let d = doc();
    let mut c = ensemble(&fx, model(ModelVariant::Base, "r1"));
    let support = clone_support();
    let review = plan_of(&d, &c, &fx.voices, Some(&support));
    c.set_unsupported_style(UnsupportedStyle::Fallback);
    let p = plan_of(&d, &c, &fx.voices, Some(&support));

    assert!(p.render_ready(), "{:?}", p.findings);
    let s3 = p.segments.iter().find(|s| s.id == "s3").unwrap();
    assert_eq!(s3.requested_style, "whispered");
    assert_eq!(s3.style.style, "narrative");
    assert_eq!(s3.fallbacks.len(), 1);
    // The bound voice is the one the casting names, whatever happened to the style.
    assert_eq!(s3.voice, Some(fx.bertram));
    assert!(p.segments.iter().all(|s| s.voice.is_some()));
    let s4 = p.segments.iter().find(|s| s.id == "s4").unwrap();
    assert_eq!(s4.style.rate, 1.0);
    // Every replacement is on the review list.
    let fb: Vec<_> = p
        .review
        .iter()
        .filter(|e| e.code == Code::FallbackApplied)
        .map(|e| (e.element.as_deref().unwrap(), e.detail.as_deref().unwrap()))
        .collect();
    assert_eq!(fb, [("s3", "whispered"), ("s4", "rate")]);
    // The fallback changes the fingerprint against review mode: a different rendering.
    let r3 = review.segments.iter().find(|s| s.id == "s3").unwrap();
    assert_ne!(r3.fingerprint.speech, s3.fingerprint.speech);
}

#[test]
fn skipped_and_muted_source_stays_visible_in_the_review() {
    let fx = fx();
    let d = doc();
    let c = ensemble(&fx, model(ModelVariant::Base, "r1"));
    let support = clone_support();
    let p = plan_of(&d, &c, &fx.voices, Some(&support));
    let skipped: Vec<_> = p
        .review
        .iter()
        .filter(|e| e.code == Code::SourceSkipped)
        .collect();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].element.as_deref(), Some("t1"));
    assert_eq!(skipped[0].detail.as_deref(), Some("toc"));
    let muted: Vec<_> = p
        .review
        .iter()
        .filter(|e| e.code == Code::MutedSource)
        .map(|e| (e.detail.as_deref().unwrap(), e.count.unwrap()))
        .collect();
    assert_eq!(muted, [("directories", 1), ("directions", 1)]);
}

#[test]
fn the_plan_json_carries_ids_and_codes_but_no_manuscript_text() {
    let fx = fx();
    let d = doc();
    let c = ensemble(&fx, model(ModelVariant::Base, "r1"));
    let support = clone_support();
    let p = plan_of(&d, &c, &fx.voices, Some(&support));
    let json = serde_json::to_string(&p).unwrap();
    for text in [
        "Der erste Satz",
        "Hallo",
        "Psst",
        "Noch einer",
        "Er geht",
        "Inhalt",
    ] {
        assert!(!json.contains(text), "{text}");
    }
    assert_eq!(
        serde_json::to_string(&plan_of(&d, &c, &fx.voices, Some(&support))).unwrap(),
        json
    );
}

fn segment_plan(
    d: &Document,
    c: &Casting,
    voices: &BTreeMap<VoiceId, VoiceStatus>,
) -> Vec<nifelheim_audiobook::CastSegment> {
    plan_of(d, c, voices, Some(&style_support())).segments
}

#[test]
fn a_style_change_marks_only_that_segment_stale() {
    let fx = fx();
    let c = ensemble(&fx, model(ModelVariant::VoiceDesign, "r2"));
    let before = segment_plan(&doc(), &c, &fx.voices);
    let changed = parse(&BOOK.replace(
        r#"<say id="s2" role="anna" style="friendly">"#,
        r#"<say id="s2" role="anna" style="tender">"#,
    ))
    .unwrap();
    let after = segment_plan(&changed, &c, &fx.voices);
    let stale = stale_between(&before, &after);
    assert_eq!(stale.speech, ["s2"]);
    assert!(stale.transitions.is_empty() && stale.added.is_empty() && stale.removed.is_empty());
}

#[test]
fn a_pause_change_marks_only_the_transition_stale() {
    let fx = fx();
    let c = ensemble(&fx, model(ModelVariant::VoiceDesign, "r2"));
    let before = segment_plan(&doc(), &c, &fx.voices);
    let changed = parse(&BOOK.replace(r#"<pause ms="300"/>"#, r#"<pause ms="900"/>"#)).unwrap();
    let after = segment_plan(&changed, &c, &fx.voices);
    let stale = stale_between(&before, &after);
    assert!(stale.speech.is_empty(), "{stale:?}");
    assert_eq!(stale.transitions, ["s2"]);
    // The unchanged transitions keep their fingerprint, the segments theirs.
    for (a, b) in before.iter().zip(&after) {
        assert_eq!(a.fingerprint.speech, b.fingerprint.speech);
    }
}

#[test]
fn text_voice_and_model_changes_mark_exactly_what_they_touch() {
    let fx = fx();
    let c = ensemble(&fx, model(ModelVariant::VoiceDesign, "r2"));
    let before = segment_plan(&doc(), &c, &fx.voices);

    // Text of one segment.
    let changed = parse(&BOOK.replace("Der erste Satz.", "Der erste Satz!")).unwrap();
    let stale = stale_between(&before, &segment_plan(&changed, &c, &fx.voices));
    assert_eq!(stale.speech, ["s1"]);

    // A speaker change touches only the segments of that role.
    let mut c2 = c.clone();
    c2.set_manual(&Target::Role("anna".into()), VoiceId::new());
    let mut voices = fx.voices.clone();
    voices.insert(c2.voices["anna"], ok_voice("x"));
    let stale = stale_between(&before, &segment_plan(&doc(), &c2, &voices));
    assert_eq!(stale.speech, ["s2", "s4"]);

    // A changed voice profile (new revision) touches its role only.
    let mut voices = fx.voices.clone();
    voices.get_mut(&fx.bertram).unwrap().revision = "b2".into();
    let stale = stale_between(&before, &segment_plan(&doc(), &c, &voices));
    assert_eq!(stale.speech, ["s3"]);

    // A new model revision renders everything again; a new element is added.
    let c3 = ensemble(&fx, model(ModelVariant::VoiceDesign, "r3"));
    let support = style_support();
    let after = plan_of(&doc(), &c3, &fx.voices, Some(&support)).segments;
    assert_eq!(stale_between(&before, &after).speech.len(), before.len());
    let added = parse(&BOOK.replace(
        "<direction",
        r#"<say id="s5" role="narrator">Neu.</say><direction"#,
    ))
    .unwrap();
    let stale = stale_between(&before, &segment_plan(&added, &c, &fx.voices));
    assert_eq!(stale.added, ["s5"]);
    let stale = stale_between(&segment_plan(&added, &c, &fx.voices), &before);
    assert_eq!(stale.removed, ["s5"]);
}

#[test]
fn identical_input_gives_identical_fingerprints() {
    let fx = fx();
    let c = ensemble(&fx, model(ModelVariant::VoiceDesign, "r2"));
    assert_eq!(
        segment_plan(&doc(), &c, &fx.voices),
        segment_plan(&doc(), &c, &fx.voices)
    );
}

/// What the engine matrix derives for a model with an inline style cue.
fn cue_support() -> DirectionSupport {
    DirectionSupport {
        voice_cloning: true,
        style_prompt: true,
        intensity: true,
        ..clone_support()
    }
}

#[test]
fn an_inline_cue_model_gets_the_standard_style_and_a_fingerprint_that_holds_it() {
    let d = parse(
        &BOOK
            .replace(
                "</roles>",
                r#"</roles><styles><style id="my-voice" extends="whispered"/><style id="my-plain"/></styles>"#,
            )
            .replace(r#"style="friendly""#, r#"style="my-voice" intensity="0.8""#)
            .replace(r#"rate="0.9""#, r#"style="my-plain""#),
    )
    .unwrap();
    let f = fx();
    let c = ensemble(&f, model(ModelVariant::Base, "r1"));
    let cue = plan_of(&d, &c, &f.voices, Some(&cue_support()));
    let plain = plan_of(&d, &c, &f.voices, Some(&style_support()));
    let of = |p: &nifelheim_audiobook::CastPlan, id: &str| {
        p.segments.iter().find(|s| s.id == id).unwrap().clone()
    };
    let s2 = of(&cue, "s2").style_cue.unwrap();
    assert_eq!((s2.style.as_str(), s2.intensity), ("whispered", 0.8));
    // A custom style without a standard base is never handed to the model.
    assert!(of(&cue, "s4").style_cue.is_none());
    // The cue is part of the fingerprint only for a model that gets it.
    assert!(of(&plain, "s2").style_cue.is_none());
    assert_ne!(
        of(&cue, "s2").fingerprint.speech,
        of(&plain, "s2").fingerprint.speech
    );
}
