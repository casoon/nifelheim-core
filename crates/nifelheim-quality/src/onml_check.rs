//! ONML checks before rendering (`O-01` to `O-05`): pure functions over the document. Findings
//! carry element ids and numbers, never text.

use std::collections::BTreeMap;

use nifelheim_onml::{Block, Chapter, Document, Inline, Say, plain_text};

use crate::{
    asr::words,
    check::CheckFinding,
    profile::{CheckProfile, CheckSeverity, Rule, judge_below},
};

/// Whether every role narrates (single narrator reading) or only the profile's narrator roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Narration {
    AllRoles,
    ProfileRoles,
}

fn severity_of(rule: &Rule) -> CheckSeverity {
    rule.severity.unwrap_or(CheckSeverity::Hint)
}

/// Abbreviations that do not end a sentence at their dot (besides single letters).
const ABBREVIATIONS: &[&str] = &[
    "bzw", "usw", "vgl", "ca", "etc", "dr", "prof", "nr", "hr", "fr", "str", "sog", "evtl", "ggf",
];

/// Sentences of `text`: a sentence ends at `.`, `!`, `?` or `…` followed by the end, or by
/// whitespace and then a capital letter, digit, quote or dash. A dot after a single letter or a
/// listed abbreviation ("z. B.", "Dr.") ends nothing (heuristic, ADR 0028).
pub fn count_sentences(text: &str) -> usize {
    let cs: Vec<char> = text.chars().collect();
    let closer = |c: char| {
        matches!(
            c,
            '.' | '!' | '?' | '…' | '"' | '“' | '”' | '«' | '»' | '\'' | ')' | '’' | '‘'
        )
    };
    let (mut n, mut open, mut i) = (0, false, 0);
    while i < cs.len() {
        let c = cs[i];
        if c.is_alphanumeric() {
            open = true;
        }
        if matches!(c, '.' | '!' | '?' | '…') && open {
            let mut j = i + 1;
            while j < cs.len() && closer(cs[j]) {
                j += 1;
            }
            let abbreviation = c == '.' && {
                let mut k = i;
                while k > 0 && cs[k - 1].is_alphanumeric() {
                    k -= 1;
                }
                let word: String = cs[k..i].iter().collect::<String>().to_lowercase();
                word.chars().count() == 1 && word.chars().all(char::is_alphabetic)
                    || ABBREVIATIONS.contains(&word.as_str())
            };
            let ends = !abbreviation
                && match cs.get(j) {
                    None => true,
                    Some(w) if w.is_whitespace() => cs[j..]
                        .iter()
                        .find(|c| !c.is_whitespace())
                        .is_none_or(|nx| {
                            nx.is_uppercase()
                                || nx.is_ascii_digit()
                                || matches!(nx, '"' | '„' | '»' | '«' | '“' | '–' | '—' | '-' | '(')
                        }),
                    Some(_) => false,
                };
            if ends {
                n += 1;
                open = false;
            }
            i = j;
            continue;
        }
        i += 1;
    }
    n + usize::from(open)
}

/// Pauses (ms) of inline content, in order.
fn inline_pauses(content: &[Inline], out: &mut Vec<i64>) {
    for i in content {
        match i {
            Inline::Pause(p) => out.push(p.ms),
            Inline::Em(e) => inline_pauses(&e.content, out),
            Inline::Verse(v) => inline_pauses(&v.content, out),
            Inline::Text(_) | Inline::Pronounce(_) => {}
        }
    }
}

/// The says and pauses of a group of blocks (a scene, or the loose blocks of a chapter).
#[derive(Default)]
struct Group<'a> {
    says: Vec<&'a Say>,
    pauses: Vec<i64>,
    style: Option<&'a str>,
}

fn collect<'a>(blocks: &'a [Block], g: &mut Group<'a>) {
    for b in blocks {
        match b {
            Block::Say(s) => {
                g.says.push(s);
                inline_pauses(&s.content, &mut g.pauses);
            }
            Block::Pause(p) => g.pauses.push(p.ms),
            Block::Scene(s) => collect(&s.blocks, g),
            Block::Heading(_) | Block::Skip(_) | Block::Direction(_) => {}
        }
    }
}

fn all_says<'a>(ch: &'a Chapter) -> Group<'a> {
    let mut g = Group::default();
    collect(&ch.blocks, &mut g);
    g
}

/// `O-01` to `O-05` over `doc`. Findings are ordered by chapter and position.
pub fn check_onml(
    doc: &Document,
    profile: &CheckProfile,
    narration: Narration,
) -> Vec<CheckFinding> {
    let mut out = Vec::new();
    let role_style: BTreeMap<&str, Option<&str>> = doc
        .roles
        .iter()
        .map(|r| (r.id.as_str(), r.default_style.as_deref()))
        .collect();
    for ch in &doc.chapters {
        if let Some(rule) = profile.rule("O-01") {
            o01(ch, rule, profile, narration, &mut out);
        }
        if let Some(rule) = profile.rule("O-02") {
            o02(ch, rule, &mut out);
        }
        if let Some(rule) = profile.rule("O-03") {
            o03(ch, rule, &mut out);
        }
        // Groups for O-04/O-05: each scene, and the blocks of the chapter outside scenes.
        let mut groups: Vec<(String, Group<'_>)> = Vec::new();
        let mut loose = Group {
            style: ch.style.as_deref(),
            ..Group::default()
        };
        for b in &ch.blocks {
            if let Block::Scene(s) = b {
                let mut g = Group {
                    style: s.style.as_deref().or(ch.style.as_deref()),
                    ..Group::default()
                };
                collect(&s.blocks, &mut g);
                groups.push((format!("scene:{}", s.id), g));
            } else {
                collect(std::slice::from_ref(b), &mut loose);
            }
        }
        groups.push((format!("chapter:{}", ch.id), loose));
        for (scope, g) in &groups {
            if let Some(rule) = profile.rule("O-04") {
                o04(scope, g, rule, &role_style, &mut out);
            }
            if let Some(rule) = profile.rule("O-05") {
                o05(scope, g, rule, &mut out);
            }
        }
    }
    out
}

fn o01(
    ch: &Chapter,
    rule: &Rule,
    profile: &CheckProfile,
    n: Narration,
    out: &mut Vec<CheckFinding>,
) {
    let (max_sentences, max_words) = (rule.param("max_sentences"), rule.param("max_words"));
    for s in all_says(ch).says {
        if n == Narration::ProfileRoles && !profile.is_narrator(&s.role) {
            continue;
        }
        let text = plain_text(&s.content);
        let words = words(&text).len() as f64;
        let sentences = count_sentences(&text) as f64;
        let (value, limit) = if words > max_words {
            (words, max_words)
        } else if sentences > max_sentences {
            (sentences, max_sentences)
        } else {
            continue;
        };
        out.push(
            CheckFinding::new("O-01", rule, severity_of(rule), format!("say:{}", s.id))
                .measured(value, limit),
        );
    }
}

fn o02(ch: &Chapter, rule: &Rule, out: &mut Vec<CheckFinding>) {
    let g = all_says(ch);
    let words: usize = g
        .says
        .iter()
        .map(|s| words(&plain_text(&s.content)).len())
        .sum();
    let minutes = words as f64 / rule.param("words_per_minute");
    if minutes < rule.param("min_minutes") {
        return;
    }
    let min_ms = rule.param("min_pause_ms");
    let long = g.pauses.iter().filter(|p| **p as f64 >= min_ms).count();
    let per_minute = long as f64 / minutes;
    if let Some((sev, limit)) = judge_below(rule, per_minute) {
        out.push(
            CheckFinding::new("O-02", rule, sev, format!("chapter:{}", ch.id))
                .measured(per_minute, limit),
        );
    }
}

fn is_long_pause(b: Option<&Block>, min_ms: f64) -> Option<i64> {
    match b {
        Some(Block::Pause(p)) if p.ms as f64 >= min_ms => Some(p.ms),
        _ => None,
    }
}

fn o03(ch: &Chapter, rule: &Rule, out: &mut Vec<CheckFinding>) {
    let min_ms = rule.param("min_pause_ms");
    for (i, b) in ch.blocks.iter().enumerate() {
        let Block::Scene(scene) = b else { continue };
        if i == 0 {
            continue;
        }
        let before = is_long_pause(ch.blocks.get(i - 1), min_ms);
        let end_of_previous = match &ch.blocks[i - 1] {
            Block::Scene(p) => is_long_pause(p.blocks.last(), min_ms),
            _ => None,
        };
        let start = is_long_pause(scene.blocks.first(), min_ms);
        if before.or(end_of_previous).or(start).is_none() {
            out.push(
                CheckFinding::new(
                    "O-03",
                    rule,
                    severity_of(rule),
                    format!("scene:{}", scene.id),
                )
                .measured(0.0, min_ms),
            );
        }
    }
}

fn o04(
    scope: &str,
    g: &Group<'_>,
    rule: &Rule,
    role_style: &BTreeMap<&str, Option<&str>>,
    out: &mut Vec<CheckFinding>,
) {
    if (g.says.len() as f64) < rule.param("min_says") {
        return;
    }
    let mut counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    for s in &g.says {
        let style = s
            .params
            .style
            .as_deref()
            .or(g.style)
            .or_else(|| role_style.get(s.role.as_str()).copied().flatten())
            .unwrap_or("");
        let intensity = s.params.intensity.map_or(String::new(), |i| format!("{i}"));
        *counts.entry((style.to_owned(), intensity)).or_default() += 1;
    }
    let top = counts.values().copied().max().unwrap_or(0);
    let share = top as f64 / g.says.len() as f64;
    let max_share = rule.param("max_share");
    if share > max_share {
        out.push(
            CheckFinding::new("O-04", rule, severity_of(rule), scope).measured(share, max_share),
        );
    }
}

fn o05(scope: &str, g: &Group<'_>, rule: &Rule, out: &mut Vec<CheckFinding>) {
    let min = rule.param("min_pauses");
    if (g.pauses.len() as f64) < min || g.pauses.windows(2).any(|w| w[0] != w[1]) {
        return;
    }
    out.push(
        CheckFinding::new("O-05", rule, severity_of(rule), scope)
            .measured(g.pauses.len() as f64, min),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::Genre;

    fn doc(body: &str) -> Document {
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<book xmlns="urn:opennarration:onml:1" version="1.0" lang="de">
<meta><title>T</title></meta>
<roles><role id="narrator" name="N" default-style="friendly"/><role id="oren" name="O"/></roles>
<body><chapter id="c1" title="K">{body}</chapter></body></book>"#
        );
        nifelheim_onml::parse(&xml).unwrap_or_else(|d| panic!("fixture invalid: {d:?}"))
    }

    fn rules(d: &Document, genre: Genre, n: Narration) -> Vec<(String, String)> {
        check_onml(d, &CheckProfile::default_for(genre), n)
            .into_iter()
            .map(|f| (f.rule, f.scope))
            .collect()
    }

    #[test]
    fn sentences_are_counted_by_the_heuristic() {
        assert_eq!(count_sentences("Ein Satz."), 1);
        assert_eq!(count_sentences("Eins. Zwei! Drei?"), 3);
        assert_eq!(count_sentences("Ohne Punkt"), 1);
        assert_eq!(count_sentences(""), 0);
        assert_eq!(count_sentences("Es war um 8.12 Uhr. Dann ging er."), 2);
        assert_eq!(count_sentences("Das ist z. B. so. Gut."), 2);
        assert_eq!(count_sentences("Dr. Müller kam. Er ging."), 2);
        assert_eq!(count_sentences("„Komm her!“ Er kam."), 2);
        assert_eq!(count_sentences("Und dann ... war Stille."), 1);
    }

    #[test]
    fn o01_flags_long_narrator_says_only() {
        let long = "Eins zwei drei. Vier fünf sechs. Sieben acht neun.";
        let d = doc(&format!(
            r#"<say id="a" role="narrator">{long}</say>
               <say id="b" role="narrator">Kurz. Zwei.</say>
               <say id="c" role="oren">{long}</say>"#
        ));
        assert_eq!(
            rules(&d, Genre::Drama, Narration::ProfileRoles),
            vec![("O-01".into(), "say:a".into())]
        );
        // In a single narrator reading every role narrates.
        let hits = rules(&d, Genre::Reading, Narration::AllRoles);
        assert!(hits.contains(&("O-01".into(), "say:c".into())));
        let words36 = vec!["wort"; 36].join(" ");
        let d = doc(&format!(r#"<say id="a" role="narrator">{words36}</say>"#));
        let f = check_onml(
            &d,
            &CheckProfile::default_for(Genre::Drama),
            Narration::ProfileRoles,
        );
        assert_eq!((f[0].value, f[0].limit), (Some(36.0), Some(35.0)));
        assert_eq!(f[0].severity, CheckSeverity::Hint);
    }

    #[test]
    fn o02_counts_long_pauses_per_estimated_minute() {
        // 250 words at 125 words per minute: two minutes.
        let words = vec!["wort"; 250].join(" ");
        let body = |pauses: &str| doc(&format!(r#"<say id="a" role="oren">{words}</say>{pauses}"#));
        let f = |d: &Document| {
            check_onml(
                d,
                &CheckProfile::default_for(Genre::Reading),
                Narration::AllRoles,
            )
            .into_iter()
            .filter(|f| f.rule == "O-02")
            .collect::<Vec<_>>()
        };
        let none = f(&body(""));
        assert_eq!(none.len(), 1);
        assert_eq!(none[0].value, Some(0.0));
        assert_eq!(none[0].limit, Some(4.0));
        assert_eq!(none[0].scope, "chapter:c1");
        // Eight pauses of 700 ms in two minutes: 4 per minute, no finding.
        let eight = "<pause ms=\"700\"/>".repeat(8);
        assert!(f(&body(&eight)).is_empty());
        // Shorter pauses do not count.
        let short = "<pause ms=\"699\"/>".repeat(8);
        assert_eq!(f(&body(&short)).len(), 1);
        // Under a minute of text nothing is estimated.
        let d = doc(r#"<say id="a" role="oren">Kurz.</say>"#);
        assert!(f(&d).is_empty());
    }

    #[test]
    fn o03_wants_a_long_pause_between_scenes() {
        let scene = |id: &str, extra: &str| {
            format!(r#"<scene id="{id}">{extra}<say id="s{id}" role="oren">Text.</say></scene>"#)
        };
        let none = doc(&format!("{}{}", scene("x1", ""), scene("x2", "")));
        let hits = rules(&none, Genre::Reading, Narration::AllRoles);
        assert!(hits.contains(&("O-03".into(), "scene:x2".into())));
        assert!(!hits.iter().any(|h| h.1 == "scene:x1"));
        let between = doc(&format!(
            r#"{}<pause ms="900"/>{}"#,
            scene("x1", ""),
            scene("x2", "")
        ));
        assert!(
            !rules(&between, Genre::Reading, Narration::AllRoles)
                .iter()
                .any(|h| h.0 == "O-03")
        );
        let inside = doc(&format!(
            "{}{}",
            scene("x1", ""),
            scene("x2", r#"<pause ms="1200"/>"#)
        ));
        assert!(
            !rules(&inside, Genre::Reading, Narration::AllRoles)
                .iter()
                .any(|h| h.0 == "O-03")
        );
        let too_short = doc(&format!(
            r#"{}<pause ms="899"/>{}"#,
            scene("x1", ""),
            scene("x2", "")
        ));
        assert!(
            rules(&too_short, Genre::Reading, Narration::AllRoles)
                .iter()
                .any(|h| h.0 == "O-03")
        );
    }

    #[test]
    fn o04_flags_a_scene_with_one_style() {
        let says = (0..7)
            .map(|i| format!(r#"<say id="s{i}" role="oren">Text.</say>"#))
            .collect::<String>();
        let d = doc(&format!(r#"<scene id="sc">{says}</scene>"#));
        let hits = rules(&d, Genre::Reading, Narration::AllRoles);
        assert!(hits.contains(&("O-04".into(), "scene:sc".into())));
        // Two of seven in another style: 5/7 = 71 %, under 80 %.
        let mixed = (0..7)
            .map(|i| {
                let style = if i < 2 { r#" style="whispered""# } else { "" };
                format!(r#"<say id="s{i}" role="oren"{style}>Text.</say>"#)
            })
            .collect::<String>();
        let d = doc(&format!(r#"<scene id="sc">{mixed}</scene>"#));
        assert!(
            !rules(&d, Genre::Reading, Narration::AllRoles)
                .iter()
                .any(|h| h.0 == "O-04")
        );
        // Fewer than six says: no statistic.
        let few = doc(r#"<scene id="sc"><say id="a" role="oren">T.</say></scene>"#);
        assert!(
            !rules(&few, Genre::Reading, Narration::AllRoles)
                .iter()
                .any(|h| h.0 == "O-04")
        );
    }

    #[test]
    fn o05_flags_pauses_that_are_all_equal() {
        let body = |ms: [u32; 3]| {
            let p = ms
                .iter()
                .map(|m| format!(r#"<pause ms="{m}"/>"#))
                .collect::<String>();
            doc(&format!(
                r#"<scene id="sc"><say id="a" role="oren">T.</say>{p}</scene>"#
            ))
        };
        let hits = rules(&body([500, 500, 500]), Genre::Reading, Narration::AllRoles);
        assert!(hits.contains(&("O-05".into(), "scene:sc".into())));
        let hits = rules(&body([500, 600, 500]), Genre::Reading, Narration::AllRoles);
        assert!(!hits.iter().any(|h| h.0 == "O-05"));
    }

    #[test]
    fn findings_carry_ids_and_numbers_but_no_text() {
        let secret = "GEHEIMERSATZ";
        let long = format!("{secret} eins zwei drei. Vier fünf sechs. Sieben acht neun.");
        let d = doc(&format!(r#"<say id="a" role="narrator">{long}</say>"#));
        let f = check_onml(
            &d,
            &CheckProfile::default_for(Genre::Drama),
            Narration::ProfileRoles,
        );
        assert!(!f.is_empty());
        assert!(!serde_json::to_string(&f).unwrap().contains(secret));
    }

    #[test]
    fn a_disabled_rule_does_not_run() {
        let d = doc(r#"<say id="a" role="narrator">Eins. Zwei. Drei.</say>"#);
        let p =
            CheckProfile::load(&[r#"{"rules":{"O-01":{"enabled":false}}}"#], Genre::Drama).unwrap();
        assert!(
            check_onml(&d, &p, Narration::ProfileRoles)
                .iter()
                .all(|f| f.rule != "O-01")
        );
    }
}
