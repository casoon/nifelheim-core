//! Style resolution per spoken segment as a pure function of the document.
//!
//! The levels follow the ONML specification (Lastenheft S. 39): standard values of the
//! document, then the style of the chapter, then the style of the scene, then the default style
//! of the role, then the attributes of the element. The levels themselves are implemented by
//! `nifelheim_onml::resolve_params`; this module walks the document, keeps the spoken text and
//! the pauses and attributes each pause to the segment it follows.

use nifelheim_onml::{
    Block, Document, Inline, PAUSE_MS_MAX, Params, Resolved, StandardStyle, plain_text,
    resolve_params, standard_styles,
};

use crate::audibility::{Audibility, SourceClass, Voicing, class_of};

/// One spoken segment (`say`, or `heading speak="true"`).
#[derive(Debug, Clone, PartialEq)]
pub struct SpeechSegment {
    pub id: String,
    /// Chapter the segment belongs to.
    pub chapter: String,
    pub role: String,
    /// Source anchor (`src` of the element), if the element has one.
    pub src: Option<String>,
    /// Original text of the element, aliases of `pronounce` not applied.
    pub original: String,
    /// Spoken text: aliases of `pronounce` applied, emphasis and verse unwrapped.
    pub text: String,
    /// Canonical form of the inline content (text, emphasis levels, aliases, inline pauses)
    /// for the fingerprint; unambiguous through length prefixes.
    pub signature: String,
    pub resolved: Resolved,
    /// Silence from `pause` blocks after this segment up to the next one.
    pub pause_after_ms: u32,
    /// Silence from `pause` blocks before the very first segment of the document.
    pub lead_in_ms: u32,
}

/// Resolves every spoken segment in document order with the default audibility (headings
/// audible, everything else muted). See [`segments_audible`].
pub fn segments(doc: &Document) -> Vec<SpeechSegment> {
    segments_audible(doc, &Audibility::default())
}

/// Resolves every spoken segment in document order. A heading without role is spoken by
/// `narrator`. Local changes end after the segment.
///
/// `audibility` decides which source classes are spoken (`REGIE-03`): muted headings are no
/// segments even with `speak="true"`; audible directions, speaker labels and directories are
/// spoken by `narrator`; a heading with `speak="false"` stays silent whatever the class says.
pub fn segments_audible(doc: &Document, audibility: &Audibility) -> Vec<SpeechSegment> {
    let mut out = Vec::new();
    let mut lead = 0u32;
    for chapter in &doc.chapters {
        walk(
            doc,
            audibility,
            &chapter.id,
            &chapter.blocks,
            chapter.style.as_deref(),
            None,
            &mut out,
            &mut lead,
        );
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn walk(
    doc: &Document,
    audibility: &Audibility,
    chapter_id: &str,
    blocks: &[Block],
    chapter: Option<&str>,
    scene: Option<&str>,
    out: &mut Vec<SpeechSegment>,
    lead: &mut u32,
) {
    let none = Params::default();
    for block in blocks {
        let audible = |class: SourceClass| audibility.get(class) == Voicing::Audible;
        // Source elements that are spoken only when their class is audible.
        let (id, src, role, params, content) = match block {
            Block::Scene(s) => {
                walk(
                    doc,
                    audibility,
                    chapter_id,
                    &s.blocks,
                    chapter,
                    s.style.as_deref(),
                    out,
                    lead,
                );
                continue;
            }
            Block::Pause(p) => {
                let ms = p.ms.clamp(0, PAUSE_MS_MAX) as u32;
                match out.last_mut() {
                    Some(last) => last.pause_after_ms = last.pause_after_ms.saturating_add(ms),
                    None => *lead = lead.saturating_add(ms),
                }
                continue;
            }
            Block::Say(s) => (&s.id, &s.src, s.role.as_str(), &s.params, s.content.clone()),
            Block::Heading(h) if h.speak && audible(SourceClass::Headings) => (
                &h.id,
                &h.src,
                h.role.as_deref().unwrap_or("narrator"),
                &h.params,
                h.content.clone(),
            ),
            Block::Direction(d) if audible(SourceClass::Directions) => (
                &d.id,
                &d.src,
                "narrator",
                &none,
                vec![Inline::Text(d.text.clone())],
            ),
            Block::Skip(k) if class_of(block).is_some_and(audible) && !k.text.trim().is_empty() => {
                (
                    &k.id,
                    &k.src,
                    "narrator",
                    &none,
                    vec![Inline::Text(k.text.clone())],
                )
            }
            Block::Heading(_) | Block::Skip(_) | Block::Direction(_) => continue,
        };
        let content = &content[..];
        let role_style = doc
            .roles
            .iter()
            .find(|r| r.id == role)
            .and_then(|r| r.default_style.as_deref());
        let mut text = String::new();
        let mut signature = String::new();
        spoken(content, &mut text, &mut signature);
        out.push(SpeechSegment {
            id: id.clone(),
            chapter: chapter_id.to_owned(),
            role: role.to_owned(),
            src: src.clone(),
            original: plain_text(content),
            text,
            signature,
            resolved: resolve_params(chapter, scene, role_style, params, &none),
            pause_after_ms: 0,
            lead_in_ms: if out.is_empty() {
                std::mem::take(lead)
            } else {
                0
            },
        });
    }
}

fn push_part(sig: &mut String, tag: char, part: &str) {
    sig.push(tag);
    sig.push_str(&part.len().to_string());
    sig.push(':');
    sig.push_str(part);
}

fn spoken(content: &[Inline], text: &mut String, sig: &mut String) {
    for inline in content {
        match inline {
            Inline::Text(t) => {
                text.push_str(t);
                push_part(sig, 'T', t);
            }
            Inline::Em(e) => {
                push_part(sig, 'E', e.level.as_str());
                sig.push('(');
                spoken(&e.content, text, sig);
                sig.push(')');
            }
            Inline::Pronounce(p) => {
                text.push_str(&p.alias);
                push_part(sig, 'P', &p.alias);
                push_part(sig, 'O', &p.text);
            }
            Inline::Verse(v) => {
                sig.push_str("V(");
                spoken(&v.content, text, sig);
                sig.push(')');
            }
            Inline::Pause(p) => push_part(sig, 'S', &p.ms.to_string()),
        }
    }
}

/// The standard style a style id stands for: the id itself if it is a standard style, else the
/// end of its `extends` chain. `None` for a custom style that extends nothing.
pub fn base_standard_style(doc: &Document, id: &str) -> Option<&'static StandardStyle> {
    let mut current = id;
    for _ in 0..=doc.styles.len() {
        if let Some(s) = standard_styles().iter().find(|s| s.id == current) {
            return Some(s);
        }
        current = doc
            .styles
            .iter()
            .find(|d| d.id == current)?
            .extends
            .as_deref()?;
    }
    None
}

/// Whether the style needs a model that takes a style prompt (`needs_model_capability` of its
/// standard base).
pub fn style_needs_prompt(doc: &Document, id: &str) -> bool {
    base_standard_style(doc, id).is_some_and(|s| s.needs_model_capability)
}

#[cfg(test)]
mod tests {
    use nifelheim_onml::{Source, parse, resolve_document};

    use super::*;

    const DOC: &str = r#"<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de-DE">
  <meta><title>T</title></meta>
  <roles>
    <role id="narrator" name="Erzähler"/>
    <role id="anna" name="Anna" default-style="friendly"/>
  </roles>
  <styles>
    <style id="hush" extends="whispered"/>
    <style id="plain"/>
  </styles>
  <body>
  <chapter id="c1" title="Eins" style="thoughtful">
    <heading id="h1" speak="true">Eins</heading>
    <pause ms="300"/>
    <say id="s1" role="narrator">Ein <em level="strong">Satz</em>.</say>
    <pause ms="400"/>
    <pause ms="100"/>
    <scene id="sc1" style="sad">
      <say id="s2" role="anna">Hallo <pronounce as="Zeh Ell">CL</pronounce>.</say>
      <say id="s3" role="anna" style="shouted" rate="1.2">Hey!</say>
      <direction id="d1">still</direction>
    </scene>
    <say id="s4" role="narrator">Danach.<pause ms="200"/></say>
  </chapter>
  <chapter id="c2" title="Zwei">
    <heading id="h2" speak="false">Zwei</heading>
    <say id="s5" role="anna">Zwei.</say>
  </chapter>
</body>
</book>"#;

    fn doc() -> Document {
        parse(DOC).unwrap()
    }

    #[test]
    fn levels_apply_in_order() {
        let segs = segments(&doc());
        let style = |id: &str| {
            let s = segs.iter().find(|s| s.id == id).unwrap();
            (s.resolved.style.clone(), s.resolved.style_source)
        };
        // Heading and narrator: chapter style, the narrator has no default style.
        assert_eq!(style("h1"), ("thoughtful".into(), Source::Chapter));
        assert_eq!(style("s1"), ("thoughtful".into(), Source::Chapter));
        // A role default beats chapter and scene.
        assert_eq!(style("s2"), ("friendly".into(), Source::Role));
        // The element beats everything and overrides only its own values.
        assert_eq!(style("s3"), ("shouted".into(), Source::Segment));
        let s3 = segs.iter().find(|s| s.id == "s3").unwrap();
        assert_eq!((s3.resolved.rate, s3.resolved.intensity), (1.2, 0.5));
        // Local changes end after the segment.
        assert_eq!(style("s4"), ("thoughtful".into(), Source::Chapter));
        // The next chapter starts from the document defaults again.
        assert_eq!(style("s5"), ("friendly".into(), Source::Role));
        // The silent heading is no segment.
        assert!(segs.iter().all(|s| s.id != "h2"));
    }

    #[test]
    fn agrees_with_the_onml_resolver() {
        let d = doc();
        let own: Vec<_> = segments(&d)
            .into_iter()
            .map(|s| (s.id, s.role, s.resolved))
            .collect();
        let theirs: Vec<_> = resolve_document(&d)
            .into_iter()
            .map(|s| (s.id, s.role, s.resolved))
            .collect();
        assert_eq!(own, theirs);
    }

    #[test]
    fn pauses_belong_to_the_segment_they_follow() {
        let segs = segments(&doc());
        let pause = |id: &str| {
            let s = segs.iter().find(|s| s.id == id).unwrap();
            (s.lead_in_ms, s.pause_after_ms)
        };
        assert_eq!(pause("h1"), (0, 300));
        assert_eq!(pause("s1"), (0, 500));
        assert_eq!(pause("s2"), (0, 0));
    }

    #[test]
    fn leading_pause_is_the_lead_in_of_the_first_segment() {
        let d = parse(&DOC.replace(
            "<chapter id=\"c1\" title=\"Eins\" style=\"thoughtful\">",
            "<chapter id=\"c1\" title=\"Eins\" style=\"thoughtful\"><pause ms=\"700\"/>",
        ))
        .unwrap();
        let segs = segments(&d);
        assert_eq!((segs[0].lead_in_ms, segs[1].lead_in_ms), (700, 0));
    }

    #[test]
    fn spoken_text_applies_aliases_and_the_signature_sees_markup() {
        let segs = segments(&doc());
        let s2 = segs.iter().find(|s| s.id == "s2").unwrap();
        assert_eq!(s2.text, "Hallo Zeh Ell.");
        let s1 = segs.iter().find(|s| s.id == "s1").unwrap();
        assert!(s1.signature.contains("E6:strong"));
        let s4 = segs.iter().find(|s| s.id == "s4").unwrap();
        assert!(s4.signature.contains("S3:200"));
        assert_eq!(s4.text, "Danach.");
    }

    #[test]
    fn base_style_follows_extends() {
        let d = doc();
        assert_eq!(base_standard_style(&d, "hush").unwrap().id, "whispered");
        assert!(style_needs_prompt(&d, "hush"));
        assert!(style_needs_prompt(&d, "shouted"));
        assert!(!style_needs_prompt(&d, "friendly"));
        assert!(!style_needs_prompt(&d, "plain"));
        assert!(base_standard_style(&d, "unknown").is_none());
    }
}
