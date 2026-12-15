//! Pronunciation dictionary (QA-01): global and project rules that rewrite the normalized
//! speech text before synthesis.
//!
//! Rules live in `pronunciation/dictionary.json`, once below the data directory (global) and
//! once in the project root (project). Application is pure: [`apply`] takes the normalized
//! speech text and returns a new string; the source text, the manuscript archive and the ONML
//! document are never touched. The order is deterministic: matches are ranked by priority
//! (higher first), then project before global, then longer search text, then rule id; a match
//! that overlaps a better-ranked one is dropped and reported as a finding. Replacements are
//! applied in one pass, a replacement is never searched again. Findings carry rule ids and
//! codepoint offsets, never text (NFR-08).

use std::{collections::BTreeMap, path::Path};

use nifelheim_domain::ProjectId;
use nifelheim_engine::Engine;
use nifelheim_project::write_atomic;
use serde::{Deserialize, Serialize};

use crate::{Core, CoreError, fsutil::resolve};

pub const DICTIONARY_DIR: &str = "pronunciation";
pub const DICTIONARY_FILE: &str = "dictionary.json";
pub const DICTIONARY_VERSION: u32 = 1;
pub const MAX_RULES: usize = 10_000;
pub const MAX_SEARCH_CHARS: usize = 200;
pub const MAX_REPLACEMENT_CHARS: usize = 1_000;
const MAX_FILE_BYTES: u64 = 16 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Global,
    Project,
}

impl Scope {
    pub fn name(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
        }
    }
}

fn yes() -> bool {
    true
}

/// One rule. `search` and `replacement` are user text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// `r0001`, ...; unique within one dictionary.
    pub id: String,
    pub search: String,
    pub replacement: String,
    /// Match only where the text is not continued by letters or digits (word boundaries).
    #[serde(default = "yes")]
    pub whole_word: bool,
    #[serde(default = "yes")]
    pub case_sensitive: bool,
    /// Higher wins an overlap.
    #[serde(default)]
    pub priority: i32,
}

/// Input of [`Core::add_pronunciation`].
#[derive(Debug, Clone)]
pub struct NewRule {
    pub search: String,
    pub replacement: String,
    pub whole_word: bool,
    pub case_sensitive: bool,
    pub priority: i32,
}

/// A versioned rule list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dictionary {
    pub version: u32,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

impl Default for Dictionary {
    fn default() -> Self {
        Self {
            version: DICTIONARY_VERSION,
            rules: Vec::new(),
        }
    }
}

fn valid_text(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
}

impl Dictionary {
    /// Parses and validates a dictionary file.
    pub fn from_json(bytes: &[u8]) -> Result<Self, CoreError> {
        let d: Self = serde_json::from_slice(bytes)
            .map_err(|_| CoreError::InvalidInput("pronunciation dictionary"))?;
        if d.version > DICTIONARY_VERSION {
            return Err(CoreError::InvalidInput("pronunciation dictionary version"));
        }
        if d.rules.len() > MAX_RULES {
            return Err(CoreError::InvalidInput("too many pronunciation rules"));
        }
        Ok(d)
    }

    pub fn to_json(&self) -> Result<Vec<u8>, CoreError> {
        let mut out = serde_json::to_vec_pretty(self)
            .map_err(|_| CoreError::InvalidInput("pronunciation dictionary"))?;
        out.push(b'\n');
        Ok(out)
    }

    pub fn add(&mut self, new: NewRule) -> Result<&Rule, CoreError> {
        if !valid_text(&new.search, MAX_SEARCH_CHARS) {
            return Err(CoreError::InvalidInput("pronunciation search text"));
        }
        if !valid_text(&new.replacement, MAX_REPLACEMENT_CHARS) {
            return Err(CoreError::InvalidInput("pronunciation replacement"));
        }
        if self.rules.len() >= MAX_RULES {
            return Err(CoreError::InvalidInput("too many pronunciation rules"));
        }
        let next = self
            .rules
            .iter()
            .filter_map(|r| r.id.strip_prefix('r')?.parse::<u32>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        self.rules.push(Rule {
            id: format!("r{next:04}"),
            search: new.search,
            replacement: new.replacement,
            whole_word: new.whole_word,
            case_sensitive: new.case_sensitive,
            priority: new.priority,
        });
        Ok(self.rules.last().expect("just pushed"))
    }

    pub fn remove(&mut self, id: &str) -> Result<Rule, CoreError> {
        let pos = self
            .rules
            .iter()
            .position(|r| r.id == id)
            .ok_or(CoreError::NotFound("pronunciation rule"))?;
        Ok(self.rules.remove(pos))
    }
}

/// A rule together with the dictionary it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedRule {
    pub scope: Scope,
    pub rule: Rule,
}

impl ScopedRule {
    /// `global:r0001` / `project:r0001`.
    pub fn key(&self) -> String {
        format!("{}:{}", self.scope.name(), self.rule.id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingCode {
    /// The search text is empty.
    EmptySearch,
    /// Two rules of one dictionary search the same text with the same options.
    DuplicateRule,
    /// A project rule hides a global rule with the same search text and options.
    OverriddenByProject,
    /// The replacement equals the search text.
    NoopReplacement,
    /// A match was dropped because it overlaps a better-ranked match.
    Overlap,
}

/// A finding: codes and rule keys, plus the input range for [`FindingCode::Overlap`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub code: FindingCode,
    /// Rule keys involved: the dropped or hidden rule first, the winner second.
    pub rules: Vec<String>,
    /// Codepoint range `[start, end)` in the input of the dropped match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<(usize, usize)>,
}

fn identity(r: &Rule) -> (String, bool, bool) {
    let search = if r.case_sensitive {
        r.search.clone()
    } else {
        r.search.to_lowercase()
    };
    (search, r.whole_word, r.case_sensitive)
}

/// Static findings of a merged rule set (no text needed).
pub fn check_rules(rules: &[ScopedRule]) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut seen: BTreeMap<(Scope, (String, bool, bool)), String> = BTreeMap::new();
    let mut project: BTreeMap<(String, bool, bool), String> = BTreeMap::new();
    for r in rules.iter().filter(|r| r.scope == Scope::Project) {
        project.entry(identity(&r.rule)).or_insert_with(|| r.key());
    }
    let order = |s: Scope| u8::from(s == Scope::Global);
    let mut sorted: Vec<&ScopedRule> = rules.iter().collect();
    sorted.sort_by(|a, b| (order(a.scope), &a.rule.id).cmp(&(order(b.scope), &b.rule.id)));
    for r in sorted {
        if r.rule.search.trim().is_empty() {
            out.push(Finding {
                code: FindingCode::EmptySearch,
                rules: vec![r.key()],
                range: None,
            });
            continue;
        }
        if r.rule.search == r.rule.replacement {
            out.push(Finding {
                code: FindingCode::NoopReplacement,
                rules: vec![r.key()],
                range: None,
            });
        }
        let id = identity(&r.rule);
        if let Some(first) = seen.get(&(r.scope, id.clone())) {
            out.push(Finding {
                code: FindingCode::DuplicateRule,
                rules: vec![r.key(), first.clone()],
                range: None,
            });
        } else {
            seen.insert((r.scope, id.clone()), r.key());
        }
        if r.scope == Scope::Global
            && let Some(winner) = project.get(&id)
        {
            out.push(Finding {
                code: FindingCode::OverriddenByProject,
                rules: vec![r.key(), winner.clone()],
                range: None,
            });
        }
    }
    out
}

/// Result of [`apply`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub text: String,
    /// Replacements made: rule key and codepoint range `[start, end)` in the input, by position.
    pub replacements: Vec<(String, usize, usize)>,
    /// Overlaps that were resolved by dropping the lower-ranked match.
    pub findings: Vec<Finding>,
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn same(a: char, b: char, case_sensitive: bool) -> bool {
    a == b || (!case_sensitive && a.to_lowercase().eq(b.to_lowercase()))
}

struct Candidate {
    rank: usize,
    start: usize,
    end: usize,
}

/// Applies `rules` to the normalized speech text. Deterministic; the input is not changed.
pub fn apply(text: &str, rules: &[ScopedRule]) -> Applied {
    let mut ranked: Vec<&ScopedRule> = rules
        .iter()
        .filter(|r| !r.rule.search.trim().is_empty())
        .collect();
    let order = |s: Scope| u8::from(s == Scope::Global);
    ranked.sort_by(|a, b| {
        (
            std::cmp::Reverse(a.rule.priority),
            order(a.scope),
            std::cmp::Reverse(a.rule.search.chars().count()),
            &a.rule.id,
        )
            .cmp(&(
                std::cmp::Reverse(b.rule.priority),
                order(b.scope),
                std::cmp::Reverse(b.rule.search.chars().count()),
                &b.rule.id,
            ))
    });
    let searches: Vec<Vec<char>> = ranked
        .iter()
        .map(|r| r.rule.search.chars().collect())
        .collect();
    let mut by_first: BTreeMap<char, Vec<usize>> = BTreeMap::new();
    for (rank, s) in searches.iter().enumerate() {
        by_first.entry(fold(s[0])).or_default().push(rank);
    }

    let chars: Vec<char> = text.chars().collect();
    let mut candidates = Vec::new();
    for start in 0..chars.len() {
        let Some(list) = by_first.get(&fold(chars[start])) else {
            continue;
        };
        for &rank in list {
            let (rule, search) = (&ranked[rank].rule, &searches[rank]);
            let end = start + search.len();
            if end > chars.len()
                || !search
                    .iter()
                    .zip(&chars[start..end])
                    .all(|(a, b)| same(*a, *b, rule.case_sensitive))
            {
                continue;
            }
            if rule.whole_word {
                let left =
                    search[0].is_alphanumeric() && start > 0 && chars[start - 1].is_alphanumeric();
                let right = search[search.len() - 1].is_alphanumeric()
                    && end < chars.len()
                    && chars[end].is_alphanumeric();
                if left || right {
                    continue;
                }
            }
            candidates.push(Candidate { rank, start, end });
        }
    }

    // Best rank first, then position; accept what does not overlap an accepted match.
    candidates.sort_by_key(|c| (c.rank, c.start));
    let mut accepted: BTreeMap<usize, (usize, usize)> = BTreeMap::new(); // start -> (end, rank)
    let mut findings = Vec::new();
    for c in &candidates {
        let before = accepted.range(..c.end).next_back();
        let clash = before.filter(|(_, (end, _))| *end > c.start);
        if let Some((_, (_, winner))) = clash {
            findings.push(Finding {
                code: FindingCode::Overlap,
                rules: vec![ranked[c.rank].key(), ranked[*winner].key()],
                range: Some((c.start, c.end)),
            });
        } else {
            accepted.insert(c.start, (c.end, c.rank));
        }
    }
    findings.sort_by(|a, b| (a.range, &a.rules).cmp(&(b.range, &b.rules)));

    let mut out = String::with_capacity(text.len());
    let mut replacements = Vec::new();
    let mut pos = 0;
    for (&start, &(end, rank)) in &accepted {
        out.extend(&chars[pos..start]);
        out.push_str(&ranked[rank].rule.replacement);
        replacements.push((ranked[rank].key(), start, end));
        pos = end;
    }
    out.extend(&chars[pos..]);
    Applied {
        text: out,
        replacements,
        findings,
    }
}

/// Which dictionary a command addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictionaryScope {
    Global,
    Project(ProjectId),
}

fn read_dictionary(path: &Path) -> Result<Dictionary, CoreError> {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() <= MAX_FILE_BYTES => {
            Dictionary::from_json(&std::fs::read(path)?)
        }
        Ok(_) => Err(CoreError::InvalidInput("pronunciation dictionary")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Dictionary::default()),
        Err(e) => Err(e.into()),
    }
}

fn write_dictionary(path: &Path, dict: &Dictionary) -> Result<(), CoreError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_atomic(path, &dict.to_json()?)?;
    Ok(())
}

impl<E: Engine + 'static> Core<E> {
    async fn dictionary_path(
        &self,
        scope: DictionaryScope,
    ) -> Result<std::path::PathBuf, CoreError> {
        let root = match scope {
            DictionaryScope::Global => self.inner.data_dir().to_path_buf(),
            DictionaryScope::Project(id) => {
                let record = self.inner.store.get_project(id).await?;
                resolve(&self.inner.projects_root(), &record.rel_path)
            }
        };
        Ok(root.join(DICTIONARY_DIR).join(DICTIONARY_FILE))
    }

    async fn blocking_dict<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> Result<T, CoreError> + Send + 'static,
    ) -> Result<T, CoreError> {
        tokio::task::spawn_blocking(f)
            .await
            .map_err(|_| CoreError::InvalidInput("task"))?
    }

    /// The rules of one dictionary (empty if the file does not exist yet).
    pub async fn list_pronunciation(
        &self,
        scope: DictionaryScope,
    ) -> Result<Dictionary, CoreError> {
        let path = self.dictionary_path(scope).await?;
        self.blocking_dict(move || read_dictionary(&path)).await
    }

    /// Adds a rule and returns it with its new id.
    pub async fn add_pronunciation(
        &self,
        scope: DictionaryScope,
        new: NewRule,
    ) -> Result<Rule, CoreError> {
        let path = self.dictionary_path(scope).await?;
        let _guard = self.inner.pronunciation_lock.lock().await;
        self.blocking_dict(move || {
            let mut dict = read_dictionary(&path)?;
            let rule = dict.add(new)?.clone();
            write_dictionary(&path, &dict)?;
            Ok(rule)
        })
        .await
    }

    pub async fn remove_pronunciation(
        &self,
        scope: DictionaryScope,
        id: &str,
    ) -> Result<Rule, CoreError> {
        let path = self.dictionary_path(scope).await?;
        let id = id.to_owned();
        let _guard = self.inner.pronunciation_lock.lock().await;
        self.blocking_dict(move || {
            let mut dict = read_dictionary(&path)?;
            let rule = dict.remove(&id)?;
            write_dictionary(&path, &dict)?;
            Ok(rule)
        })
        .await
    }

    /// Global rules plus, with a project, its rules, in a stable order (project first).
    pub async fn pronunciation_rules(
        &self,
        project: Option<ProjectId>,
    ) -> Result<Vec<ScopedRule>, CoreError> {
        let mut out = Vec::new();
        if let Some(id) = project {
            let dict = self
                .list_pronunciation(DictionaryScope::Project(id))
                .await?;
            out.extend(dict.rules.into_iter().map(|rule| ScopedRule {
                scope: Scope::Project,
                rule,
            }));
        }
        let dict = self.list_pronunciation(DictionaryScope::Global).await?;
        out.extend(dict.rules.into_iter().map(|rule| ScopedRule {
            scope: Scope::Global,
            rule,
        }));
        Ok(out)
    }

    /// Applies the rules to the normalized speech text. Source files are not touched.
    pub async fn apply_pronunciation(
        &self,
        project: Option<ProjectId>,
        text: &str,
    ) -> Result<Applied, CoreError> {
        let rules = self.pronunciation_rules(project).await?;
        Ok(apply(text, &rules))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(id: &str, search: &str, replacement: &str) -> Rule {
        Rule {
            id: id.into(),
            search: search.into(),
            replacement: replacement.into(),
            whole_word: true,
            case_sensitive: true,
            priority: 0,
        }
    }

    fn scoped(scope: Scope, rule: Rule) -> ScopedRule {
        ScopedRule { scope, rule }
    }

    #[test]
    fn replaces_whole_words_only() {
        let rules = [scoped(Scope::Global, rule("r0001", "API", "A P I"))];
        let a = apply("Die API, nicht die APIs oder RAPID.", &rules);
        assert_eq!(a.text, "Die A P I, nicht die APIs oder RAPID.");
        assert_eq!(a.replacements, vec![("global:r0001".to_owned(), 4, 7)]);
    }

    #[test]
    fn substring_rules_ignore_word_boundaries_and_case_can_be_folded() {
        let mut r = rule("r0001", "sql", "Sequel");
        r.whole_word = false;
        r.case_sensitive = false;
        let a = apply("MySQL und SQLite", &[scoped(Scope::Global, r)]);
        assert_eq!(a.text, "MySequel und Sequelite");
    }

    #[test]
    fn symbols_at_the_edge_do_not_need_boundaries() {
        let a = apply(
            "C++ ist alt, C+ nicht.",
            &[scoped(Scope::Global, rule("r1", "C++", "C plus plus"))],
        );
        assert_eq!(a.text, "C plus plus ist alt, C+ nicht.");
    }

    #[test]
    fn priority_then_project_then_length_decide_overlaps() {
        let mut high = rule("r0002", "Open", "Oopen");
        high.priority = 5;
        let rules = [
            scoped(Scope::Global, rule("r0001", "Open Source", "Oupen Sors")),
            scoped(Scope::Global, high),
        ];
        let a = apply("Open Source", &rules);
        assert_eq!(a.text, "Oopen Source");
        assert_eq!(a.findings.len(), 1);
        assert_eq!(a.findings[0].code, FindingCode::Overlap);
        assert_eq!(a.findings[0].rules, ["global:r0001", "global:r0002"]);
        assert_eq!(a.findings[0].range, Some((0, 11)));

        // Same priority: project beats global even though the global search is longer.
        let rules = [
            scoped(Scope::Global, rule("r0001", "Open Source", "Oupen Sors")),
            scoped(Scope::Project, rule("r0001", "Open", "Oopen")),
        ];
        assert_eq!(apply("Open Source", &rules).text, "Oopen Source");
        // Same priority and scope: the longer search wins.
        let rules = [
            scoped(Scope::Global, rule("r0001", "Open", "Oopen")),
            scoped(Scope::Global, rule("r0002", "Open Source", "Oupen Sors")),
        ];
        assert_eq!(apply("Open Source", &rules).text, "Oupen Sors");
    }

    #[test]
    fn result_does_not_depend_on_rule_order() {
        let a = [
            scoped(Scope::Global, rule("r0001", "ab", "X")),
            scoped(Scope::Global, rule("r0002", "bc", "Y")),
        ];
        let mut b = a.clone();
        b.reverse();
        let w = |rules: &[ScopedRule]| {
            let mut r = rules.to_vec();
            r.iter_mut().for_each(|s| s.rule.whole_word = false);
            apply("abc", &r)
        };
        assert_eq!(w(&a), w(&b));
    }

    #[test]
    fn replacements_are_not_searched_again() {
        let rules = [
            scoped(Scope::Global, rule("r0001", "a", "b")),
            scoped(Scope::Global, rule("r0002", "b", "c")),
        ];
        assert_eq!(apply("a b", &rules).text, "b c");
    }

    #[test]
    fn offsets_count_codepoints() {
        let a = apply(
            "Ä😀 API",
            &[scoped(Scope::Global, rule("r0001", "API", "X"))],
        );
        assert_eq!(a.text, "Ä😀 X");
        assert_eq!(a.replacements[0].1, 3);
    }

    #[test]
    fn static_findings() {
        let mut empty = rule("r0004", " ", "x");
        empty.search = " ".into();
        let rules = [
            scoped(Scope::Global, rule("r0001", "API", "A P I")),
            scoped(Scope::Global, rule("r0002", "API", "Api")),
            scoped(Scope::Global, rule("r0003", "SQL", "SQL")),
            scoped(Scope::Project, rule("r0001", "API", "ei pi ai")),
            scoped(Scope::Project, empty),
        ];
        let codes: Vec<_> = check_rules(&rules)
            .into_iter()
            .map(|f| (f.code, f.rules))
            .collect();
        assert!(codes.contains(&(
            FindingCode::DuplicateRule,
            vec!["global:r0002".into(), "global:r0001".into()]
        )));
        assert!(codes.contains(&(FindingCode::NoopReplacement, vec!["global:r0003".into()])));
        assert!(codes.contains(&(
            FindingCode::OverriddenByProject,
            vec!["global:r0001".into(), "project:r0001".into()]
        )));
        assert!(codes.contains(&(FindingCode::EmptySearch, vec!["project:r0004".into()])));
    }

    #[test]
    fn dictionary_add_remove_and_limits() {
        let new = |s: &str, r: &str| NewRule {
            search: s.into(),
            replacement: r.into(),
            whole_word: true,
            case_sensitive: true,
            priority: 0,
        };
        let mut d = Dictionary::default();
        assert_eq!(d.add(new("API", "A P I")).unwrap().id, "r0001");
        assert_eq!(d.add(new("SQL", "Sequel")).unwrap().id, "r0002");
        d.remove("r0001").unwrap();
        assert_eq!(d.add(new("CPU", "C P U")).unwrap().id, "r0003");
        assert!(d.add(new("  ", "x")).is_err());
        assert!(d.add(new("x", "")).is_err());
        assert!(d.add(new("a\nb", "x")).is_err());
        assert!(d.remove("r9999").is_err());
        let json = d.to_json().unwrap();
        assert_eq!(Dictionary::from_json(&json).unwrap(), d);
        assert!(Dictionary::from_json(br#"{"version":99,"rules":[]}"#).is_err());
    }
}
