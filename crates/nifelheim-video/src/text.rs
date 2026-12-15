//! Speech text of a segment: speech passages and explicit pauses (`[Pause: 800ms]`, the same
//! marker the dialog format uses).

/// Longest explicit pause.
pub const MAX_PAUSE_MS: u64 = 60_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextPiece {
    Speech(String),
    Pause(u64),
}

fn pause_marker(rest: &str) -> Option<(u64, usize)> {
    let head = rest.get(..7)?;
    if !head.eq_ignore_ascii_case("[pause:") {
        return None;
    }
    let body = &rest[7..];
    let close = body.find(']')?;
    let inner = body[..close].trim();
    let digits = inner
        .strip_suffix("ms")
        .or_else(|| inner.strip_suffix("MS"))?;
    let ms: u64 = digits.trim().parse().ok()?;
    (ms <= MAX_PAUSE_MS).then_some((ms, 7 + close + 1))
}

/// Splits a text into speech passages and pauses. Blank passages are dropped; text that only
/// looks like a marker stays text.
pub fn parse_text(text: &str) -> Vec<TextPiece> {
    let mut out = Vec::new();
    let mut speech = String::new();
    let flush = |speech: &mut String, out: &mut Vec<TextPiece>| {
        let t = speech.split_whitespace().collect::<Vec<_>>().join(" ");
        if !t.is_empty() {
            out.push(TextPiece::Speech(t));
        }
        speech.clear();
    };
    let mut i = 0;
    while i < text.len() {
        if text.as_bytes()[i] == b'['
            && let Some((ms, len)) = pause_marker(&text[i..])
        {
            flush(&mut speech, &mut out);
            out.push(TextPiece::Pause(ms));
            i += len;
            continue;
        }
        let c = text[i..].chars().next().expect("char boundary");
        speech.push(c);
        i += c.len_utf8();
    }
    flush(&mut speech, &mut out);
    out
}

/// The spoken words only (for subtitles), passages joined by a space.
pub fn spoken_text(text: &str) -> String {
    parse_text(text)
        .into_iter()
        .filter_map(|p| match p {
            TextPiece::Speech(s) => Some(s),
            TextPiece::Pause(_) => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_split_the_speech() {
        assert_eq!(
            parse_text("Hallo Welt. [Pause: 800ms] Weiter [pause:1500 ms]"),
            vec![
                TextPiece::Speech("Hallo Welt.".into()),
                TextPiece::Pause(800),
                TextPiece::Speech("Weiter".into()),
                TextPiece::Pause(1500),
            ]
        );
        assert_eq!(spoken_text("a [Pause: 1ms] b"), "a b");
    }

    #[test]
    fn lookalikes_stay_text() {
        for t in [
            "[Pause: x ms]",
            "[Pause 5ms]",
            "[Pause: 99999999ms]",
            "[Pause: 5",
        ] {
            assert_eq!(parse_text(t), vec![TextPiece::Speech(t.into())], "{t}");
        }
        assert!(
            parse_text("  [Pause: 5ms]  ")
                .iter()
                .all(|p| *p == TextPiece::Pause(5))
        );
        assert_eq!(spoken_text("Ünïcode ✓ [Pause: 5ms]"), "Ünïcode ✓");
    }
}
