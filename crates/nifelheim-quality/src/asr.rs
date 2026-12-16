//! Target text against ASR transcript (`QA-02`): word-level alignment, omissions, repetitions
//! and word error rate. ASR output is never perfect (numbers written as digits, names), so
//! single deviations are tolerated by the limits and only runs count as findings.

use serde::{Deserialize, Serialize};

use crate::{
    check::CheckFinding,
    report::{Finding, FindingCode},
};

/// Maximum words per side; longer texts are compared in their first words only and reported
/// by the caller as segments that should be split.
const MAX_WORDS: usize = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AsrLimits {
    /// A run of at least this many target words missing from the transcript is an omission.
    pub min_omitted_words: usize,
    /// For target texts up to this many words, a single missing word already counts.
    pub short_text_words: usize,
    /// Longest n-gram searched for immediate repetition.
    pub max_repeat_ngram: usize,
    /// Word error rate above which the transcript is called a mismatch.
    ///
    /// Basis of the default 0.35: whisper.cpp `large-v3-turbo` on 50 real renders (25 German
    /// sentences of 4 to 13 words, two takes each, Qwen3-TTS 1.7B Base 8bit): median WER 0, no
    /// genuine speech error, maximum 0.27, caused by the recognizer writing numerals as digits
    /// ("acht Uhr zwölf" as "8.12"). Omissions of two or more words are caught by
    /// `min_omitted_words` before this limit matters; it is the net for scattered errors. Numerals
    /// no longer count against it: [`normalize_words`] brings number words and digits together.
    pub max_wer: f64,
}

impl Default for AsrLimits {
    fn default() -> Self {
        Self {
            min_omitted_words: 2,
            short_text_words: 4,
            max_repeat_ngram: 8,
            max_wer: 0.35,
        }
    }
}

/// Target words missing from the transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Omission {
    /// Index of the first missing word in the normalized target text.
    pub at: usize,
    pub words: usize,
}

/// A run of the transcript repeated immediately that the target text does not repeat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repetition {
    /// Index of the first word of the repeated run in the normalized transcript.
    pub at: usize,
    /// Words in the repeated run.
    pub ngram: usize,
    /// Consecutive occurrences (at least 2).
    pub copies: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AsrComparison {
    pub target_words: usize,
    pub transcript_words: usize,
    pub wer: f64,
    pub omissions: Vec<Omission>,
    pub repetitions: Vec<Repetition>,
}

/// Lowercased words as they are written: letters and digits are kept, everything else
/// separates. A dot inside a number that groups thousands ("1.000") does not separate.
pub(crate) fn words(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_alphanumeric() {
            cur.extend(c.to_lowercase());
        } else {
            let thousands = c == '.'
                && (1..=3).contains(&cur.len())
                && cur.chars().all(|d| d.is_ascii_digit())
                && chars
                    .get(i + 1..i + 4)
                    .is_some_and(|g| g.iter().all(char::is_ascii_digit))
                && !chars.get(i + 4).is_some_and(char::is_ascii_digit);
            if !thousands && !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
        }
        i += 1;
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// Number of words of `text` as written.
pub fn count_words(text: &str) -> usize {
    words(text).len()
}

/// The words of `text` for comparison: lowercased, and German number words and digit forms
/// brought to one form (0 to 9999, times such as "8.12" or "acht Uhr zwölf"; see
/// [`crate::numerals`]).
pub fn normalize_words(text: &str) -> Vec<String> {
    crate::numerals::canonical(words(text))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Match,
    Sub,
    Del,
    Ins,
}

/// Minimal edit script from `a` (target) to `b` (transcript). Ties prefer match/substitution,
/// then deletion, so a missing phrase shows up as one run of deletions.
fn align(a: &[String], b: &[String]) -> Vec<Op> {
    let (n, m) = (a.len(), b.len());
    let w = m + 1;
    let mut d = vec![0u32; (n + 1) * w];
    for i in 0..=n {
        d[i * w] = i as u32;
    }
    for (j, cell) in d.iter_mut().enumerate().take(m + 1) {
        *cell = j as u32;
    }
    for i in 1..=n {
        for j in 1..=m {
            let sub = d[(i - 1) * w + j - 1] + u32::from(a[i - 1] != b[j - 1]);
            let del = d[(i - 1) * w + j] + 1;
            let ins = d[i * w + j - 1] + 1;
            d[i * w + j] = sub.min(del).min(ins);
        }
    }
    let (mut i, mut j) = (n, m);
    let mut ops = Vec::with_capacity(n.max(m));
    while i > 0 || j > 0 {
        let here = d[i * w + j];
        if i > 0 && j > 0 {
            let same = a[i - 1] == b[j - 1];
            if d[(i - 1) * w + j - 1] + u32::from(!same) == here {
                ops.push(if same { Op::Match } else { Op::Sub });
                i -= 1;
                j -= 1;
                continue;
            }
        }
        if i > 0 && d[(i - 1) * w + j] + 1 == here {
            ops.push(Op::Del);
            i -= 1;
        } else {
            ops.push(Op::Ins);
            j -= 1;
        }
    }
    ops.reverse();
    ops
}

fn has_repeat(words: &[String], ngram: &[String], copies: usize) -> bool {
    let n = ngram.len();
    (0..words.len()).any(|s| {
        s + n * copies <= words.len()
            && (0..copies).all(|k| words[s + k * n..s + (k + 1) * n] == *ngram)
    })
}

fn repetitions(target: &[String], ist: &[String], max_ngram: usize) -> Vec<Repetition> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < ist.len() {
        let mut found = None;
        for n in (1..=max_ngram.min((ist.len() - i) / 2)).rev() {
            let gram = &ist[i..i + n];
            let mut copies = 1;
            while i + (copies + 1) * n <= ist.len()
                && ist[i + copies * n..i + (copies + 1) * n] == *gram
            {
                copies += 1;
            }
            if copies >= 2 {
                found = Some((n, copies));
                break;
            }
        }
        match found {
            Some((n, copies)) => {
                if !has_repeat(target, &ist[i..i + n], copies) {
                    out.push(Repetition {
                        at: i,
                        ngram: n,
                        copies,
                    });
                }
                i += n * copies;
            }
            None => i += 1,
        }
    }
    out
}

/// Compares the target text with the ASR transcript.
pub fn compare_text(target: &str, transcript: &str, limits: &AsrLimits) -> AsrComparison {
    let mut a = normalize_words(target);
    let mut b = normalize_words(transcript);
    a.truncate(MAX_WORDS);
    b.truncate(MAX_WORDS);
    let ops = align(&a, &b);
    let errors = ops.iter().filter(|o| **o != Op::Match).count();
    let wer = if a.is_empty() {
        if b.is_empty() { 0.0 } else { 1.0 }
    } else {
        (errors as f64 / a.len() as f64 * 10_000.0).round() / 10_000.0
    };

    let min_run = if a.len() <= limits.short_text_words {
        1
    } else {
        limits.min_omitted_words.max(1)
    };
    let mut omissions = Vec::new();
    let (mut ti, mut run_at, mut run) = (0usize, 0usize, 0usize);
    for op in ops.iter().chain([&Op::Match]) {
        if *op == Op::Del {
            if run == 0 {
                run_at = ti;
            }
            run += 1;
        } else if run > 0 {
            if run >= min_run {
                omissions.push(Omission {
                    at: run_at,
                    words: run,
                });
            }
            run = 0;
        }
        if matches!(op, Op::Match | Op::Sub | Op::Del) {
            ti += 1;
        }
    }
    AsrComparison {
        target_words: a.len(),
        transcript_words: b.len(),
        wer,
        omissions,
        repetitions: repetitions(&a, &b, limits.max_repeat_ngram.max(1)),
    }
}

impl AsrComparison {
    /// The findings as book check findings of one segment: `Q-01` omitted words (value: words,
    /// limit: the run length that counts), `Q-02` repetitions (value: number of runs), `Q-03`
    /// word error rate over its limit. One finding per rule.
    pub fn check_findings(&self, segment: &str, limits: &AsrLimits) -> Vec<CheckFinding> {
        let mut out = Vec::new();
        if !self.omissions.is_empty() {
            let words: usize = self.omissions.iter().map(|o| o.words).sum();
            out.push(CheckFinding::transcript(
                "Q-01",
                segment,
                words as f64,
                limits.min_omitted_words as f64,
            ));
        }
        if !self.repetitions.is_empty() {
            out.push(CheckFinding::transcript(
                "Q-02",
                segment,
                self.repetitions.len() as f64,
                1.0,
            ));
        }
        if self.wer > limits.max_wer {
            out.push(CheckFinding::transcript(
                "Q-03",
                segment,
                self.wer,
                limits.max_wer,
            ));
        }
        out
    }

    /// Findings of this comparison under `limits`.
    pub fn findings(&self, limits: &AsrLimits) -> Vec<Finding> {
        let mut out: Vec<Finding> = self
            .omissions
            .iter()
            .map(|o| Finding::error(FindingCode::Omission).span(o.at as u64, o.words as u64))
            .collect();
        out.extend(self.repetitions.iter().map(|r| {
            Finding::error(FindingCode::Repetition)
                .span(r.at as u64, (r.ngram * r.copies) as u64)
                .value(r.copies as f64, 1.0)
        }));
        if self.wer > limits.max_wer {
            out.push(
                Finding::error(FindingCode::TranscriptMismatch).value(self.wer, limits.max_wer),
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: &str = "Der alte Mann ging langsam durch den dunklen Wald und sang leise.";

    fn cmp(ist: &str) -> AsrComparison {
        compare_text(TARGET, ist, &AsrLimits::default())
    }

    #[test]
    fn identical_text_is_clean_despite_punctuation_and_case() {
        let c = cmp("der alte mann ging langsam durch den dunklen wald und sang leise");
        assert_eq!(c.wer, 0.0);
        assert!(c.omissions.is_empty() && c.repetitions.is_empty());
        assert!(c.findings(&AsrLimits::default()).is_empty());
    }

    #[test]
    fn a_missing_phrase_is_one_omission_with_position() {
        let c = cmp("Der alte Mann ging und sang leise.");
        assert_eq!(c.omissions, vec![Omission { at: 4, words: 5 }]);
        assert!(c.repetitions.is_empty());
    }

    #[test]
    fn a_single_missing_word_is_tolerated_in_a_long_text() {
        let c = cmp("Der alte Mann ging langsam durch den Wald und sang leise.");
        assert!(c.omissions.is_empty());
        assert!(c.wer > 0.0);
    }

    #[test]
    fn a_single_missing_word_counts_in_a_short_text() {
        let c = compare_text("Guten Morgen Anna", "Guten Anna", &AsrLimits::default());
        assert_eq!(c.omissions, vec![Omission { at: 1, words: 1 }]);
    }

    #[test]
    fn an_immediate_repetition_is_found() {
        let c =
            cmp("Der alte Mann ging langsam durch den dunklen Wald und sang leise und sang leise.");
        assert_eq!(
            c.repetitions,
            vec![Repetition {
                at: 9,
                ngram: 3,
                copies: 2
            }]
        );
        assert!(c.omissions.is_empty());
    }

    #[test]
    fn a_repetition_that_is_in_the_target_is_not_a_finding() {
        let c = compare_text(
            "Es war sehr sehr kalt.",
            "Es war sehr sehr kalt.",
            &AsrLimits::default(),
        );
        assert!(c.repetitions.is_empty());
        let c = compare_text(
            "Es war sehr kalt.",
            "Es war sehr sehr kalt.",
            &AsrLimits::default(),
        );
        assert_eq!(c.repetitions.len(), 1);
    }

    #[test]
    fn an_unrelated_transcript_is_a_mismatch() {
        let c = cmp("Heute scheint die Sonne über dem See.");
        let f = c.findings(&AsrLimits::default());
        assert!(f.iter().any(|f| f.code == FindingCode::TranscriptMismatch));
    }

    #[test]
    fn digits_and_number_words_are_the_same_words() {
        let l = AsrLimits::default();
        let pairs = [
            (
                "Es war acht Uhr zwölf, als er ging.",
                "Es war 8.12 Uhr, als er ging.",
            ),
            (
                "Es war acht Uhr zwölf, als er ging.",
                "Es war 8:12, als er ging.",
            ),
            ("Dreiundzwanzig Schüler warteten.", "23 Schüler warteten."),
            (
                "Das kostet eintausendzweihundert Euro.",
                "Das kostet 1.200 Euro.",
            ),
            (
                "Im Jahr neunzehnhundertachtzig begann es.",
                "Im Jahr 1980 begann es.",
            ),
            ("Um acht Uhr fünf kam der Zug.", "Um 8.05 Uhr kam der Zug."),
            ("Es waren hundert Mann.", "Es waren 100 Mann."),
        ];
        for (target, heard) in pairs {
            let c = compare_text(target, heard, &l);
            assert_eq!(c.wer, 0.0, "{target} / {heard}");
            assert!(c.findings(&l).is_empty());
        }
        // A wrong number is still a deviation.
        let c = compare_text("Es war acht Uhr zwölf.", "Es war 8.13 Uhr.", &l);
        assert!(c.wer > 0.0);
        // The article "ein" stays a word.
        assert_ne!(normalize_words("ein Mann"), normalize_words("zwei Mann"));
    }

    #[test]
    fn the_numeral_case_that_gave_wer_0_27_is_clean() {
        // 11 words with one numeral pair: it counted as two errors before.
        let target = "Der Zug fuhr pünktlich um acht Uhr zwölf aus dem Bahnhof ab";
        let heard = "Der Zug fuhr pünktlich um 8.12 Uhr aus dem Bahnhof ab";
        assert_eq!(compare_text(target, heard, &AsrLimits::default()).wer, 0.0);
    }

    #[test]
    fn check_findings_name_rules_segment_value_and_limit_without_text() {
        let l = AsrLimits::default();
        let c = cmp("Der alte Mann ging und sang leise.");
        let f = c.check_findings("s7", &l);
        // Five of twelve words missing: an omission, and a word error rate over the limit.
        let ids: Vec<_> = f.iter().map(|f| f.rule.as_str()).collect();
        assert_eq!(ids, ["Q-01", "Q-03"]);
        let q1 = &f[0];
        assert_eq!(
            (q1.scope.as_str(), q1.value, q1.limit),
            ("segment:s7", Some(5.0), Some(2.0))
        );
        assert!(q1.blocks());
        let c =
            cmp("Der alte Mann ging langsam durch den dunklen Wald und sang leise und sang leise.");
        assert_eq!(c.check_findings("s7", &l)[0].rule, "Q-02");
        let c = compare_text("Heute scheint die Sonne.", "Gestern regnete es sehr.", &l);
        assert!(c.check_findings("s8", &l).iter().any(|f| f.rule == "Q-03"));
        assert!(
            compare_text("Ein Satz hier jetzt.", "Ein Satz hier jetzt.", &l)
                .check_findings("s9", &l)
                .is_empty()
        );
    }

    #[test]
    fn empty_sides() {
        assert_eq!(compare_text("", "", &AsrLimits::default()).wer, 0.0);
        let c = compare_text("Ein Satz hier.", "", &AsrLimits::default());
        assert_eq!(c.wer, 1.0);
        assert_eq!(c.omissions, vec![Omission { at: 0, words: 3 }]);
    }
}
