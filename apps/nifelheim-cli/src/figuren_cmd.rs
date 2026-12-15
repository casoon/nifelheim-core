//! `nifelheim onml figuren`: character bible (pipeline step 3, manual part). Thin adapter over
//! `nifelheim_core::manuscript`; the bible is a sidecar file bound to the extraction hash of
//! the manuscript. Findings carry codes and ids only (NFR-08).

use std::path::{Path, PathBuf};

use nifelheim_core::manuscript::{
    BibleError, CharacterBible, CharacterRole, SuggestOptions, read_bible, suggest_candidates,
    write_bible,
};
use serde_json::json;

use crate::{
    cli::{FigurenArgs, FigurenCommand, RoleArg},
    error::{CliError, EXIT_INVALID_INPUT},
    onml_cmd::read_manuscript,
};

impl From<BibleError> for CliError {
    fn from(e: BibleError) -> Self {
        CliError::new(EXIT_INVALID_INPUT, e.code(), e.to_string())
    }
}

fn role(r: RoleArg) -> CharacterRole {
    match r {
        RoleArg::Narrator => CharacterRole::Narrator,
        RoleArg::Character => CharacterRole::Character,
    }
}

/// `buch.md` -> `buch.figuren.json`.
fn default_bible_path(source: &Path) -> PathBuf {
    source.with_extension("figuren.json")
}

pub fn run(args: FigurenArgs, json: bool) -> Result<(), CliError> {
    let (_, _, manuscript) = read_manuscript(&args.source)?;
    let path = args
        .bible
        .unwrap_or_else(|| default_bible_path(&args.source));
    let existing = if path.exists() {
        Some(read_bible(&path).map_err(nifelheim_core::CoreError::from)?)
    } else {
        None
    };
    // Editing needs a bible of this extraction; a new one is created on the first edit.
    let editable = |existing: Option<CharacterBible>| -> Result<CharacterBible, CliError> {
        match existing {
            Some(b) if b.extraction_sha256 != manuscript.extraction_sha256 => {
                Err(BibleError::ExtractionMismatch.into())
            }
            Some(b) => Ok(b),
            None => Ok(CharacterBible::new(&manuscript.extraction_sha256)),
        }
    };
    let save = |bible: &CharacterBible| -> Result<(), CliError> {
        write_bible(&path, bible).map_err(|e| nifelheim_core::CoreError::from(e).into())
    };
    let done = |what: &str, id: &str| {
        if json {
            println!("{}", serde_json::json!({"ok": true, "figure": id}));
        } else {
            println!("{what} {id}");
        }
    };

    match args.command {
        FigurenCommand::List => {
            let bible = existing.unwrap_or_else(|| CharacterBible::new(""));
            if json {
                println!("{}", json!({"ok": true, "characters": bible.characters}));
            } else {
                for c in &bible.characters {
                    println!(
                        "{} {:?} role={:?} aliases={} relations={} evidence={}{}",
                        c.id,
                        c.name,
                        c.role,
                        c.aliases.len(),
                        c.relations.len(),
                        c.evidence.len(),
                        if c.uncertain.is_some() {
                            " uncertain"
                        } else {
                            ""
                        }
                    );
                }
            }
            Ok(())
        }
        FigurenCommand::Add {
            name,
            role: r,
            speech,
            uncertain,
        } => {
            let mut bible = editable(existing)?;
            let id = bible.add_character(&name, role(r))?;
            if let Some(s) = speech {
                bible.set_speech_notes(&id, &s)?;
            }
            if let Some(reason) = uncertain {
                bible.set_uncertain(&id, Some(&reason))?;
            }
            save(&bible)?;
            done("added", &id);
            Ok(())
        }
        FigurenCommand::Set {
            figure,
            role: r,
            speech,
            uncertain,
            certain,
        } => {
            let mut bible = editable(existing)?;
            let id = bible.characters[bible.find(&figure)?].id.clone();
            if let Some(r) = r {
                bible.set_role(&id, role(r))?;
            }
            if let Some(s) = speech {
                bible.set_speech_notes(&id, &s)?;
            }
            if let Some(reason) = uncertain {
                bible.set_uncertain(&id, Some(&reason))?;
            }
            if certain {
                bible.set_uncertain(&id, None)?;
            }
            save(&bible)?;
            done("updated", &id);
            Ok(())
        }
        FigurenCommand::Alias { figure, alias } => {
            let mut bible = editable(existing)?;
            bible.add_alias(&figure, &alias)?;
            let id = bible.characters[bible.find(&figure)?].id.clone();
            save(&bible)?;
            done("updated", &id);
            Ok(())
        }
        FigurenCommand::Relate { from, to, kind } => {
            let mut bible = editable(existing)?;
            bible.add_relation(&from, &to, &kind)?;
            let id = bible.characters[bible.find(&from)?].id.clone();
            save(&bible)?;
            done("updated", &id);
            Ok(())
        }
        FigurenCommand::Evidence {
            figure,
            block,
            start,
            end,
        } => {
            let mut bible = editable(existing)?;
            bible.add_evidence(&figure, &manuscript, &block, start, end)?;
            let id = bible.characters[bible.find(&figure)?].id.clone();
            save(&bible)?;
            done("updated", &id);
            Ok(())
        }
        FigurenCommand::Check => {
            let bible = existing.ok_or_else(|| {
                CliError::new(
                    EXIT_INVALID_INPUT,
                    "no_bible",
                    "there is no character bible for this manuscript yet",
                )
            })?;
            let findings = bible.validate(&manuscript);
            let clean = findings.is_empty();
            if json {
                println!(
                    "{}",
                    json!({
                        "ok": clean,
                        "characters": bible.characters.len(),
                        "findings": findings,
                    })
                );
            } else {
                for f in &findings {
                    println!(
                        "{} figure={} other={} block={} range={}..{}",
                        f.code.as_str(),
                        f.character.as_deref().unwrap_or("-"),
                        f.other.as_deref().unwrap_or("-"),
                        f.block.as_deref().unwrap_or("-"),
                        f.start.map_or_else(|| "-".into(), |v| v.to_string()),
                        f.end.map_or_else(|| "-".into(), |v| v.to_string()),
                    );
                }
                if clean {
                    println!("clean");
                }
            }
            if clean {
                Ok(())
            } else {
                Err(CliError::new(
                    EXIT_INVALID_INPUT,
                    "bible_findings",
                    format!("{} finding(s) in the character bible", findings.len()),
                ))
            }
        }
        FigurenCommand::Suggest { min_count, limit } => {
            let list = suggest_candidates(
                &manuscript,
                existing.as_ref(),
                SuggestOptions { min_count, limit },
            );
            if json {
                println!("{}", json!({"ok": true, "candidates": list}));
            } else {
                for c in &list {
                    println!(
                        "{} count={} speaker_hints={} first={}:{}..{}",
                        c.name, c.count, c.speaker_hints, c.block, c.start, c.end
                    );
                }
            }
            Ok(())
        }
    }
}
