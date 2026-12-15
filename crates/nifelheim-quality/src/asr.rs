//! Target text against ASR transcript (`QA-02`): word-level alignment, omissions, repetitions
//! and word error rate. ASR output is never perfect (numbers written as digits, names), so
//! single deviations are tolerated by the limits and only runs count as findings.

use serde::{Deserialize, Serialize};

use crate::report::{Finding, FindingCode};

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

/// Lowercased words: letters and digits are kept, everything else separates.
pub fn normalize_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() {
            cur.extend(c.to_lowercase());
        } else if !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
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
    fn empty_sides() {
        assert_eq!(compare_text("", "", &AsrLimits::default()).wer, 0.0);
        let c = compare_text("Ein Satz hier.", "", &AsrLimits::default());
        assert_eq!(c.wer, 1.0);
        assert_eq!(c.omissions, vec![Omission { at: 0, words: 3 }]);
    }
}
