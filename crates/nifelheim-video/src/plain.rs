//! Plain-text import (`DUB-03`): text or Markdown without time marks becomes script lines. The
//! text is cut into sentences, the sentences are laid over the video in proportion to their
//! length. That distribution is a heuristic, not a fit to the picture: for a real fit each
//! segment needs a start taken from the video (`edit timing`). Once every sentence is spoken,
//! [`VideoProject::fit_to_takes`] lays the windows out again by the measured length of the speech.
//!
//! Rules: lines starting with `#` are ignored (and end a paragraph), blank lines separate
//! paragraphs, a sentence never reaches over a paragraph. Inline code (`` `x` ``) and fenced
//! code blocks are skipped or spoken as written, as asked ([`CodeMode`]); nothing else is
//! interpreted or removed.

use serde::Serialize;

use crate::{
    VideoError, VideoProject,
    budget::need_in,
    codes,
    model::{MAX_SEGMENT_CHARS, MAX_SEGMENTS},
    script::{MAX_SCRIPT_BYTES, ScriptLine},
    text::spoken_text,
};

/// Default lead-in before the first and tail after the last sentence.
pub const DEFAULT_LEAD_IN_MS: u64 = 1000;
pub const DEFAULT_TAIL_MS: u64 = 1000;

/// What happens with code in the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeMode {
    /// Code is not spoken; the import says how much was left out (`code_skipped`).
    #[default]
    Skip,
    /// The code text is spoken as it stands (backticks removed).
    Speak,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextOptions {
    pub lead_in_ms: u64,
    pub tail_ms: u64,
    pub code: CodeMode,
}

impl Default for TextOptions {
    fn default() -> Self {
        Self {
            lead_in_ms: DEFAULT_LEAD_IN_MS,
            tail_ms: DEFAULT_TAIL_MS,
            code: CodeMode::Skip,
        }
    }
}

/// Something the import did that the person should know about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextWarning {
    pub code: &'static str,
    pub count: usize,
}

/// How the times were made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimingNote {
    pub method: &'static str,
    /// Always true: the distribution is an estimate by length, not a fit to the picture.
    pub heuristic: bool,
    pub lead_in_ms: u64,
    pub tail_ms: u64,
    pub hint: &'static str,
}

pub const TIMING_HINT: &str = "times are distributed by character count over the video (a heuristic); place segments on scenes with `nifelheim video edit timing`";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextImport {
    pub lines: Vec<ScriptLine>,
    pub warnings: Vec<TextWarning>,
    pub timing: TimingNote,
}

/// Abbreviations (lower case, with their dots) that do not end a sentence. German and English.
const ABBREVIATIONS: &[&str] = &[
    "abb.", "abs.", "al.", "allg.", "anm.", "approx.", "bd.", "bes.", "bsp.", "bzw.", "ca.", "cf.",
    "co.", "dr.", "dt.", "engl.", "etc.", "evtl.", "ff.", "fig.", "ggf.", "hrsg.", "inc.", "inkl.",
    "jr.", "jh.", "kap.", "ltd.", "max.", "mio.", "mr.", "mrd.", "mrs.", "ms.", "min.", "nr.",
    "no.", "prof.", "pp.", "resp.", "sog.", "sr.", "st.", "str.", "tel.", "tsd.", "usw.", "vgl.",
    "vol.", "vs.", "zzgl.", "usf.", "ders.", "dies.", "ebd.", "gem.", "geb.", "bzgl.", "bez.",
    "fa.", "hr.", "hl.", "ing.", "mag.", "dipl.", "sen.",
];

const MONTHS: &[&str] = &[
    "januar",
    "februar",
    "märz",
    "april",
    "mai",
    "juni",
    "juli",
    "august",
    "september",
    "oktober",
    "november",
    "dezember",
    "jan",
    "feb",
    "mär",
    "apr",
    "jun",
    "jul",
    "aug",
    "sep",
    "okt",
    "nov",
    "dez",
];

const CLOSERS: &[char] = &['"', '\'', ')', ']', '»', '«', '“', '”', '‘', '’', '›', '‹'];
const OPENERS: &[char] = &['"', '\'', '(', '[', '»', '«', '“', '„', '‘', '‚', '›', '‹'];

fn strip_closers(t: &str) -> &str {
    t.trim_end_matches(CLOSERS)
}

fn single_letter_dot(t: &str) -> bool {
    let mut c = t.chars();
    matches!((c.next(), c.next(), c.next()), (Some(l), Some('.'), None) if l.is_alphabetic())
}

/// `z.B.`, `d.h.`, `i.d.R.`: letters separated by dots, no space.
fn dotted_abbreviation(t: &str) -> bool {
    let t = t.trim_start_matches(OPENERS);
    t.ends_with('.')
        && t[..t.len() - 1].contains('.')
        && t[..t.len() - 1]
            .split('.')
            .all(|p| !p.is_empty() && p.chars().count() <= 2 && p.chars().all(char::is_alphabetic))
}

/// Whether the token (ending in `.`) is an abbreviation or an ordinal, not the end of a
/// sentence.
fn dot_is_not_an_end(token: &str, next: &str) -> bool {
    let t = strip_closers(token);
    let lower = t.trim_start_matches(OPENERS).to_lowercase();
    if ABBREVIATIONS.contains(&lower.as_str()) || dotted_abbreviation(t) {
        return true;
    }
    // Spaced abbreviations such as `z. B.` and initials such as `J. Seidel`: a single letter.
    if single_letter_dot(t.trim_start_matches(OPENERS)) {
        return true;
    }
    // An ordinal (`3. Mai`, `den 3. und`): digits, then a month or a lower-case word.
    let digits = t.trim_start_matches(OPENERS).trim_end_matches('.');
    if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
        let n = next.trim_start_matches(OPENERS);
        let word: String = n.chars().take_while(|c| c.is_alphabetic()).collect();
        return n.chars().next().is_some_and(char::is_lowercase)
            || MONTHS.contains(&word.to_lowercase().as_str());
    }
    false
}

fn ends_sentence(token: &str, next: Option<&str>) -> bool {
    let t = strip_closers(token);
    let Some(last) = t.chars().last() else {
        return false;
    };
    match last {
        '!' | '?' => true,
        '…' => next.is_none_or(starts_sentence),
        '.' => match next {
            None => true,
            Some(n) => starts_sentence(n) && !dot_is_not_an_end(token, n),
        },
        _ => false,
    }
}

/// A new sentence starts with an upper-case letter, a digit or a symbol, not with a lower-case
/// word.
fn starts_sentence(next: &str) -> bool {
    let inner = next.trim_start_matches(OPENERS);
    match inner.chars().next() {
        Some(c) => c.is_uppercase() || c.is_numeric() || !c.is_alphabetic(),
        None => true,
    }
}

/// Cuts a paragraph into sentences. A full stop does not end a sentence after an abbreviation
/// (`z. B.`, `bzw.`, `Dr.`, `e.g.`), an initial or an ordinal number (`3. Mai`), and not before a
/// lower-case word. `!` and `?` always do.
pub fn split_sentences(paragraph: &str) -> Vec<String> {
    let tokens: Vec<&str> = paragraph.split_whitespace().collect();
    let mut out = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for (i, tok) in tokens.iter().enumerate() {
        current.push(tok);
        if ends_sentence(tok, tokens.get(i + 1).copied()) {
            out.push(current.join(" "));
            current.clear();
        }
    }
    if !current.is_empty() {
        out.push(current.join(" "));
    }
    out
}

/// Handles the code of one paragraph. Returns the text and the number of code spans.
fn handle_code(
    paragraph: &str,
    mode: CodeMode,
    line: usize,
) -> Result<(String, usize), VideoError> {
    let mut out = String::new();
    let mut spans = 0;
    let mut rest = paragraph;
    while let Some(open) = rest.find('`') {
        out.push_str(&rest[..open]);
        let ticks = rest[open..].chars().take_while(|c| *c == '`').count();
        let fence = "`".repeat(ticks);
        let body = &rest[open + ticks..];
        let close = body.find(&fence).ok_or_else(|| {
            VideoError::invalid(codes::SCRIPT_INVALID).at_line(line, "unbalanced_backtick")
        })?;
        spans += 1;
        out.push(' ');
        if mode == CodeMode::Speak {
            out.push_str(body[..close].trim());
            out.push(' ');
        }
        rest = &body[close + ticks..];
    }
    out.push_str(rest);
    Ok((out, spans))
}

/// Closes up the space a removed span leaves before punctuation.
fn tidy(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::with_capacity(joined.len());
    let mut chars = joined.chars().peekable();
    while let Some(c) = chars.next() {
        if c == ' '
            && chars
                .peek()
                .is_some_and(|n| matches!(n, ',' | '.' | ';' | ':' | '!' | '?'))
        {
            continue;
        }
        out.push(c);
    }
    out
}

struct Paragraph {
    line: usize,
    text: String,
}

/// Paragraphs of the file with the line each starts at. A fenced code block (```` ``` ````) is a
/// paragraph of its own, wrapped in four ticks so that [`handle_code`] treats it as code.
fn paragraphs(input: &str) -> Result<Vec<Paragraph>, VideoError> {
    let mut out: Vec<Paragraph> = Vec::new();
    let mut cur: Option<Paragraph> = None;
    let mut fence: Option<(usize, String)> = None;
    let flush = |cur: &mut Option<Paragraph>, out: &mut Vec<Paragraph>| {
        if let Some(p) = cur.take() {
            out.push(p);
        }
    };
    for (idx, raw) in input.replace("\r\n", "\n").lines().enumerate() {
        let no = idx + 1;
        let line = raw.trim();
        if let Some((_, body)) = fence.as_mut() {
            if line.starts_with("```") {
                let (start, body) = fence.take().expect("open fence");
                out.push(Paragraph {
                    line: start,
                    text: format!("````{}````", body.replace('`', "'")),
                });
            } else {
                body.push_str(line);
                body.push(' ');
            }
            continue;
        }
        if line.starts_with("```") {
            flush(&mut cur, &mut out);
            fence = Some((no, String::new()));
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            flush(&mut cur, &mut out);
            continue;
        }
        match cur.as_mut() {
            Some(p) => {
                p.text.push(' ');
                p.text.push_str(line);
            }
            None => {
                cur = Some(Paragraph {
                    line: no,
                    text: line.to_owned(),
                })
            }
        }
    }
    if let Some((start, _)) = fence {
        return Err(
            VideoError::invalid(codes::SCRIPT_INVALID).at_line(start, "unclosed_code_block")
        );
    }
    flush(&mut cur, &mut out);
    Ok(out)
}

/// Script lines from plain text, laid over a video of `duration_ms`. Sentence `n` of paragraph
/// `p` gets the scene id `p<PP>-s<NN>`; the first starts at the lead-in, the last ends `tail`
/// before the end of the video, each ends where the next starts. The share of the time is the
/// share of the spoken characters. Deterministic.
pub fn lines_from_text(
    input: &str,
    duration_ms: u64,
    options: &TextOptions,
) -> Result<TextImport, VideoError> {
    if input.len() > MAX_SCRIPT_BYTES {
        return Err(VideoError::invalid(codes::SCRIPT_TOO_LARGE));
    }
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut sentences: Vec<(String, String)> = Vec::new();
    let mut code_spans = 0;
    for (pi, para) in paragraphs(input)?.into_iter().enumerate() {
        if para.text.chars().any(char::is_control) {
            return Err(
                VideoError::invalid(codes::SCRIPT_INVALID).at_line(para.line, "control_character")
            );
        }
        let (text, spans) = handle_code(&para.text, options.code, para.line)?;
        code_spans += spans;
        for (si, s) in split_sentences(&tidy(&text)).into_iter().enumerate() {
            if spoken_text(&s).is_empty() {
                continue;
            }
            if s.chars().count() > MAX_SEGMENT_CHARS {
                return Err(
                    VideoError::invalid(codes::SCRIPT_INVALID).at_line(para.line, "text_too_long")
                );
            }
            sentences.push((format!("p{:02}-s{:02}", pi + 1, si + 1), s));
        }
    }
    if sentences.is_empty() {
        return Err(VideoError::invalid(codes::SCRIPT_INVALID).at_entry(0, "no_text"));
    }
    if sentences.len() > MAX_SEGMENTS {
        return Err(VideoError::invalid(codes::SCRIPT_TOO_LARGE));
    }
    let end = duration_ms.saturating_sub(options.tail_ms);
    let span = end.saturating_sub(options.lead_in_ms);
    if end <= options.lead_in_ms || span < sentences.len() as u64 {
        return Err(VideoError::invalid(codes::INVALID_TIME).at_entry(0, "no_room_for_speech"));
    }
    let weights: Vec<u64> = sentences
        .iter()
        .map(|(_, s)| (spoken_text(s).chars().count() as u64).max(1))
        .collect();
    let total: u64 = weights.iter().sum();
    let n = sentences.len();
    let mut lines = Vec::with_capacity(n);
    let mut done = 0u64;
    let mut start = options.lead_in_ms;
    for (i, ((scene, text), w)) in sentences.into_iter().zip(&weights).enumerate() {
        done += w;
        // Floor division keeps every boundary a whole millisecond and the sequence monotone;
        // the last one is the end exactly. A window never shrinks below 1 ms.
        let stop = if i + 1 == n {
            end
        } else {
            let at = options.lead_in_ms
                + (u128::from(span) * u128::from(done) / u128::from(total)) as u64;
            at.max(start + 1).min(end - (n - 1 - i) as u64)
        };
        lines.push(ScriptLine {
            start_ms: start,
            end_ms: Some(stop),
            speaker: None,
            scene: Some(scene),
            text,
        });
        start = stop;
    }
    let mut warnings = Vec::new();
    if code_spans > 0 && options.code == CodeMode::Skip {
        warnings.push(TextWarning {
            code: "code_skipped",
            count: code_spans,
        });
    }
    Ok(TextImport {
        lines,
        warnings,
        timing: TimingNote {
            method: "proportional_chars",
            heuristic: true,
            lead_in_ms: options.lead_in_ms,
            tail_ms: options.tail_ms,
            hint: TIMING_HINT,
        },
    })
}

/// How [`VideoProject::fit_to_takes`] laid out a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeFit {
    /// Sum of the measured speech (with its retiming) of all segments.
    pub speech_ms: u64,
    /// Time between the start of the first and the end of the last window.
    pub span_ms: u64,
}

impl TakeFit {
    /// The speech fits the span; every window then holds its take.
    pub fn fits(&self) -> bool {
        self.speech_ms <= self.span_ms
    }
}

impl VideoProject {
    /// Lays the windows of a track out again by the measured length of each take (with its
    /// retiming), between the start of the first and the end of the last window: if the speech
    /// fits, every window is its take plus an equal share of the time left over; if not, the
    /// windows shrink in proportion, so the overlength is spread instead of falling on one
    /// segment. Meant for a track just made from plain text, whose times are only an estimate by
    /// character count: it moves every segment, also one fixed by hand. `None` (and nothing
    /// changes) unless every segment has a current take. Deterministic.
    pub fn fit_to_takes(&mut self, language: &str) -> Result<Option<TakeFit>, VideoError> {
        let t = self.track(language)?;
        let (Some(first), Some(last)) = (t.segments.first(), t.segments.last()) else {
            return Ok(None);
        };
        let (from, to) = (first.start_ms, last.target_end_ms);
        let mut needs = Vec::with_capacity(t.segments.len());
        for s in &t.segments {
            if s.valid_take(t).is_none() {
                return Ok(None);
            }
            needs.push(need_in(s, t, &self.settings).with_retime(s.retime.as_ref()));
        }
        let span = to.saturating_sub(from);
        let speech: u64 = needs.iter().sum();
        let n = needs.len() as u64;
        if span < n {
            return Ok(None);
        }
        let mut ends = Vec::with_capacity(needs.len());
        let mut done = 0u64;
        for (i, need) in needs.iter().enumerate() {
            done += need;
            let k = i as u64 + 1;
            let at = if k == n {
                to
            } else if speech <= span {
                from + done + (span - speech) * k / n
            } else {
                from + (u128::from(span) * u128::from(done) / u128::from(speech.max(1))) as u64
            };
            ends.push(at);
        }
        let mut start = from;
        let track = self.track_mut(language)?;
        for (i, (seg, end)) in track.segments.iter_mut().zip(ends).enumerate() {
            // Every window keeps at least 1 ms and room for the ones after it.
            let end = end.max(start + 1).min(to - (n - 1 - i as u64));
            seg.start_ms = start;
            seg.target_end_ms = end;
            start = end;
        }
        self.changed();
        Ok(Some(TakeFit {
            speech_ms: speech,
            span_ms: span,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(t: &str) -> Vec<String> {
        split_sentences(t)
    }

    #[test]
    fn german_abbreviations_do_not_end_a_sentence() {
        assert_eq!(
            s(
                "Das gilt z. B. für Rust, bzw. für Go. Dr. Müller sieht es anders. Er kam am 3. Mai an. Ende!"
            ),
            [
                "Das gilt z. B. für Rust, bzw. für Go.",
                "Dr. Müller sieht es anders.",
                "Er kam am 3. Mai an.",
                "Ende!"
            ]
        );
        assert_eq!(
            s("Das ist, d.h. so. Und u. a. das. Ca. 20 Minuten."),
            ["Das ist, d.h. so.", "Und u. a. das.", "Ca. 20 Minuten."]
        );
    }

    #[test]
    fn english_abbreviations_do_not_end_a_sentence() {
        assert_eq!(
            s(
                "Use tools, e.g. git, i.e. Git. Mr. Smith agrees, etc. and moves on. Is it done? Yes."
            ),
            [
                "Use tools, e.g. git, i.e. Git.",
                "Mr. Smith agrees, etc. and moves on.",
                "Is it done?",
                "Yes."
            ]
        );
    }

    #[test]
    fn quotes_ellipsis_and_lower_case_follow_the_rules() {
        assert_eq!(
            s("Er sagte: \"Fertig.\" Dann ging er. Version 2.0 ist da. dann nicht… Aber doch."),
            [
                "Er sagte: \"Fertig.\"",
                "Dann ging er.",
                "Version 2.0 ist da. dann nicht…",
                "Aber doch."
            ]
        );
    }

    #[test]
    fn times_are_deterministic_monotone_and_inside_the_window() {
        let text = "# Titel\n\nErster Satz hier. Zweiter, etwas längerer Satz folgt jetzt.\nUnd noch einer!\n\nNeuer Absatz.\n";
        let a = lines_from_text(text, 20_000, &TextOptions::default()).unwrap();
        let b = lines_from_text(text, 20_000, &TextOptions::default()).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.lines.len(), 4);
        assert_eq!(a.lines[0].start_ms, 1_000);
        assert_eq!(a.lines.last().unwrap().end_ms, Some(19_000));
        for w in a.lines.windows(2) {
            assert_eq!(w[0].end_ms, Some(w[1].start_ms));
            assert!(w[0].start_ms < w[1].start_ms);
        }
        assert_eq!(a.lines[3].scene.as_deref(), Some("p02-s01"));
        assert!(a.timing.heuristic);
        let len = |i: usize| a.lines[i].end_ms.unwrap() - a.lines[i].start_ms;
        assert!(len(1) > len(0));
    }

    #[test]
    fn tight_windows_stay_monotone() {
        let text = "Eins. Zwei. Drei. Vier. Fünf.";
        let t = lines_from_text(text, 2_007, &TextOptions::default()).unwrap();
        let mut prev = 1_000;
        for l in &t.lines {
            assert_eq!(l.start_ms, prev);
            assert!(l.end_ms.unwrap() > prev);
            prev = l.end_ms.unwrap();
        }
        assert_eq!(prev, 1_007);
    }

    #[test]
    fn code_is_skipped_with_a_warning_or_spoken_as_asked() {
        let text = "Gib `npm install` ein. Dann geht es los.\n\n```sh\nnpm run dev\n```\n";
        let skip = lines_from_text(text, 10_000, &TextOptions::default()).unwrap();
        assert_eq!(skip.lines[0].text, "Gib ein.");
        assert_eq!(skip.lines.len(), 2);
        assert_eq!(
            skip.warnings,
            [TextWarning {
                code: "code_skipped",
                count: 2
            }]
        );
        let speak = lines_from_text(
            text,
            10_000,
            &TextOptions {
                code: CodeMode::Speak,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(speak.lines[0].text, "Gib npm install ein.");
        assert_eq!(speak.lines.last().unwrap().text, "npm run dev");
        assert!(speak.warnings.is_empty());
    }

    #[test]
    fn broken_input_names_line_and_reason() {
        let e = lines_from_text(
            "Ok.\n\nKaputt `code ohne Ende.",
            10_000,
            &Default::default(),
        )
        .unwrap_err();
        assert_eq!(e.code(), codes::SCRIPT_INVALID);
        let d = e.detail().unwrap();
        assert_eq!(
            (d.line, d.reason.as_deref()),
            (Some(3), Some("unbalanced_backtick"))
        );
        let e = lines_from_text("# nur Titel\n", 10_000, &Default::default()).unwrap_err();
        assert_eq!(e.detail().unwrap().reason.as_deref(), Some("no_text"));
        let e = lines_from_text("Text.", 1_500, &Default::default()).unwrap_err();
        assert_eq!(e.code(), codes::INVALID_TIME);
    }
}
