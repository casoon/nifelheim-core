//! SRT and WebVTT export of a transcript (`ASR-03`) and the matching parsers.
//!
//! The export refuses a transcript that is not valid (monotone, inside the source duration):
//! a subtitle file from this module is monotone and ends inside the source by construction.
//! The parsers exist as an independent check (a written file is read back and compared) and
//! for importing existing cues.

use serde::Serialize;

use crate::{EditCode, TranscriptDoc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleFormat {
    Srt,
    Vtt,
}

impl SubtitleFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Srt => "srt",
            Self::Vtt => "vtt",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubtitleError {
    /// The transcript is not valid; the first finding says why.
    #[error("transcript is not valid: {}", .0.as_str())]
    Invalid(EditCode),
    #[error("subtitle file is malformed: {0}")]
    Malformed(&'static str),
}

/// One subtitle cue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Cue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// Lines trimmed, blank lines dropped (a blank line would end the cue in both formats).
fn cue_text(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn stamp(ms: u64, sep: char) -> String {
    let (h, rest) = (ms / 3_600_000, ms % 3_600_000);
    format!(
        "{h:02}:{:02}:{:02}{sep}{:03}",
        rest / 60_000,
        rest % 60_000 / 1000,
        rest % 1000
    )
}

fn escape_vtt(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn unescape_vtt(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// The subtitle file of `doc`.
pub fn export(doc: &TranscriptDoc, format: SubtitleFormat) -> Result<String, SubtitleError> {
    if let Some(f) = doc.validate().first() {
        return Err(SubtitleError::Invalid(f.code));
    }
    let mut out = String::new();
    if format == SubtitleFormat::Vtt {
        out.push_str("WEBVTT\n\n");
    }
    for (i, s) in doc.segments.iter().enumerate() {
        let text = cue_text(&s.text);
        match format {
            SubtitleFormat::Srt => {
                out.push_str(&format!(
                    "{}\n{} --> {}\n{}\n\n",
                    i + 1,
                    stamp(s.start_ms, ','),
                    stamp(s.end_ms, ','),
                    text
                ));
            }
            SubtitleFormat::Vtt => {
                out.push_str(&format!(
                    "{} --> {}\n{}\n\n",
                    stamp(s.start_ms, '.'),
                    stamp(s.end_ms, '.'),
                    escape_vtt(&text)
                ));
            }
        }
    }
    Ok(out)
}

fn parse_stamp(s: &str, sep: char) -> Option<u64> {
    let (hms, ms) = s.split_once(sep)?;
    if ms.len() != 3 || !ms.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let parts: Vec<&str> = hms.split(':').collect();
    let (h, m, sec) = match parts[..] {
        [h, m, s] => (h, m, s),
        // WebVTT may leave out the hours.
        [m, s] if sep == '.' => ("0", m, s),
        _ => return None,
    };
    let num = |t: &str, width: usize| -> Option<u64> {
        (t.len() >= width && t.bytes().all(|b| b.is_ascii_digit()))
            .then(|| t.parse().ok())
            .flatten()
    };
    let (h, m, sec) = (num(h, 1)?, num(m, 2)?, num(sec, 2)?);
    if m > 59 || sec > 59 {
        return None;
    }
    h.checked_mul(3_600_000)?
        .checked_add(m * 60_000 + sec * 1000 + ms.parse::<u64>().ok()?)
}

fn parse_timing(line: &str, sep: char) -> Result<(u64, u64), SubtitleError> {
    let bad = SubtitleError::Malformed("timing line");
    let (a, rest) = line.split_once(" --> ").ok_or_else(|| bad.clone())?;
    // WebVTT allows cue settings after the end time.
    let b = rest.split_whitespace().next().ok_or_else(|| bad.clone())?;
    let (a, b) = (
        parse_stamp(a.trim(), sep).ok_or_else(|| bad.clone())?,
        parse_stamp(b, sep).ok_or(bad)?,
    );
    Ok((a, b))
}

/// Parses an SRT file. Cue numbers must count up from 1.
pub fn parse_srt(input: &str) -> Result<Vec<Cue>, SubtitleError> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut cues = Vec::new();
    for block in blocks(input) {
        let mut lines = block.lines();
        let number: usize = lines
            .next()
            .and_then(|l| l.trim().parse().ok())
            .ok_or(SubtitleError::Malformed("cue number"))?;
        if number != cues.len() + 1 {
            return Err(SubtitleError::Malformed("cue numbering"));
        }
        let (start_ms, end_ms) = parse_timing(
            lines
                .next()
                .ok_or(SubtitleError::Malformed("timing line"))?,
            ',',
        )?;
        let text = lines.collect::<Vec<_>>().join("\n");
        cues.push(Cue {
            start_ms,
            end_ms,
            text,
        });
    }
    Ok(cues)
}

/// Parses a WebVTT file (cue identifiers, `NOTE` blocks and cue settings are accepted).
pub fn parse_vtt(input: &str) -> Result<Vec<Cue>, SubtitleError> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut all = blocks(input).into_iter();
    let head = all.next().ok_or(SubtitleError::Malformed("header"))?;
    if !(head == "WEBVTT" || head.starts_with("WEBVTT ") || head.starts_with("WEBVTT\n")) {
        return Err(SubtitleError::Malformed("header"));
    }
    let mut cues = Vec::new();
    for block in all {
        if block.starts_with("NOTE") {
            continue;
        }
        let mut lines = block.lines().peekable();
        if lines.peek().is_some_and(|l| !l.contains("-->")) {
            lines.next(); // cue identifier
        }
        let (start_ms, end_ms) = parse_timing(
            lines
                .next()
                .ok_or(SubtitleError::Malformed("timing line"))?,
            '.',
        )?;
        let text = unescape_vtt(&lines.collect::<Vec<_>>().join("\n"));
        cues.push(Cue {
            start_ms,
            end_ms,
            text,
        });
    }
    Ok(cues)
}

/// Blocks separated by blank lines (CRLF accepted).
fn blocks(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    for line in input.replace("\r\n", "\n").split('\n') {
        if line.trim().is_empty() {
            if !cur.is_empty() {
                out.push(cur.join("\n"));
                cur.clear();
            }
        } else {
            cur.push(line.to_owned());
        }
    }
    if !cur.is_empty() {
        out.push(cur.join("\n"));
    }
    out
}

/// What a check of a cue list against a source found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CueProblem {
    pub code: &'static str,
    pub cue: usize,
}

/// Independent check of cues: every cue has a length, starts at or after the previous end and
/// ends inside the source (`ASR-03`).
pub fn check_cues(cues: &[Cue], duration_ms: u64) -> Vec<CueProblem> {
    let mut out = Vec::new();
    let mut prev_end = 0;
    for (i, c) in cues.iter().enumerate() {
        if c.end_ms <= c.start_ms {
            out.push(CueProblem {
                code: "invalid_time",
                cue: i,
            });
        }
        if c.start_ms < prev_end {
            out.push(CueProblem {
                code: "overlap",
                cue: i,
            });
        }
        if c.end_ms > duration_ms {
            out.push(CueProblem {
                code: "beyond_source",
                cue: i,
            });
        }
        prev_end = prev_end.max(c.end_ms);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DocSegment, TRANSCRIPT_DOC_VERSION};

    fn doc(segs: &[(u64, u64, &str)]) -> TranscriptDoc {
        TranscriptDoc {
            version: TRANSCRIPT_DOC_VERSION,
            revision: 0,
            duration_ms: 3_700_000,
            detected_language: "de".into(),
            language_override: None,
            segments: segs
                .iter()
                .map(|(s, e, t)| DocSegment {
                    start_ms: *s,
                    end_ms: *e,
                    text: (*t).into(),
                    speaker: None,
                })
                .collect(),
        }
    }

    #[test]
    fn srt_has_the_exact_layout() {
        let d = doc(&[(0, 1_500, "Hallo"), (3_600_000, 3_661_007, "zwei\nzeilen")]);
        assert_eq!(
            export(&d, SubtitleFormat::Srt).unwrap(),
            "1\n00:00:00,000 --> 00:00:01,500\nHallo\n\n2\n01:00:00,000 --> 01:01:01,007\nzwei\nzeilen\n\n"
        );
    }

    #[test]
    fn vtt_has_a_header_dots_and_escapes() {
        let d = doc(&[(0, 1_500, "a < b & c > d")]);
        assert_eq!(
            export(&d, SubtitleFormat::Vtt).unwrap(),
            "WEBVTT\n\n00:00:00.000 --> 00:00:01.500\na &lt; b &amp; c &gt; d\n\n"
        );
    }

    #[test]
    fn both_formats_read_back_to_the_same_cues() {
        let d = doc(&[
            (0, 900, "Eins"),
            (900, 2_000, "zwei --> drei"),
            (5_000, 3_699_999, "a & b < c"),
        ]);
        for f in [SubtitleFormat::Srt, SubtitleFormat::Vtt] {
            let text = export(&d, f).unwrap();
            let cues = match f {
                SubtitleFormat::Srt => parse_srt(&text),
                SubtitleFormat::Vtt => parse_vtt(&text),
            }
            .unwrap();
            let expected: Vec<Cue> = d
                .segments
                .iter()
                .map(|s| Cue {
                    start_ms: s.start_ms,
                    end_ms: s.end_ms,
                    text: s.text.clone(),
                })
                .collect();
            assert_eq!(cues, expected, "{f:?}");
            assert!(check_cues(&cues, d.duration_ms).is_empty());
        }
    }

    #[test]
    fn an_invalid_transcript_is_not_exported() {
        let mut d = doc(&[(0, 1_000, "a"), (500, 2_000, "b")]);
        assert_eq!(
            export(&d, SubtitleFormat::Srt),
            Err(SubtitleError::Invalid(EditCode::Overlap))
        );
        d.segments[1].start_ms = 1_000;
        d.segments[1].end_ms = d.duration_ms + 1;
        assert_eq!(
            export(&d, SubtitleFormat::Vtt),
            Err(SubtitleError::Invalid(EditCode::BeyondSource))
        );
    }

    #[test]
    fn the_check_finds_what_a_foreign_file_gets_wrong() {
        let cues = vec![
            Cue {
                start_ms: 0,
                end_ms: 2_000,
                text: "a".into(),
            },
            Cue {
                start_ms: 1_000,
                end_ms: 1_000,
                text: "b".into(),
            },
            Cue {
                start_ms: 3_000,
                end_ms: 20_000,
                text: "c".into(),
            },
        ];
        let codes: Vec<_> = check_cues(&cues, 10_000)
            .iter()
            .map(|p| (p.code, p.cue))
            .collect();
        assert_eq!(
            codes,
            vec![("invalid_time", 1), ("overlap", 1), ("beyond_source", 2)]
        );
    }

    #[test]
    fn parsers_accept_crlf_bom_short_vtt_stamps_and_settings() {
        let vtt = "\u{feff}WEBVTT - title\r\n\r\nNOTE hi\r\n\r\nid1\r\n00:01.000 --> 00:02.500 align:start\r\nText\r\n\r\n";
        let cues = parse_vtt(vtt).unwrap();
        assert_eq!(
            cues,
            vec![Cue {
                start_ms: 1_000,
                end_ms: 2_500,
                text: "Text".into()
            }]
        );
    }

    #[test]
    fn malformed_files_are_errors() {
        assert!(parse_srt("2\n00:00:00,000 --> 00:00:01,000\nx\n").is_err());
        assert!(parse_srt("1\n00:00:00.000 --> 00:00:01,000\nx\n").is_err());
        assert!(parse_srt("1\n00:00:61,000 --> 00:00:62,000\nx\n").is_err());
        assert!(parse_vtt("1\n00:00:00.000 --> 00:00:01.000\nx\n").is_err());
        assert!(parse_vtt("WEBVTT\n\n00:00:00.00 --> 00:00:01.000\nx\n").is_err());
    }
}
