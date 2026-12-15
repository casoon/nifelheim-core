//! The Markdown form of a dialog (`DIA-04`):
//!
//! ```text
//! ---
//! titel: Probe
//! sprache: de
//! ---
//!
//! [Anna | friendly | -3 dB]
//! Hallo Ben.
//!
//! [Pause: 1500ms]
//!
//! [Ben]
//! Hallo Anna.
//! ```
//!
//! `[Rolle | Stil]`, an optional volume field (`-3 dB`) in any position after the role, and
//! `[Pause: <n>ms]`. Roles are ONML ids. A text that begins with `[` or `\` is written with a
//! leading backslash. Writing a valid script and reading it back gives the same script apart
//! from the line ids, which [`merge_ids`] restores.

use super::script::{
    DIALOG_VERSION, DialogCode, DialogError, DialogScript, Item, Line, line_id, normalize_text,
};
use nifelheim_onml::{PAUSE_MS_MAX, is_valid_id};

const DEFAULT_TITLE: &str = "Dialog";
const DEFAULT_LANG: &str = "de";

fn err(code: DialogCode, line: usize) -> DialogError {
    DialogError::new(code, u32::try_from(line).ok())
}

/// The Markdown text of `script`. The script should be valid (see `DialogScript::validate`).
pub fn to_markdown(script: &DialogScript) -> String {
    let mut out = format!(
        "---\ntitel: {}\nsprache: {}\n---\n",
        script.title, script.lang
    );
    for item in &script.items {
        out.push('\n');
        match item {
            Item::Pause { ms } => out.push_str(&format!("[Pause: {ms}ms]\n")),
            Item::Line(l) => {
                out.push('[');
                out.push_str(&l.role);
                if let Some(s) = &l.style {
                    out.push_str(" | ");
                    out.push_str(s);
                }
                if let Some(g) = l.gain_db {
                    out.push_str(&format!(" | {g} dB"));
                }
                out.push_str("]\n");
                if l.text.starts_with(['[', '\\']) {
                    out.push('\\');
                }
                out.push_str(&l.text);
                out.push('\n');
            }
        }
    }
    out
}

fn header_inner(line: &str) -> Option<&str> {
    let t = line.trim();
    t.strip_prefix('[')?.strip_suffix(']')
}

fn parse_pause(inner: &str, line: usize) -> Result<u32, DialogError> {
    let rest = inner
        .strip_prefix("Pause:")
        .ok_or_else(|| err(DialogCode::InvalidPause, line))?;
    let digits = rest
        .trim()
        .strip_suffix("ms")
        .map(str::trim)
        .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| err(DialogCode::InvalidPause, line))?;
    let ms: u32 = digits
        .parse()
        .map_err(|_| err(DialogCode::InvalidPause, line))?;
    if i64::from(ms) > PAUSE_MS_MAX {
        return Err(err(DialogCode::PauseOutOfRange, line));
    }
    Ok(ms)
}

struct Header {
    role: String,
    style: Option<String>,
    gain_db: Option<f64>,
}

fn parse_header(inner: &str, line: usize) -> Result<Header, DialogError> {
    let mut fields = inner.split('|').map(str::trim);
    let role = fields.next().unwrap_or_default();
    if role.is_empty() {
        return Err(err(DialogCode::EmptyField, line));
    }
    if !is_valid_id(role) {
        return Err(err(DialogCode::InvalidRole, line));
    }
    let (mut style, mut gain_db) = (None, None);
    for f in fields {
        if f.is_empty() {
            return Err(err(DialogCode::EmptyField, line));
        }
        if let Some(num) = f.strip_suffix("dB") {
            let g: f64 = num
                .trim()
                .parse()
                .ok()
                .filter(|g: &f64| g.is_finite())
                .ok_or_else(|| err(DialogCode::InvalidGain, line))?;
            if gain_db.replace(g).is_some() {
                return Err(err(DialogCode::DuplicateField, line));
            }
        } else if style.replace(f.to_owned()).is_some() {
            return Err(err(DialogCode::DuplicateField, line));
        }
    }
    Ok(Header {
        role: role.to_owned(),
        style,
        gain_db,
    })
}

/// Reads a dialog. Ids are numbered `d0001`, `d0002`, ... in order; use [`merge_ids`] to keep
/// the ids of lines that did not change. Blank lines inside a text collapse to a space.
pub fn from_markdown(input: &str) -> Result<DialogScript, DialogError> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let normalized = input.replace("\r\n", "\n");
    let mut lines = normalized.split('\n').enumerate().peekable();
    let (mut title, mut lang) = (DEFAULT_TITLE.to_owned(), DEFAULT_LANG.to_owned());

    // Front matter, if the first non-blank line is `---`.
    while lines.peek().is_some_and(|(_, l)| l.trim().is_empty()) {
        lines.next();
    }
    if lines.peek().is_some_and(|(_, l)| l.trim() == "---") {
        lines.next();
        loop {
            let Some((n, l)) = lines.next() else {
                return Err(err(DialogCode::UnterminatedFrontMatter, 0));
            };
            if l.trim() == "---" {
                break;
            }
            if l.trim().is_empty() {
                continue;
            }
            let (key, value) = l
                .split_once(':')
                .ok_or_else(|| err(DialogCode::UnknownKey, n + 1))?;
            match key.trim() {
                "titel" => title = value.trim().to_owned(),
                "sprache" => lang = value.trim().to_owned(),
                _ => return Err(err(DialogCode::UnknownKey, n + 1)),
            }
        }
    }

    let mut script = DialogScript {
        version: DIALOG_VERSION,
        title,
        lang,
        next_id: 1,
        items: Vec::new(),
    };
    // The header of the block whose text is being collected.
    let mut open: Option<(Header, usize, Vec<String>)> = None;
    let close = |script: &mut DialogScript,
                 open: &mut Option<(Header, usize, Vec<String>)>|
     -> Result<(), DialogError> {
        if let Some((h, at, text)) = open.take() {
            let text = normalize_text(&text.join(" "));
            if text.is_empty() {
                return Err(err(DialogCode::EmptyText, at));
            }
            let id = line_id(script.next_id);
            script.next_id += 1;
            script.items.push(Item::Line(Line {
                id,
                role: h.role,
                style: h.style,
                gain_db: h.gain_db,
                text,
            }));
        }
        Ok(())
    };
    for (n, l) in lines {
        let n = n + 1;
        if let Some(inner) = header_inner(l) {
            close(&mut script, &mut open)?;
            if inner.trim_start().starts_with("Pause:") {
                script.items.push(Item::Pause {
                    ms: parse_pause(inner.trim(), n)?,
                });
            } else {
                open = Some((parse_header(inner, n)?, n, Vec::new()));
            }
        } else if l.trim().is_empty() {
            // A blank line ends nothing by itself: the text runs to the next header.
        } else {
            let Some((_, _, text)) = open.as_mut() else {
                return Err(err(DialogCode::TextWithoutRole, n));
            };
            let t = l.trim();
            let t = t
                .strip_prefix('\\')
                .filter(|rest| rest.starts_with(['[', '\\']))
                .unwrap_or(t);
            text.push(t.to_owned());
        }
    }
    close(&mut script, &mut open)?;
    Ok(script)
}

/// Gives the lines of `new` the ids of the lines of `old` they correspond to, so that an edit of
/// the Markdown does not renumber the dialog (which would render everything again). Lines are
/// matched by role and text with a longest common subsequence after stripping the common
/// prefix and suffix; style and volume changes keep the id. Unmatched lines get fresh ids from
/// `old.next_id`, which is carried over. A very large changed middle part (over four million
/// comparisons) is not matched and gets fresh ids.
pub fn merge_ids(old: &DialogScript, mut new: DialogScript) -> DialogScript {
    let key = |l: &Line| (l.role.clone(), l.text.clone());
    let old_lines: Vec<&Line> = old.lines().collect();
    let new_idx: Vec<usize> = new
        .items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| matches!(it, Item::Line(_)).then_some(i))
        .collect();
    let new_lines: Vec<Line> = new.lines().cloned().collect();
    let (n, m) = (old_lines.len(), new_lines.len());
    let mut matched: Vec<Option<usize>> = vec![None; m];
    let eq = |a: usize, b: usize| key(old_lines[a]) == key(&new_lines[b]);
    let mut pre = 0;
    while pre < n.min(m) && eq(pre, pre) {
        matched[pre] = Some(pre);
        pre += 1;
    }
    let mut suf = 0;
    while suf < n.min(m) - pre && eq(n - 1 - suf, m - 1 - suf) {
        matched[m - 1 - suf] = Some(n - 1 - suf);
        suf += 1;
    }
    let (a, b) = (n - pre - suf, m - pre - suf);
    if a > 0 && b > 0 && a.saturating_mul(b) <= 4_000_000 {
        let mut dp = vec![0u32; (a + 1) * (b + 1)];
        let at = |i: usize, j: usize| i * (b + 1) + j;
        for i in (0..a).rev() {
            for j in (0..b).rev() {
                dp[at(i, j)] = if eq(pre + i, pre + j) {
                    dp[at(i + 1, j + 1)] + 1
                } else {
                    dp[at(i + 1, j)].max(dp[at(i, j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < a && j < b {
            if eq(pre + i, pre + j) {
                matched[pre + j] = Some(pre + i);
                i += 1;
                j += 1;
            } else if dp[at(i + 1, j)] >= dp[at(i, j + 1)] {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    let mut next = old.next_id;
    for (k, &item_index) in new_idx.iter().enumerate() {
        let id = match matched[k] {
            Some(o) => old_lines[o].id.clone(),
            None => {
                let id = line_id(next);
                next += 1;
                id
            }
        };
        if let Item::Line(l) = &mut new.items[item_index] {
            l.id = id;
        }
    }
    new.next_id = next;
    new
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "---\ntitel: Probe\nsprache: de\n---\n\n[Anna | friendly | -3 dB]\nHallo Ben.\n\n[Pause: 1500ms]\n\n[Ben]\n[Klammer] am Anfang\n\n[Ben | whispered]\n\\\\Backslash\n";

    #[test]
    fn reads_roles_style_gain_pauses_and_escapes() {
        let s = from_markdown(SAMPLE).unwrap();
        assert_eq!((s.title.as_str(), s.lang.as_str()), ("Probe", "de"));
        assert_eq!(s.items.len(), 4);
        let Item::Line(a) = &s.items[0] else { panic!() };
        assert_eq!(
            (
                a.role.as_str(),
                a.style.as_deref(),
                a.gain_db,
                a.id.as_str()
            ),
            ("Anna", Some("friendly"), Some(-3.0), "d0001")
        );
        assert_eq!(s.items[1], Item::Pause { ms: 1500 });
        let Item::Line(b) = &s.items[2] else { panic!() };
        // Without a backslash a line in brackets is a header: this one is a role.
        assert_eq!(b.role, "Ben");
        assert_eq!(b.text, "[Klammer] am Anfang");
    }

    #[test]
    fn the_bracket_text_above_needs_its_escape() {
        // `[Klammer] am Anfang` is not a header (it does not end in `]`), a lone `[x]` is.
        let s = from_markdown("[A]\n\\[x]\n").unwrap();
        assert_eq!(s.lines().next().unwrap().text, "[x]");
        assert_eq!(
            from_markdown("[A]\n[x]\n").unwrap_err().code,
            DialogCode::EmptyText
        );
    }

    #[test]
    fn export_import_keeps_roles_order_pauses_style_and_gain() {
        let mut s = DialogScript::new("Titel mit Umlaut äö", "de-DE");
        s.push_line("anna", Some("friendly"), Some(-3.5), "Erste Zeile.");
        s.push_pause(0);
        s.push_pause(30_000);
        s.push_line("ben", None, Some(2.0), "[eckig] und \\ schräg");
        s.push_line("anna", None, None, "\\vorn");
        s.push_line("ben", Some("whispered"), None, "Ende.");
        assert!(s.validate().is_empty());
        let md = to_markdown(&s);
        let back = from_markdown(&md).unwrap();
        assert_eq!(back, s);
        assert_eq!(to_markdown(&back), md);
    }

    #[test]
    fn errors_name_code_and_line_only() {
        let cases = [
            ("text without a header\n", DialogCode::TextWithoutRole, 1),
            ("[A]\nx\n[B | a | b]\ny\n", DialogCode::DuplicateField, 3),
            ("[A | ]\nx\n", DialogCode::EmptyField, 1),
            ("[an na]\nx\n", DialogCode::InvalidRole, 1),
            ("[A | loud dB]\nx\n", DialogCode::InvalidGain, 1),
            ("[Pause: 1500]\n", DialogCode::InvalidPause, 1),
            ("[Pause: 30001ms]\n", DialogCode::PauseOutOfRange, 1),
            ("[A]\n[B]\nx\n", DialogCode::EmptyText, 1),
            ("---\ntitel: x\n", DialogCode::UnterminatedFrontMatter, 0),
            ("---\nfoo: x\n---\n", DialogCode::UnknownKey, 2),
        ];
        for (input, code, line) in cases {
            let e = from_markdown(input).unwrap_err();
            assert_eq!((e.code, e.line), (code, Some(line)), "{input:?}");
        }
    }

    #[test]
    fn defaults_without_front_matter_and_crlf() {
        let s = from_markdown("\u{feff}[A]\r\nzwei\r\nZeilen\r\n").unwrap();
        assert_eq!((s.title.as_str(), s.lang.as_str()), ("Dialog", "de"));
        assert_eq!(s.lines().next().unwrap().text, "zwei Zeilen");
    }

    fn base() -> DialogScript {
        let mut s = DialogScript::new("T", "de");
        for (r, t) in [("a", "eins"), ("b", "zwei"), ("a", "drei"), ("b", "vier")] {
            s.push_line(r, None, None, t);
        }
        s.push_pause(100);
        s
    }

    fn ids(s: &DialogScript) -> Vec<(String, String)> {
        s.lines().map(|l| (l.id.clone(), l.text.clone())).collect()
    }

    #[test]
    fn an_unchanged_import_keeps_every_id() {
        let old = base();
        let new = merge_ids(&old, from_markdown(&to_markdown(&old)).unwrap());
        assert_eq!(new, old);
    }

    #[test]
    fn an_insert_an_edit_and_a_delete_touch_only_their_own_ids() {
        let old = base();
        let md = to_markdown(&old)
            .replace("[b]\nzwei", "[b]\nzwei\n\n[a]\nneu dazwischen")
            .replace("drei", "drei geaendert");
        let new = merge_ids(&old, from_markdown(&md).unwrap());
        assert_eq!(
            ids(&new),
            vec![
                ("d0001".into(), "eins".into()),
                ("d0002".into(), "zwei".into()),
                ("d0005".into(), "neu dazwischen".into()),
                ("d0006".into(), "drei geaendert".into()),
                ("d0004".into(), "vier".into()),
            ]
        );
        assert_eq!(new.next_id, 7);
        // A deleted line's id is never handed out again.
        let md = to_markdown(&old).replace("[b]\nvier\n", "");
        let new = merge_ids(&old, from_markdown(&md).unwrap());
        assert_eq!(ids(&new).len(), 3);
        assert_eq!(new.next_id, old.next_id);
    }

    #[test]
    fn a_style_or_volume_change_keeps_the_id() {
        let old = base();
        let md = to_markdown(&old).replace("[a]\neins", "[a | whispered | 2 dB]\neins");
        let new = merge_ids(&old, from_markdown(&md).unwrap());
        let first = new.lines().next().unwrap();
        assert_eq!(first.id, "d0001");
        assert_eq!(first.style.as_deref(), Some("whispered"));
        assert_eq!(first.gain_db, Some(2.0));
    }

    #[test]
    fn a_role_change_makes_a_new_id() {
        let old = base();
        let md = to_markdown(&old).replace("[b]\nzwei", "[a]\nzwei");
        let new = merge_ids(&old, from_markdown(&md).unwrap());
        assert_eq!(new.lines().nth(1).unwrap().id, "d0005");
    }
}
