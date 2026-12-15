//! Script import (`DUB-03`): Markdown with time marks, or an SRT/VTT file, becomes timeline
//! segments with start, target end, speaker and scene id. The Markdown form is also written
//! back, so a script survives the round trip.
//!
//! ```text
//! # Title (ignored)
//! [00:03.500 - 00:07.000 | Erzähler | s02] Text of the scene,
//! possibly over several lines. [Pause: 800ms] More text.
//! ```
//!
//! Times are `MM:SS[.mmm]` or `H:MM:SS[.mmm]`. Speaker and scene id are optional. Without an
//! end the segment ends where the next one starts (the last one at the end of the video).

use std::collections::BTreeSet;

use nifelheim_transcribe::{SubtitleFormat, parse_srt, parse_vtt};

use crate::{
    Segment, Track, VideoError, codes,
    model::{MAX_SEGMENT_CHARS, MAX_SEGMENTS, valid_id, valid_speaker},
    text::spoken_text,
};

pub const MAX_SCRIPT_BYTES: usize = 8 << 20;

#[derive(Clone, PartialEq, Eq)]
pub struct ScriptLine {
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub speaker: Option<String>,
    pub scene: Option<String>,
    pub text: String,
}

impl std::fmt::Debug for ScriptLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptLine")
            .field("start_ms", &self.start_ms)
            .field("end_ms", &self.end_ms)
            .finish_non_exhaustive()
    }
}

fn bad() -> VideoError {
    VideoError::invalid(codes::SCRIPT_INVALID)
}

/// `script_invalid` at a line of the file, with a reason code (never script text).
fn bad_at(line: usize, reason: &str) -> VideoError {
    bad().at_line(line, reason)
}

/// `[H:]MM:SS[.mmm]` in milliseconds.
pub fn parse_time(s: &str) -> Option<u64> {
    let s = s.trim();
    let (hms, frac) = match s.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (s, None),
    };
    let ms = match frac {
        None => 0,
        Some(f) if (1..=3).contains(&f.len()) && f.bytes().all(|b| b.is_ascii_digit()) => {
            f.parse::<u64>().ok()? * 10u64.pow(3 - f.len() as u32)
        }
        Some(_) => return None,
    };
    let num = |t: &str| -> Option<u64> {
        (!t.is_empty() && t.len() <= 6 && t.bytes().all(|b| b.is_ascii_digit()))
            .then(|| t.parse().ok())
            .flatten()
    };
    let parts: Vec<&str> = hms.split(':').collect();
    let (h, m, sec) = match parts[..] {
        [m, s] => (0, num(m)?, num(s)?),
        [h, m, s] => (num(h)?, num(m)?, num(s)?),
        _ => return None,
    };
    if sec > 59 || (parts.len() == 3 && m > 59) {
        return None;
    }
    Some(h * 3_600_000 + m * 60_000 + sec * 1000 + ms)
}

pub fn format_time(ms: u64) -> String {
    let (h, rest) = (ms / 3_600_000, ms % 3_600_000);
    let (m, s, f) = (rest / 60_000, rest % 60_000 / 1000, rest % 1000);
    if h == 0 {
        format!("{m:02}:{s:02}.{f:03}")
    } else {
        format!("{h}:{m:02}:{s:02}.{f:03}")
    }
}

fn clean(parts: &[&str]) -> Result<String, &'static str> {
    let text = parts
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().any(char::is_control) {
        return Err("control_character");
    }
    if text.chars().count() > MAX_SEGMENT_CHARS {
        return Err("text_too_long");
    }
    Ok(text)
}

/// Reads the Markdown form. Errors name the line and a reason code (`no_time_mark`,
/// `unclosed_bracket`, `bad_start_time`, `bad_end_time`, `too_many_times`, `too_many_fields`,
/// `bad_speaker`, `bad_scene_id`, `control_character`, `text_too_long`).
pub fn parse_markdown(input: &str) -> Result<Vec<ScriptLine>, VideoError> {
    if input.len() > MAX_SCRIPT_BYTES {
        return Err(VideoError::invalid(codes::SCRIPT_TOO_LARGE));
    }
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    // Line number of the header, the line itself, and the lines of the text.
    let mut out: Vec<(usize, ScriptLine, Vec<String>)> = Vec::new();
    let mut open = false;
    for (idx, raw) in input.replace("\r\n", "\n").lines().enumerate() {
        let no = idx + 1;
        let line = raw.trim();
        if line.is_empty() {
            open = false;
            continue;
        }
        let is_header =
            line.starts_with('[') && line[1..].chars().next().is_some_and(|c| c.is_ascii_digit());
        if is_header {
            let close = line
                .find(']')
                .ok_or_else(|| bad_at(no, "unclosed_bracket"))?;
            let mut fields = line[1..close].split('|');
            let times = fields
                .next()
                .ok_or_else(|| bad_at(no, "bad_start_time"))?
                .replace("-->", "-")
                .replace('–', "-");
            let mut t = times.split('-');
            let start_ms = parse_time(t.next().ok_or_else(|| bad_at(no, "bad_start_time"))?)
                .ok_or_else(|| bad_at(no, "bad_start_time"))?;
            let end_ms = match t.next() {
                Some(e) => Some(parse_time(e).ok_or_else(|| bad_at(no, "bad_end_time"))?),
                None => None,
            };
            if t.next().is_some() {
                return Err(bad_at(no, "too_many_times"));
            }
            let speaker = fields.next().map(str::trim).filter(|s| !s.is_empty());
            let scene = fields.next().map(str::trim).filter(|s| !s.is_empty());
            if speaker.is_some_and(|s| !valid_speaker(s)) {
                return Err(bad_at(no, "bad_speaker"));
            }
            if scene.is_some_and(|s| !valid_id(s)) {
                return Err(bad_at(no, "bad_scene_id"));
            }
            if fields.next().is_some() {
                return Err(bad_at(no, "too_many_fields"));
            }
            out.push((
                no,
                ScriptLine {
                    start_ms,
                    end_ms,
                    speaker: speaker.map(str::to_owned),
                    scene: scene.map(str::to_owned),
                    text: String::new(),
                },
                vec![line[close + 1..].trim().to_owned()],
            ));
            open = true;
        } else if open {
            out.last_mut().expect("open entry").2.push(line.to_owned());
        } else if !line.starts_with('#') {
            return Err(bad_at(no, "no_time_mark"));
        }
    }
    out.into_iter()
        .map(|(no, mut l, parts)| {
            l.text = clean(&parts.iter().map(String::as_str).collect::<Vec<_>>())
                .map_err(|r| bad_at(no, r))?;
            Ok(l)
        })
        .collect()
}

/// Reads SRT or WebVTT cues as script lines (start and end given, no speaker or scene).
pub fn parse_subtitles(input: &str, format: SubtitleFormat) -> Result<Vec<ScriptLine>, VideoError> {
    if input.len() > MAX_SCRIPT_BYTES {
        return Err(VideoError::invalid(codes::SCRIPT_TOO_LARGE));
    }
    let cues = match format {
        SubtitleFormat::Srt => parse_srt(input),
        SubtitleFormat::Vtt => parse_vtt(input),
    }
    .map_err(|_| bad().at_entry(0, "subtitle_parse"))?;
    cues.iter()
        .enumerate()
        .map(|(i, c)| {
            Ok(ScriptLine {
                start_ms: c.start_ms,
                end_ms: Some(c.end_ms),
                speaker: None,
                scene: None,
                text: clean(&c.text.lines().collect::<Vec<_>>())
                    .map_err(|r| bad().at_entry(i + 1, r))?,
            })
        })
        .collect()
}

/// The kind of a script file by its content: WebVTT by its header, SRT by a cue number and a
/// timing line, anything else is Markdown.
pub fn detect_format(input: &str) -> Option<SubtitleFormat> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut lines = input.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next()?;
    if first.starts_with("WEBVTT") {
        return Some(SubtitleFormat::Vtt);
    }
    (first.bytes().all(|b| b.is_ascii_digit()) && lines.next()?.contains(" --> "))
        .then_some(SubtitleFormat::Srt)
}

/// Reads a script file of any of the three forms.
pub fn parse_script(input: &str) -> Result<Vec<ScriptLine>, VideoError> {
    match detect_format(input) {
        Some(f) => parse_subtitles(input, f),
        None => parse_markdown(input),
    }
}

/// Segments from script lines. Lines must be in order of their start. `duration_ms` ends the
/// last segment that has no end of its own. The segment id is the scene id; a scene id used
/// again gets a numeric suffix.
pub fn build_segments(
    lines: &[ScriptLine],
    duration_ms: u64,
    default_speaker: &str,
) -> Result<Vec<Segment>, VideoError> {
    if lines.is_empty() {
        return Err(bad().at_entry(0, "no_entries"));
    }
    if lines.len() > MAX_SEGMENTS || !valid_speaker(default_speaker) {
        return Err(VideoError::invalid(codes::SCRIPT_TOO_LARGE));
    }
    if let Some(i) = lines.windows(2).position(|w| w[1].start_ms < w[0].start_ms) {
        return Err(VideoError::invalid(codes::ORDER).at_entry(i + 2, "starts_before_previous"));
    }
    let mut used = BTreeSet::new();
    let mut out: Vec<Segment> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let end = l
            .end_ms
            .or_else(|| lines.get(i + 1).map(|n| n.start_ms))
            .unwrap_or(duration_ms);
        if end <= l.start_ms || spoken_text(&l.text).is_empty() {
            return Err(if end <= l.start_ms {
                VideoError::invalid(codes::INVALID_TIME).at_entry(i + 1, "end_not_after_start")
            } else {
                VideoError::invalid(codes::TEXT_EMPTY).at_entry(i + 1, "no_spoken_text")
            });
        }
        let scene = l.scene.clone().unwrap_or_else(|| format!("s{:03}", i + 1));
        let mut id = scene.clone();
        let mut n = 2;
        while !used.insert(id.clone()) {
            id = format!("{scene}-{n}");
            n += 1;
        }
        if !valid_id(&id) {
            return Err(VideoError::invalid(codes::INVALID_ID).at_entry(i + 1, "bad_scene_id"));
        }
        out.push(Segment {
            id,
            scene_id: scene,
            speaker: l
                .speaker
                .clone()
                .unwrap_or_else(|| default_speaker.to_owned()),
            text: l.text.clone(),
            start_ms: l.start_ms,
            target_end_ms: end,
            pinned: false,
            revision: 0,
            retime: None,
            take: None,
        });
    }
    Ok(out)
}

/// The Markdown form of a track, readable by [`parse_markdown`].
pub fn to_markdown(track: &Track) -> String {
    let mut out = String::new();
    for s in &track.segments {
        out.push_str(&format!(
            "[{} - {} | {} | {}] {}\n\n",
            format_time(s.start_ms),
            format_time(s.target_end_ms),
            s.speaker,
            s.scene_id,
            s.text
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MD: &str = "# Tutorial\n\n[00:01.500 - 00:04 | Erzähler | intro] Willkommen\nzum Tutorial.\n\n\
        [00:04.000 | | s2] Zweiter Teil. [Pause: 500ms] Weiter.\n\n[1:00:00.250] Ende.\n";

    #[test]
    fn markdown_gives_times_speakers_and_scenes() {
        let lines = parse_markdown(MD).unwrap();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].start_ms, 1_500);
        assert_eq!(lines[0].end_ms, Some(4_000));
        assert_eq!(lines[0].text, "Willkommen zum Tutorial.");
        assert_eq!(lines[1].speaker, None);
        assert_eq!(lines[2].start_ms, 3_600_250);
        let segs = build_segments(&lines, 3_700_000, "Sprecher").unwrap();
        assert_eq!(segs[0].id, "intro");
        assert_eq!(segs[1].speaker, "Sprecher");
        // No end given: next start, last one the video's end.
        assert_eq!(segs[1].target_end_ms, 3_600_250);
        assert_eq!(segs[2].target_end_ms, 3_700_000);
        assert_eq!(segs[2].id, "s003");
    }

    #[test]
    fn broken_scripts_are_refused_with_a_code() {
        for bad_md in [
            "Text ohne Marke",
            "[00:01 - 00:02 | a | b | c] x",
            "[00:99.000] x",
            "[00:01 - xx] x",
            "[00:01 | bad speaker\u{7}] x",
            "[00:01 - 00:02 | | bad id!] x",
            "[00:01] a\n\n lose zeile",
        ] {
            assert_eq!(
                parse_markdown(bad_md).unwrap_err().code(),
                codes::SCRIPT_INVALID,
                "{bad_md:?}"
            );
        }
        let l = parse_markdown("[00:05 - 00:05] x").unwrap();
        assert_eq!(
            build_segments(&l, 10_000, "S").unwrap_err().code(),
            codes::INVALID_TIME
        );
        let l = parse_markdown("[00:05] x\n\n[00:01] y").unwrap();
        assert_eq!(
            build_segments(&l, 10_000, "S").unwrap_err().code(),
            codes::ORDER
        );
        let l = parse_markdown("[00:05 - 00:06] [Pause: 1000ms]").unwrap();
        assert_eq!(
            build_segments(&l, 10_000, "S").unwrap_err().code(),
            codes::TEXT_EMPTY
        );
    }

    #[test]
    fn repeated_scene_ids_get_a_suffix() {
        let l = parse_markdown("[00:01 | | a] x\n\n[00:02 | | a] y").unwrap();
        let s = build_segments(&l, 5_000, "S").unwrap();
        assert_eq!((s[0].id.as_str(), s[1].id.as_str()), ("a", "a-2"));
        assert_eq!(s[1].scene_id, "a");
    }

    #[test]
    fn srt_and_vtt_cues_become_segments() {
        let srt = "1\n00:00:01,000 --> 00:00:03,000\nErste\nZeile\n\n2\n00:00:03,500 --> 00:00:05,000\nZweite\n";
        let vtt =
            "WEBVTT\n\n00:01.000 --> 00:03.000\nErste Zeile\n\n00:03.500 --> 00:05.000\nZweite\n";
        for (text, f) in [(srt, SubtitleFormat::Srt), (vtt, SubtitleFormat::Vtt)] {
            assert_eq!(detect_format(text), Some(f));
            let segs = build_segments(&parse_script(text).unwrap(), 10_000, "S").unwrap();
            assert_eq!(segs.len(), 2);
            assert_eq!(segs[0].text, "Erste Zeile");
            assert_eq!((segs[1].start_ms, segs[1].target_end_ms), (3_500, 5_000));
        }
        assert_eq!(detect_format(MD), None);
    }

    #[test]
    fn markdown_round_trips() {
        let segs = build_segments(&parse_markdown(MD).unwrap(), 3_700_000, "Sprecher").unwrap();
        let track = Track {
            language: "de".into(),
            speakers: Default::default(),
            segments: segs.clone(),
        };
        let again = build_segments(
            &parse_markdown(&to_markdown(&track)).unwrap(),
            3_700_000,
            "Sprecher",
        )
        .unwrap();
        assert_eq!(again, segs);
    }

    #[test]
    fn time_forms() {
        assert_eq!(parse_time("01:02.5"), Some(62_500));
        assert_eq!(parse_time("1:01:02.250"), Some(3_662_250));
        assert_eq!(parse_time("62"), None);
        assert_eq!(parse_time("00:61"), None);
        assert_eq!(format_time(3_662_250), "1:01:02.250");
        assert_eq!(parse_time(&format_time(123_456)), Some(123_456));
    }
}
