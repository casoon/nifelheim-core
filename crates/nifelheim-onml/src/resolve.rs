//! Deterministic parameter resolution (Lastenheft S. 39):
//! global defaults -> chapter/scene style -> role default style -> segment attributes ->
//! inline instruction. A set segment style replaces the inherited style; every other explicit
//! attribute overrides only its own value. Local changes end after the segment.

use crate::{
    ast::{Block, Document, Params},
    schema::{DEFAULT_STYLE, GAIN, INTENSITY, PITCH, RATE},
};

/// Level of the chain a value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Default,
    Chapter,
    Scene,
    Role,
    Segment,
    Inline,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub style: String,
    pub intensity: f64,
    pub rate: f64,
    pub pitch: f64,
    pub gain: f64,
    pub style_source: Source,
    pub intensity_source: Source,
    pub rate_source: Source,
    pub pitch_source: Source,
    pub gain_source: Source,
}

/// Resolves one segment. `inline` is the innermost instruction (applies to one span only; the
/// caller never feeds it into the next segment).
pub fn resolve_params(
    chapter_style: Option<&str>,
    scene_style: Option<&str>,
    role_default_style: Option<&str>,
    segment: &Params,
    inline: &Params,
) -> Resolved {
    let mut r = Resolved {
        style: DEFAULT_STYLE.to_owned(),
        intensity: INTENSITY.default,
        rate: RATE.default,
        pitch: PITCH.default,
        gain: GAIN.default,
        style_source: Source::Default,
        intensity_source: Source::Default,
        rate_source: Source::Default,
        pitch_source: Source::Default,
        gain_source: Source::Default,
    };
    let styles = [
        (chapter_style, Source::Chapter),
        (scene_style, Source::Scene),
        (role_default_style, Source::Role),
        (segment.style.as_deref(), Source::Segment),
        (inline.style.as_deref(), Source::Inline),
    ];
    for (style, source) in styles {
        if let Some(s) = style {
            r.style = s.to_owned();
            r.style_source = source;
        }
    }
    for (p, source) in [(segment, Source::Segment), (inline, Source::Inline)] {
        for (value, slot, slot_source) in [
            (p.intensity, &mut r.intensity, &mut r.intensity_source),
            (p.rate, &mut r.rate, &mut r.rate_source),
            (p.pitch, &mut r.pitch, &mut r.pitch_source),
            (p.gain, &mut r.gain, &mut r.gain_source),
        ] {
            if let Some(v) = value {
                *slot = v;
                *slot_source = source;
            }
        }
    }
    r
}

/// A spoken segment with its resolved parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedSegment {
    pub id: String,
    pub role: String,
    pub resolved: Resolved,
}

/// Resolves every spoken segment (`say` and `heading speak="true"`) in document order.
/// A heading without role is spoken by `narrator`.
pub fn resolve_document(doc: &Document) -> Vec<ResolvedSegment> {
    let role_style = |role: &str| {
        doc.roles
            .iter()
            .find(|r| r.id == role)
            .and_then(|r| r.default_style.as_deref())
    };
    let mut out = Vec::new();
    for ch in &doc.chapters {
        walk(&ch.blocks, ch.style.as_deref(), None, &role_style, &mut out);
    }
    out
}

fn walk<'a>(
    blocks: &'a [Block],
    chapter: Option<&str>,
    scene: Option<&str>,
    role_style: &impl Fn(&str) -> Option<&'a str>,
    out: &mut Vec<ResolvedSegment>,
) {
    let none = Params::default();
    for b in blocks {
        let (id, role, params) = match b {
            Block::Scene(s) => {
                walk(&s.blocks, chapter, s.style.as_deref(), role_style, out);
                continue;
            }
            Block::Say(s) => (&s.id, s.role.as_str(), &s.params),
            Block::Heading(h) if h.speak => {
                (&h.id, h.role.as_deref().unwrap_or("narrator"), &h.params)
            }
            _ => continue,
        };
        out.push(ResolvedSegment {
            id: id.clone(),
            role: role.to_owned(),
            resolved: resolve_params(chapter, scene, role_style(role), params, &none),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(style: Option<&str>, rate: Option<f64>) -> Params {
        Params {
            style: style.map(str::to_owned),
            rate,
            ..Params::default()
        }
    }

    #[test]
    fn defaults_apply_when_nothing_is_set() {
        let r = resolve_params(None, None, None, &Params::default(), &Params::default());
        assert_eq!(r.style, "narrative");
        assert_eq!((r.intensity, r.rate, r.pitch, r.gain), (0.5, 1.0, 0.0, 0.0));
        assert_eq!(r.style_source, Source::Default);
    }

    #[test]
    fn chain_order_for_style() {
        let none = Params::default();
        let r = resolve_params(Some("c"), Some("s"), None, &none, &none);
        assert_eq!((r.style.as_str(), r.style_source), ("s", Source::Scene));
        let r = resolve_params(Some("c"), Some("s"), Some("r"), &none, &none);
        assert_eq!((r.style.as_str(), r.style_source), ("r", Source::Role));
        let r = resolve_params(
            Some("c"),
            Some("s"),
            Some("r"),
            &p(Some("seg"), None),
            &none,
        );
        assert_eq!((r.style.as_str(), r.style_source), ("seg", Source::Segment));
        let r = resolve_params(
            None,
            None,
            Some("r"),
            &p(Some("seg"), None),
            &p(Some("in"), None),
        );
        assert_eq!((r.style.as_str(), r.style_source), ("in", Source::Inline));
    }

    #[test]
    fn explicit_attributes_override_only_their_own_value() {
        let r = resolve_params(
            None,
            None,
            Some("r"),
            &p(None, Some(0.9)),
            &Params::default(),
        );
        assert_eq!(r.style, "r");
        assert_eq!((r.rate, r.rate_source), (0.9, Source::Segment));
        assert_eq!((r.intensity, r.intensity_source), (0.5, Source::Default));
        let inline = Params {
            rate: Some(1.2),
            ..Params::default()
        };
        let r = resolve_params(None, None, None, &p(None, Some(0.9)), &inline);
        assert_eq!((r.rate, r.rate_source), (1.2, Source::Inline));
    }

    #[test]
    fn local_changes_end_after_the_segment() {
        let none = Params::default();
        let a = resolve_params(None, None, None, &p(Some("whispered"), Some(0.8)), &none);
        let b = resolve_params(None, None, None, &none, &none);
        assert_eq!(a.style, "whispered");
        assert_eq!((b.style.as_str(), b.rate), ("narrative", 1.0));
    }
}
