//! Evaluation of a resolved segment against the capabilities of a model revision (VTEST-03).

use nifelheim_domain::{DirectionParam, DirectionSupport};
use nifelheim_onml::{Document, StandardStyle, parameter_ranges, standard_styles};

use crate::{
    plan::{EffectiveStyle, StyleCue},
    resolve::{SpeechSegment, base_standard_style, style_needs_prompt},
};

/// Something a segment asks for that the model revision cannot do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unsupported {
    /// The resolved style needs a style prompt with a fixed voice.
    Style(String),
    /// A parameter set away from its default.
    Param(DirectionParam),
}

/// Default of a numeric parameter from the ONML schema.
pub(crate) fn default_of(param: DirectionParam) -> f64 {
    parameter_ranges()
        .iter()
        .find(|r| r.name == param.as_str())
        .map_or(0.0, |r| r.default)
}

/// Resolved value of a numeric parameter.
pub(crate) fn value_of(segment: &SpeechSegment, param: DirectionParam) -> f64 {
    match param {
        DirectionParam::Intensity => segment.resolved.intensity,
        DirectionParam::Rate => segment.resolved.rate,
        DirectionParam::Pitch => segment.resolved.pitch,
        DirectionParam::Gain => segment.resolved.gain,
        DirectionParam::Style | DirectionParam::Pause => 0.0,
    }
}

pub(crate) const NUMERIC: [DirectionParam; 4] = [
    DirectionParam::Intensity,
    DirectionParam::Rate,
    DirectionParam::Pitch,
    DirectionParam::Gain,
];

/// Style first, then parameters in a fixed order. An unset parameter equals its default and
/// asks for nothing.
pub fn unsupported_for(
    doc: &Document,
    segment: &SpeechSegment,
    support: &DirectionSupport,
) -> Vec<Unsupported> {
    let mut out = Vec::new();
    if style_needs_prompt(doc, &segment.resolved.style) && !support.style_prompt {
        out.push(Unsupported::Style(segment.resolved.style.clone()));
    }
    for param in NUMERIC {
        if (value_of(segment, param) - default_of(param)).abs() > 1e-9 && !support.supports(param) {
            out.push(Unsupported::Param(param));
        }
    }
    if (segment.pause_after_ms > 0 || segment.lead_in_ms > 0) && !support.pause {
        out.push(Unsupported::Param(DirectionParam::Pause));
    }
    out
}

/// The inline style cue a segment is rendered with: the ONML *standard* style its style stands
/// for (a work's own style through its `extends` chain) and its intensity. `None` if the model
/// takes no inline cue (style and intensity together mark one, see `direction_support`) or the
/// style has no standard base: a name outside the standard is never handed to a model.
pub fn style_cue(
    doc: &Document,
    support: Option<&DirectionSupport>,
    style: &EffectiveStyle,
) -> Option<StyleCue> {
    if !support.is_some_and(|s| s.style_prompt && s.intensity) {
        return None;
    }
    base_standard_style(doc, &style.style).map(|s| StyleCue {
        style: s.id.to_owned(),
        intensity: style.intensity,
    })
}

/// Standard styles that stay locked for a model revision: they need a style prompt it lacks.
pub fn locked_styles(support: &DirectionSupport) -> Vec<&'static str> {
    if support.style_prompt {
        return Vec::new();
    }
    standard_styles()
        .iter()
        .filter(|s: &&StandardStyle| s.needs_model_capability)
        .map(|s| s.id)
        .collect()
}

#[cfg(test)]
mod tests {
    use nifelheim_onml::parse;

    use super::*;
    use crate::resolve::segments;

    fn support(style_prompt: bool, rate: bool) -> DirectionSupport {
        DirectionSupport {
            voice_cloning: true,
            voice_design: false,
            style_prompt,
            intensity: false,
            rate,
            pitch: false,
            gain: false,
            pause: true,
        }
    }

    fn doc() -> Document {
        parse(
            r#"<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <meta><title>T</title></meta>
  <roles><role id="narrator" name="N"/></roles>
  <styles><style id="hush" extends="whispered"/></styles>
  <body>
  <chapter id="c1" title="K">
    <say id="a" role="narrator">Plain.</say>
    <say id="b" role="narrator" style="whispered">Leise.</say>
    <say id="c" role="narrator" style="hush" rate="0.8" gain="-3">Leiser.</say>
    <say id="d" role="narrator" style="friendly">Freundlich.</say>
  </chapter>
</body>
</book>"#,
        )
        .unwrap()
    }

    #[test]
    fn clone_model_cannot_whisper() {
        let d = doc();
        let segs = segments(&d);
        let cloner = support(false, false);
        assert!(unsupported_for(&d, &segs[0], &cloner).is_empty());
        assert_eq!(
            unsupported_for(&d, &segs[1], &cloner),
            [Unsupported::Style("whispered".into())]
        );
        // A custom style that extends a locked one is locked as well.
        assert_eq!(
            unsupported_for(&d, &segs[2], &cloner),
            [
                Unsupported::Style("hush".into()),
                Unsupported::Param(DirectionParam::Rate),
                Unsupported::Param(DirectionParam::Gain),
            ]
        );
        assert!(unsupported_for(&d, &segs[3], &cloner).is_empty());
    }

    #[test]
    fn style_prompt_model_takes_styles_and_documented_params_only() {
        let d = doc();
        let segs = segments(&d);
        let s = support(true, true);
        assert!(unsupported_for(&d, &segs[1], &s).is_empty());
        assert_eq!(
            unsupported_for(&d, &segs[2], &s),
            [Unsupported::Param(DirectionParam::Gain)]
        );
    }

    #[test]
    fn locked_styles_depend_on_the_style_prompt() {
        assert_eq!(
            locked_styles(&support(false, false)),
            ["whispered", "shouted"]
        );
        assert!(locked_styles(&support(true, false)).is_empty());
    }
}
