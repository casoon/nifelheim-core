//! Character bible (pipeline step 3), manual and deterministic part: figures with aliases,
//! role, relations, free-text speech notes, evidence anchors into the frozen text and an
//! uncertainty mark. Stored as a versioned sidecar bound to one extraction hash. No model,
//! no network. Findings and errors carry codes and ids, never manuscript text (NFR-08).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};

use serde::{Deserialize, Serialize};

use crate::{
    error::ProjectError,
    fsutil::write_atomic,
    manuscript::{BlockKind, Manuscript},
    text::collapse_whitespace,
};

pub const BIBLE_VERSION: u32 = 1;
/// Largest accepted bible document.
pub const MAX_BIBLE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_CHARACTERS: usize = 10_000;
pub const MAX_ALIASES: usize = 100;
pub const MAX_EVIDENCE: usize = 10_000;
pub const MAX_NAME_CHARS: usize = 200;
pub const MAX_NOTE_CHARS: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CharacterRole {
    Narrator,
    Character,
}

impl CharacterRole {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "narrator" => Some(Self::Narrator),
            "character" => Some(Self::Character),
            _ => None,
        }
    }
}

/// Directed relation to another figure, e.g. `("f0002", "sister")`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relation {
    /// Id of the other figure.
    pub to: String,
    /// Free-text kind of the relation.
    pub kind: String,
}

/// Evidence anchor: `[start, end)` in codepoints relative to the block start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub block: String,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Character {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub role: CharacterRole,
    #[serde(default)]
    pub relations: Vec<Relation>,
    /// Speech traits and style notes, free text.
    #[serde(default)]
    pub speech_notes: String,
    #[serde(default)]
    pub evidence: Vec<Evidence>,
    /// Reason why this entry is uncertain; `None` when it is settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertain: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterBible {
    pub version: u32,
    /// Hash of the frozen text the evidence refers to.
    pub extraction_sha256: String,
    pub characters: Vec<Character>,
}

/// Why a bible could not be edited. Codes only, never text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BibleError {
    #[error("name is empty or too long")]
    InvalidName,
    #[error("name or alias is already taken")]
    NameTaken,
    #[error("unknown figure")]
    UnknownCharacter,
    #[error("figure reference is ambiguous")]
    AmbiguousCharacter,
    #[error("a figure cannot relate to itself")]
    SelfRelation,
    #[error("relation exists already")]
    DuplicateRelation,
    #[error("relation kind is empty or too long")]
    InvalidRelation,
    #[error("unknown block")]
    UnknownBlock,
    #[error("range outside the block")]
    InvalidRange,
    #[error("text is too long")]
    NoteTooLong,
    #[error("limit reached")]
    Limit,
    #[error("bible belongs to another extraction")]
    ExtractionMismatch,
}

impl BibleError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidName => "invalid_name",
            Self::NameTaken => "name_taken",
            Self::UnknownCharacter => "unknown_character",
            Self::AmbiguousCharacter => "ambiguous_character",
            Self::SelfRelation => "self_relation",
            Self::DuplicateRelation => "duplicate_relation",
            Self::InvalidRelation => "invalid_relation",
            Self::UnknownBlock => "unknown_block",
            Self::InvalidRange => "invalid_range",
            Self::NoteTooLong => "note_too_long",
            Self::Limit => "limit_reached",
            Self::ExtractionMismatch => "extraction_mismatch",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BibleFindingCode {
    /// The bible was made for another extraction hash.
    ExtractionMismatch,
    DuplicateId,
    EmptyName,
    /// A name or alias occurs twice (case-insensitive, whitespace collapsed).
    DuplicateName,
    UnknownRelationTarget,
    SelfRelation,
    EmptyRelationKind,
    EvidenceUnknownBlock,
    EvidenceRangeInvalid,
    UncertainWithoutReason,
}

impl BibleFindingCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExtractionMismatch => "extraction_mismatch",
            Self::DuplicateId => "duplicate_id",
            Self::EmptyName => "empty_name",
            Self::DuplicateName => "duplicate_name",
            Self::UnknownRelationTarget => "unknown_relation_target",
            Self::SelfRelation => "self_relation",
            Self::EmptyRelationKind => "empty_relation_kind",
            Self::EvidenceUnknownBlock => "evidence_unknown_block",
            Self::EvidenceRangeInvalid => "evidence_range_invalid",
            Self::UncertainWithoutReason => "uncertain_without_reason",
        }
    }
}

/// A validation finding: code plus ids and offsets, no text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BibleFinding {
    pub code: BibleFindingCode,
    pub character: Option<String>,
    /// The other figure involved (duplicate name, relation target).
    pub other: Option<String>,
    pub block: Option<String>,
    pub start: Option<usize>,
    pub end: Option<usize>,
}

impl BibleFinding {
    fn new(code: BibleFindingCode, character: Option<&str>) -> Self {
        Self {
            code,
            character: character.map(str::to_owned),
            other: None,
            block: None,
            start: None,
            end: None,
        }
    }
}

fn norm(s: &str) -> String {
    collapse_whitespace(s).to_lowercase()
}

fn check_name(s: &str) -> Result<String, BibleError> {
    let name = collapse_whitespace(s);
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(BibleError::InvalidName);
    }
    Ok(name)
}

impl CharacterBible {
    pub fn new(extraction_sha256: impl Into<String>) -> Self {
        Self {
            version: BIBLE_VERSION,
            extraction_sha256: extraction_sha256.into(),
            characters: Vec::new(),
        }
    }

    /// Index of a figure by id, else by name or alias (case-insensitive).
    pub fn find(&self, reference: &str) -> Result<usize, BibleError> {
        if let Some(i) = self.characters.iter().position(|c| c.id == reference) {
            return Ok(i);
        }
        let key = norm(reference);
        let hits: Vec<usize> = self
            .characters
            .iter()
            .enumerate()
            .filter(|(_, c)| norm(&c.name) == key || c.aliases.iter().any(|a| norm(a) == key))
            .map(|(i, _)| i)
            .collect();
        match hits.as_slice() {
            [i] => Ok(*i),
            [] => Err(BibleError::UnknownCharacter),
            _ => Err(BibleError::AmbiguousCharacter),
        }
    }

    fn name_taken(&self, key: &str) -> bool {
        self.characters
            .iter()
            .any(|c| norm(&c.name) == key || c.aliases.iter().any(|a| norm(a) == key))
    }

    /// Adds a figure and returns its new id (`f0001`, `f0002`, ...).
    pub fn add_character(&mut self, name: &str, role: CharacterRole) -> Result<String, BibleError> {
        let name = check_name(name)?;
        if self.characters.len() >= MAX_CHARACTERS {
            return Err(BibleError::Limit);
        }
        if self.name_taken(&norm(&name)) {
            return Err(BibleError::NameTaken);
        }
        let next = self
            .characters
            .iter()
            .filter_map(|c| c.id.strip_prefix('f')?.parse::<u32>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        let id = format!("f{next:04}");
        self.characters.push(Character {
            id: id.clone(),
            name,
            aliases: Vec::new(),
            role,
            relations: Vec::new(),
            speech_notes: String::new(),
            evidence: Vec::new(),
            uncertain: None,
        });
        Ok(id)
    }

    pub fn add_alias(&mut self, reference: &str, alias: &str) -> Result<(), BibleError> {
        let i = self.find(reference)?;
        let alias = check_name(alias)?;
        if self.characters[i].aliases.len() >= MAX_ALIASES {
            return Err(BibleError::Limit);
        }
        if self.name_taken(&norm(&alias)) {
            return Err(BibleError::NameTaken);
        }
        self.characters[i].aliases.push(alias);
        Ok(())
    }

    pub fn add_relation(&mut self, from: &str, to: &str, kind: &str) -> Result<(), BibleError> {
        let i = self.find(from)?;
        let j = self.find(to)?;
        if i == j {
            return Err(BibleError::SelfRelation);
        }
        let kind = collapse_whitespace(kind);
        if kind.is_empty() || kind.chars().count() > MAX_NAME_CHARS {
            return Err(BibleError::InvalidRelation);
        }
        let to = self.characters[j].id.clone();
        let relations = &mut self.characters[i].relations;
        if relations.iter().any(|r| r.to == to && r.kind == kind) {
            return Err(BibleError::DuplicateRelation);
        }
        if relations.len() >= MAX_ALIASES {
            return Err(BibleError::Limit);
        }
        relations.push(Relation { to, kind });
        Ok(())
    }

    /// Adds an evidence anchor; `end` of `None` means the end of the block.
    pub fn add_evidence(
        &mut self,
        reference: &str,
        manuscript: &Manuscript,
        block: &str,
        start: usize,
        end: Option<usize>,
    ) -> Result<(), BibleError> {
        if self.extraction_sha256 != manuscript.extraction_sha256 {
            return Err(BibleError::ExtractionMismatch);
        }
        let i = self.find(reference)?;
        let b = manuscript.block(block).ok_or(BibleError::UnknownBlock)?;
        let end = end.unwrap_or_else(|| b.len());
        if start >= end || end > b.len() {
            return Err(BibleError::InvalidRange);
        }
        let ev = Evidence {
            block: b.id.clone(),
            start,
            end,
        };
        let list = &mut self.characters[i].evidence;
        if list.contains(&ev) {
            return Ok(());
        }
        if list.len() >= MAX_EVIDENCE {
            return Err(BibleError::Limit);
        }
        list.push(ev);
        Ok(())
    }

    pub fn set_role(&mut self, reference: &str, role: CharacterRole) -> Result<(), BibleError> {
        let i = self.find(reference)?;
        self.characters[i].role = role;
        Ok(())
    }

    pub fn set_speech_notes(&mut self, reference: &str, notes: &str) -> Result<(), BibleError> {
        let i = self.find(reference)?;
        if notes.chars().count() > MAX_NOTE_CHARS {
            return Err(BibleError::NoteTooLong);
        }
        self.characters[i].speech_notes = notes.to_owned();
        Ok(())
    }

    /// Marks a figure as uncertain with a reason, or clears the mark with `None`.
    pub fn set_uncertain(
        &mut self,
        reference: &str,
        reason: Option<&str>,
    ) -> Result<(), BibleError> {
        let i = self.find(reference)?;
        self.characters[i].uncertain = match reason {
            None => None,
            Some(r) => {
                let r = collapse_whitespace(r);
                if r.is_empty() || r.chars().count() > MAX_NOTE_CHARS {
                    return Err(BibleError::NoteTooLong);
                }
                Some(r)
            }
        };
        Ok(())
    }

    /// Checks the bible against the manuscript. The result is deterministic and carries only
    /// codes, figure ids, block ids and offsets.
    pub fn validate(&self, manuscript: &Manuscript) -> Vec<BibleFinding> {
        use BibleFindingCode as C;
        let mut out = Vec::new();
        let same_extraction = self.extraction_sha256 == manuscript.extraction_sha256;
        if !same_extraction {
            out.push(BibleFinding::new(C::ExtractionMismatch, None));
        }
        let mut ids = HashSet::new();
        for c in &self.characters {
            if !ids.insert(c.id.as_str()) {
                out.push(BibleFinding::new(C::DuplicateId, Some(&c.id)));
            }
        }
        let mut names: HashMap<String, &str> = HashMap::new();
        for c in &self.characters {
            for (n, _) in std::iter::once(&c.name)
                .chain(c.aliases.iter())
                .map(|n| (n, ()))
            {
                let key = norm(n);
                if key.is_empty() {
                    out.push(BibleFinding::new(C::EmptyName, Some(&c.id)));
                } else if let Some(first) = names.get(&key) {
                    let mut f = BibleFinding::new(C::DuplicateName, Some(&c.id));
                    f.other = Some((*first).to_owned());
                    out.push(f);
                } else {
                    names.insert(key, &c.id);
                }
            }
            if matches!(&c.uncertain, Some(r) if collapse_whitespace(r).is_empty()) {
                out.push(BibleFinding::new(C::UncertainWithoutReason, Some(&c.id)));
            }
            for r in &c.relations {
                if r.to == c.id {
                    out.push(BibleFinding::new(C::SelfRelation, Some(&c.id)));
                } else if !ids.contains(r.to.as_str()) {
                    let mut f = BibleFinding::new(C::UnknownRelationTarget, Some(&c.id));
                    f.other = Some(r.to.clone());
                    out.push(f);
                }
                if collapse_whitespace(&r.kind).is_empty() {
                    out.push(BibleFinding::new(C::EmptyRelationKind, Some(&c.id)));
                }
            }
            if same_extraction {
                for e in &c.evidence {
                    let mut f = BibleFinding::new(C::EvidenceUnknownBlock, Some(&c.id));
                    f.block = Some(e.block.clone());
                    f.start = Some(e.start);
                    f.end = Some(e.end);
                    match manuscript.block(&e.block) {
                        None => out.push(f),
                        Some(b) if e.start >= e.end || e.end > b.len() => {
                            f.code = C::EvidenceRangeInvalid;
                            out.push(f);
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        out
    }

    pub fn to_json(&self) -> Result<Vec<u8>, ProjectError> {
        serde_json::to_vec_pretty(self).map_err(|_| ProjectError::Bible("serialize"))
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, ProjectError> {
        if bytes.len() as u64 > MAX_BIBLE_BYTES {
            return Err(ProjectError::Bible("too large"));
        }
        let bible: Self =
            serde_json::from_slice(bytes).map_err(|_| ProjectError::Bible("malformed json"))?;
        if bible.version != BIBLE_VERSION {
            return Err(ProjectError::Bible("unsupported version"));
        }
        Ok(bible)
    }
}

/// Reads a bible file of bounded size.
pub fn read_bible(path: &Path) -> Result<CharacterBible, ProjectError> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() || meta.len() > MAX_BIBLE_BYTES {
        return Err(ProjectError::Bible("file size"));
    }
    CharacterBible::from_json(&std::fs::read(path)?)
}

/// Writes a bible atomically (temp file, fsync, rename).
pub fn write_bible(path: &Path, bible: &CharacterBible) -> Result<(), ProjectError> {
    write_atomic(path, &bible.to_json()?)
}

/// A name found in the text, offered as a suggestion only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Candidate {
    pub name: String,
    /// Occurrences in the text (headings excluded).
    pub count: usize,
    /// Occurrences next to a speech verb (`sagte X`, `X sagte`).
    pub speaker_hints: usize,
    /// First occurrence: block id and codepoint range relative to the block start.
    pub block: String,
    pub start: usize,
    pub end: usize,
}

/// Options of [`suggest_candidates`].
#[derive(Debug, Clone, Copy)]
pub struct SuggestOptions {
    /// Minimum number of occurrences for a word without a speaker hint.
    pub min_count: usize,
    /// Largest number of candidates returned.
    pub limit: usize,
}

impl Default for SuggestOptions {
    fn default() -> Self {
        Self {
            min_count: 2,
            limit: 50,
        }
    }
}

const SPEECH_VERBS: &[&str] = &[
    "sagte",
    "sprach",
    "rief",
    "fragte",
    "antwortete",
    "erwiderte",
    "flüsterte",
    "murmelte",
    "schrie",
    "meinte",
    "entgegnete",
    "brummte",
    "seufzte",
    "lachte",
    "sagt",
    "fragt",
    "ruft",
    "antwortet",
    "said",
    "asked",
    "replied",
    "answered",
    "whispered",
    "shouted",
    "cried",
    "muttered",
];

/// Capitalized words that start sentences without being names.
const STOP_WORDS: &[&str] = &[
    "der",
    "die",
    "das",
    "den",
    "dem",
    "des",
    "ein",
    "eine",
    "einen",
    "einem",
    "einer",
    "und",
    "oder",
    "aber",
    "doch",
    "denn",
    "dann",
    "da",
    "dort",
    "hier",
    "als",
    "wenn",
    "weil",
    "dass",
    "ob",
    "wie",
    "was",
    "wer",
    "wo",
    "wann",
    "warum",
    "wieso",
    "nein",
    "ja",
    "so",
    "nun",
    "noch",
    "nur",
    "auch",
    "schon",
    "nicht",
    "kein",
    "keine",
    "er",
    "sie",
    "es",
    "ich",
    "du",
    "wir",
    "ihr",
    "man",
    "mein",
    "meine",
    "dein",
    "deine",
    "sein",
    "seine",
    "ihre",
    "unser",
    "unsere",
    "mit",
    "von",
    "zu",
    "in",
    "im",
    "an",
    "am",
    "auf",
    "aus",
    "bei",
    "für",
    "über",
    "unter",
    "nach",
    "vor",
    "durch",
    "gegen",
    "ohne",
    "um",
    "bis",
    "seit",
    "dies",
    "diese",
    "dieser",
    "dieses",
    "jetzt",
    "heute",
    "gestern",
    "morgen",
    "vielleicht",
    "plötzlich",
    "niemand",
    "jemand",
    "alle",
    "alles",
    "nichts",
    "etwas",
    "the",
    "a",
    "an",
    "and",
    "or",
    "but",
    "he",
    "she",
    "it",
    "i",
    "we",
    "you",
    "they",
    "his",
    "her",
    "its",
    "their",
    "this",
    "that",
    "then",
    "there",
    "when",
    "what",
    "who",
    "yes",
    "no",
    "of",
    "to",
    "for",
    "with",
    "as",
    "at",
    "by",
    "on",
];

fn is_word_char(c: char) -> bool {
    c.is_alphabetic()
}

/// Splits into words (alphabetic runs, joined by an inner hyphen) with codepoint ranges.
fn words(chars: &[char]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !is_word_char(chars[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len()
            && (is_word_char(chars[i])
                || (chars[i] == '-'
                    && i + 1 < chars.len()
                    && is_word_char(chars[i + 1])
                    && i > start))
        {
            i += 1;
        }
        out.push((start, i));
    }
    out
}

/// True when the word at `start` opens a sentence: only whitespace, quotes and dashes lie
/// between it and the block start or a sentence-ending mark.
fn sentence_start(chars: &[char], start: usize) -> bool {
    let mut i = start;
    while i > 0 {
        let c = chars[i - 1];
        if c.is_whitespace() || "„“”\"»«‚‘’'(—–-".contains(c) {
            i -= 1;
        } else {
            return matches!(c, '.' | '!' | '?' | '…' | ':');
        }
    }
    true
}

fn is_capitalized(w: &str) -> bool {
    w.chars().next().is_some_and(char::is_uppercase)
}

/// Deterministic list of name candidates from the frozen text: capitalized words (not
/// function words) with their frequency, speaker hints from speech verbs and the first
/// occurrence. Words already known to `bible` (name or alias) are left out. Suggestions are
/// never applied automatically. Without a model this cannot tell names from capitalized
/// nouns; the counts are there for a human to judge.
pub fn suggest_candidates(
    manuscript: &Manuscript,
    bible: Option<&CharacterBible>,
    options: SuggestOptions,
) -> Vec<Candidate> {
    let known: HashSet<String> = bible
        .into_iter()
        .flat_map(|b| &b.characters)
        .flat_map(|c| std::iter::once(&c.name).chain(c.aliases.iter()))
        .map(|n| norm(n))
        .collect();
    let stop: HashSet<&str> = STOP_WORDS.iter().copied().collect();
    let mut found: BTreeMap<String, Candidate> = BTreeMap::new();
    let mut qualified: HashSet<String> = HashSet::new();
    for block in &manuscript.blocks {
        if matches!(block.kind, BlockKind::Heading { .. }) {
            continue;
        }
        let chars: Vec<char> = manuscript.block_text(block).chars().collect();
        let spans = words(&chars);
        let word = |k: usize| -> String { chars[spans[k].0..spans[k].1].iter().collect() };
        let is_verb = |k: usize| SPEECH_VERBS.contains(&word(k).to_lowercase().as_str());
        for (k, &(s, e)) in spans.iter().enumerate() {
            let w = word(k);
            if !is_capitalized(&w) || stop.contains(w.to_lowercase().as_str()) {
                continue;
            }
            if w.chars().count() < 2 || known.contains(&norm(&w)) {
                continue;
            }
            let hint = (k > 0 && is_verb(k - 1)) || (k + 1 < spans.len() && is_verb(k + 1));
            // A capitalized word at a sentence start proves nothing (nouns, function words);
            // a word is a candidate once it occurs in mid-sentence or next to a speech verb.
            let proves = hint || !sentence_start(&chars, s);
            let entry = found.entry(w.clone()).or_insert_with(|| Candidate {
                name: w,
                count: 0,
                speaker_hints: 0,
                block: block.id.clone(),
                start: s,
                end: e,
            });
            entry.count += 1;
            if hint {
                entry.speaker_hints += 1;
            }
            if proves {
                qualified.insert(entry.name.clone());
            }
        }
    }
    let mut list: Vec<Candidate> = found
        .into_values()
        .filter(|c| qualified.contains(&c.name))
        .filter(|c| c.speaker_hints > 0 || c.count >= options.min_count)
        .collect();
    list.sort_by(|a, b| {
        (b.speaker_hints > 0)
            .cmp(&(a.speaker_hints > 0))
            .then(b.count.cmp(&a.count))
            .then(a.block.cmp(&b.block))
            .then(a.start.cmp(&b.start))
            .then(a.name.cmp(&b.name))
    });
    list.truncate(options.limit);
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ImportFormat, import};

    const TEXT: &str = "# Kapitel\n\n\
        Anna ging zum Leuchtturm. „Wer ist da?“, rief Anna.\n\n\
        „Niemand“, sagte Bertram. Der Wind wehte. Bertram lachte nicht.\n\n\
        Am Ufer wartete Anna auf das Boot, und Bertram sah ihr nach.\n";

    fn manuscript() -> Manuscript {
        import(ImportFormat::Markdown, TEXT.as_bytes()).unwrap()
    }

    fn bible(m: &Manuscript) -> CharacterBible {
        CharacterBible::new(&m.extraction_sha256)
    }

    #[test]
    fn ids_are_stable_and_names_are_unique() {
        let m = manuscript();
        let mut b = bible(&m);
        assert_eq!(
            b.add_character("Anna", CharacterRole::Character).unwrap(),
            "f0001"
        );
        assert_eq!(
            b.add_character("  Bertram  ", CharacterRole::Character)
                .unwrap(),
            "f0002"
        );
        assert_eq!(
            b.add_character("anna", CharacterRole::Character),
            Err(BibleError::NameTaken)
        );
        assert_eq!(
            b.add_character("  ", CharacterRole::Character),
            Err(BibleError::InvalidName)
        );
        b.add_alias("f0001", "Annchen").unwrap();
        assert_eq!(
            b.add_alias("Bertram", "annchen"),
            Err(BibleError::NameTaken)
        );
        assert_eq!(b.find("ANNCHEN"), Ok(0));
        assert_eq!(b.find("Nobody"), Err(BibleError::UnknownCharacter));
        // Removing nothing: the next id continues after the highest one.
        assert_eq!(
            b.add_character("Narrator", CharacterRole::Narrator)
                .unwrap(),
            "f0003"
        );
    }

    #[test]
    fn relations_and_evidence_are_checked_on_entry() {
        let m = manuscript();
        let mut b = bible(&m);
        b.add_character("Anna", CharacterRole::Character).unwrap();
        b.add_character("Bertram", CharacterRole::Character)
            .unwrap();
        b.add_relation("Anna", "f0002", "friend").unwrap();
        assert_eq!(
            b.add_relation("Anna", "Bertram", "friend"),
            Err(BibleError::DuplicateRelation)
        );
        assert_eq!(
            b.add_relation("Anna", "Anna", "self"),
            Err(BibleError::SelfRelation)
        );
        assert_eq!(
            b.add_relation("Anna", "Nobody", "x"),
            Err(BibleError::UnknownCharacter)
        );

        let block = &m.blocks[1];
        let len = block.len();
        b.add_evidence("Anna", &m, &block.id, 0, Some(4)).unwrap();
        b.add_evidence("Anna", &m, &block.id, 0, Some(4)).unwrap();
        assert_eq!(b.characters[0].evidence.len(), 1, "no duplicate anchors");
        b.add_evidence("Anna", &m, &block.id, 2, None).unwrap();
        assert_eq!(b.characters[0].evidence[1].end, len);
        assert_eq!(
            b.add_evidence("Anna", &m, &block.id, 0, Some(len + 1)),
            Err(BibleError::InvalidRange)
        );
        assert_eq!(
            b.add_evidence("Anna", &m, &block.id, 3, Some(3)),
            Err(BibleError::InvalidRange)
        );
        assert_eq!(
            b.add_evidence("Anna", &m, "b9999", 0, Some(1)),
            Err(BibleError::UnknownBlock)
        );
        assert!(b.validate(&m).is_empty());
    }

    #[test]
    fn validate_reports_codes_without_text() {
        let m = manuscript();
        let mut b = bible(&m);
        b.add_character("Anna", CharacterRole::Character).unwrap();
        b.add_character("Bertram", CharacterRole::Character)
            .unwrap();
        // Hand-edited file: every kind of defect.
        b.characters[0].aliases.push("bertram".into());
        b.characters[0].aliases.push("  ".into());
        b.characters[0].relations.push(Relation {
            to: "f0042".into(),
            kind: "friend".into(),
        });
        b.characters[0].relations.push(Relation {
            to: "f0001".into(),
            kind: "self".into(),
        });
        b.characters[0].relations.push(Relation {
            to: "f0002".into(),
            kind: " ".into(),
        });
        b.characters[0].evidence.push(Evidence {
            block: "b9999".into(),
            start: 0,
            end: 1,
        });
        b.characters[0].evidence.push(Evidence {
            block: "b0002".into(),
            start: 5,
            end: 5000,
        });
        b.characters[1].id = "f0001".into();
        b.characters[1].uncertain = Some(" ".into());
        let codes: Vec<&str> = b.validate(&m).iter().map(|f| f.code.as_str()).collect();
        for expected in [
            "duplicate_id",
            "duplicate_name",
            "empty_name",
            "unknown_relation_target",
            "self_relation",
            "empty_relation_kind",
            "evidence_unknown_block",
            "evidence_range_invalid",
            "uncertain_without_reason",
        ] {
            assert!(codes.contains(&expected), "{expected} missing in {codes:?}");
        }
        let json = serde_json::to_string(&b.validate(&m)).unwrap();
        assert!(
            !json.contains("Anna") && !json.contains("Leuchtturm"),
            "{json}"
        );
    }

    #[test]
    fn a_bible_is_bound_to_its_extraction_hash() {
        let m = manuscript();
        let other = import(ImportFormat::Markdown, b"Anderer Text.\n").unwrap();
        let mut b = bible(&other);
        b.add_character("Anna", CharacterRole::Character).unwrap();
        let findings = b.validate(&m);
        assert_eq!(findings[0].code, BibleFindingCode::ExtractionMismatch);
        assert_eq!(
            b.add_evidence("Anna", &m, "b0001", 0, None),
            Err(BibleError::ExtractionMismatch)
        );
    }

    #[test]
    fn roundtrip_is_versioned_and_atomic() {
        let m = manuscript();
        let mut b = bible(&m);
        b.add_character("Anna", CharacterRole::Character).unwrap();
        b.set_speech_notes("Anna", "spricht knapp").unwrap();
        b.set_uncertain("Anna", Some("Alias unklar")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("figuren.json");
        write_bible(&path, &b).unwrap();
        assert_eq!(read_bible(&path).unwrap(), b);
        // No temp files are left behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

        let mut doc: serde_json::Value = serde_json::from_slice(&b.to_json().unwrap()).unwrap();
        doc["version"] = 99.into();
        assert_eq!(
            CharacterBible::from_json(doc.to_string().as_bytes()),
            Err(ProjectError::Bible("unsupported version"))
        );
        assert!(CharacterBible::from_json(b"{").is_err());
        b.set_uncertain("Anna", None).unwrap();
        assert!(b.characters[0].uncertain.is_none());
    }

    #[test]
    fn suggestions_are_deterministic_and_skip_known_names() {
        let m = manuscript();
        let list = suggest_candidates(&m, None, SuggestOptions::default());
        let names: Vec<&str> = list.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            list,
            suggest_candidates(&m, None, SuggestOptions::default())
        );
        let anna = list.iter().find(|c| c.name == "Anna").unwrap();
        let bertram = list.iter().find(|c| c.name == "Bertram").unwrap();
        assert_eq!(anna.speaker_hints, 1, "rief Anna");
        assert_eq!(bertram.speaker_hints, 2, "sagte Bertram, Bertram lachte");
        // Sentence-initial function words and single mentions are no candidates.
        assert!(
            !names.contains(&"Der") && !names.contains(&"Wer"),
            "{names:?}"
        );
        assert!(!names.contains(&"Niemand"), "{names:?}");
        // First occurrence anchors into the frozen text.
        let block = m.block(&anna.block).unwrap();
        let slice = m.slice(block, anna.start, anna.end).unwrap();
        assert_eq!(slice, "Anna");
        assert_eq!(anna.start, 0, "first mention opens the first block");

        let mut b = bible(&m);
        b.add_character("Anna", CharacterRole::Character).unwrap();
        b.add_alias("Anna", "Bertram").unwrap();
        let rest = suggest_candidates(&m, Some(&b), SuggestOptions::default());
        assert!(rest.iter().all(|c| c.name != "Anna" && c.name != "Bertram"));
        let one = suggest_candidates(
            &m,
            None,
            SuggestOptions {
                min_count: 2,
                limit: 1,
            },
        );
        assert_eq!(one.len(), 1);
    }

    #[test]
    fn suggestion_offsets_count_codepoints() {
        let m = import(
            ImportFormat::Markdown,
            "😀😀 Ihr Freund Ödön sagte nichts.\n".as_bytes(),
        )
        .unwrap();
        let list = suggest_candidates(&m, None, SuggestOptions::default());
        let c = list.iter().find(|c| c.name == "Ödön").unwrap();
        let block = m.block(&c.block).unwrap();
        assert_eq!(m.slice(block, c.start, c.end), Some("Ödön"));
    }
}
