//! German number words and digits as one form, for the text comparison. A recognizer writes
//! "8.12" or "23" where the text has "acht Uhr zwölf" or "dreiundzwanzig"; both sides are
//! brought to digits. Covered: 0 to 9999 as one word (also compounds such as "einhundertvier",
//! "zweitausenddreihundert", "neunzehnhundertachtzig"), "Uhr" after a number (dropped), a dot or
//! colon between hour and minutes, thousands dots ("1.000"), leading zeros. Not covered: decimals,
//! ordinals, numbers above 9999, number words split into several words.

const UNITS: &[(&str, u32)] = &[
    ("ein", 1),
    ("eins", 1),
    ("zwei", 2),
    ("zwo", 2),
    ("drei", 3),
    ("vier", 4),
    ("fünf", 5),
    ("sechs", 6),
    ("sieben", 7),
    ("acht", 8),
    ("neun", 9),
];

const SMALL: &[(&str, u32)] = &[
    ("null", 0),
    ("zehn", 10),
    ("elf", 11),
    ("zwölf", 12),
    ("dreizehn", 13),
    ("vierzehn", 14),
    ("fünfzehn", 15),
    ("sechzehn", 16),
    ("siebzehn", 17),
    ("achtzehn", 18),
    ("neunzehn", 19),
];

const TENS: &[(&str, u32)] = &[
    ("zwanzig", 20),
    ("dreißig", 30),
    ("dreissig", 30),
    ("vierzig", 40),
    ("fünfzig", 50),
    ("sechzig", 60),
    ("siebzig", 70),
    ("achtzig", 80),
    ("neunzig", 90),
];

/// Forms of the article; they stay words.
const ARTICLES: &[&str] = &["ein", "eine", "einen", "einem", "einer", "eines"];

fn lookup(table: &[(&str, u32)], s: &str) -> Option<u32> {
    table.iter().find(|(w, _)| *w == s).map(|(_, v)| *v)
}

fn below_100(s: &str) -> Option<u32> {
    if let Some(v) = lookup(UNITS, s)
        .or_else(|| lookup(SMALL, s))
        .or_else(|| lookup(TENS, s))
    {
        return Some(v);
    }
    let (unit, tens) = s.split_once("und")?;
    let u = lookup(UNITS, unit).filter(|u| *u != 1 || unit == "ein")?;
    Some(lookup(TENS, tens)? + u)
}

fn below_1000(s: &str) -> Option<u32> {
    let Some(i) = s.find("hundert") else {
        return below_100(s);
    };
    let multiplier = if i == 0 { 1 } else { below_100(&s[..i])? };
    let rest = &s[i + "hundert".len()..];
    let tail = if rest.is_empty() { 0 } else { below_100(rest)? };
    Some(multiplier * 100 + tail)
}

/// The value of a German number word from 0 to 9999, if `word` is one.
pub(crate) fn number_word(word: &str) -> Option<u32> {
    if ARTICLES.contains(&word) {
        return None;
    }
    let (thousands, rest) = match word.find("tausend") {
        Some(i) => {
            let m = if i == 0 { 1 } else { below_100(&word[..i])? };
            (m * 1000, &word[i + "tausend".len()..])
        }
        None => (0, word),
    };
    let value = if rest.is_empty() {
        if thousands == 0 {
            return None;
        }
        thousands
    } else {
        thousands + below_1000(rest)?
    };
    (value <= 9999).then_some(value)
}

fn is_number(token: &str) -> bool {
    !token.is_empty() && token.chars().all(|c| c.is_ascii_digit())
}

/// Brings number words and digit forms of `tokens` (lowercased words) to one form.
pub(crate) fn canonical(tokens: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    for t in tokens {
        if is_number(&t) {
            let n = t.trim_start_matches('0');
            out.push(if n.is_empty() { "0" } else { n }.to_owned());
        } else if t == "uhr" && out.last().is_some_and(|p| is_number(p)) {
            // "8 Uhr 12" and "8.12 Uhr" both read "8 12".
        } else if let Some(v) = number_word(&t) {
            out.push(v.to_string());
        } else {
            out.push(t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_words_have_their_value() {
        let cases = [
            ("null", 0),
            ("eins", 1),
            ("zwei", 2),
            ("zwölf", 12),
            ("siebzehn", 17),
            ("zwanzig", 20),
            ("einundzwanzig", 21),
            ("dreiundzwanzig", 23),
            ("neunundneunzig", 99),
            ("hundert", 100),
            ("einhundert", 100),
            ("einhundertvier", 104),
            ("zweihundertachtundvierzig", 248),
            ("tausend", 1000),
            ("eintausend", 1000),
            ("zweitausenddreihundert", 2300),
            ("neunzehnhundertachtzig", 1980),
            ("neuntausendneunhundertneunundneunzig", 9999),
            ("dreissig", 30),
            ("dreißig", 30),
        ];
        for (w, v) in cases {
            assert_eq!(number_word(w), Some(v), "{w}");
        }
    }

    #[test]
    fn other_words_are_not_numbers() {
        for w in [
            "ein",
            "eine",
            "einen",
            "einem",
            "einer",
            "hund",
            "hunderte",
            "tausende",
            "zehntausend",
            "und",
            "achtung",
            "dreiundein",
            "einsam",
            "vierter",
            "",
        ] {
            assert_eq!(number_word(w), None, "{w}");
        }
    }

    fn c(words: &[&str]) -> Vec<String> {
        canonical(words.iter().map(|s| (*s).to_owned()).collect())
    }

    #[test]
    fn digits_and_words_meet_and_uhr_after_a_number_drops() {
        assert_eq!(c(&["acht", "uhr", "zwölf"]), c(&["8", "12", "uhr"]));
        assert_eq!(c(&["acht", "uhr", "zwölf"]), vec!["8", "12"]);
        assert_eq!(c(&["acht", "uhr", "fünf"]), c(&["8", "05"]));
        assert_eq!(c(&["dreiundzwanzig"]), c(&["23"]));
        assert_eq!(c(&["um", "uhr"]), vec!["um", "uhr"]);
        assert_eq!(c(&["007"]), vec!["7"]);
        assert_eq!(c(&["0"]), vec!["0"]);
        assert_eq!(c(&["ein", "mann"]), vec!["ein", "mann"]);
    }
}
