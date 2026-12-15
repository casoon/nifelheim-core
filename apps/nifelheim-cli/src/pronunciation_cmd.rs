//! `nifelheim pronunciation ...`: thin adapter over the core dictionary.

use std::io::IsTerminal;

use nifelheim_core::pronunciation::{
    Applied, DictionaryScope, Finding, NewRule, ScopedRule, check_rules,
};
use nifelheim_domain::ProjectId;
use serde_json::{Value, json};

use crate::{
    cli::{DictionaryScopeArgs, PronunciationCommand},
    ctx::{Ctx, check_user_path},
    error::CliError,
    fmt::print_json,
    speak::read_limited,
};

fn project_id(args: &DictionaryScopeArgs) -> Result<Option<ProjectId>, CliError> {
    args.project
        .as_deref()
        .map(|p| {
            p.parse()
                .map_err(|_| CliError::invalid("invalid project id"))
        })
        .transpose()
}

fn scope_of(args: &DictionaryScopeArgs) -> Result<DictionaryScope, CliError> {
    Ok(project_id(args)?.map_or(DictionaryScope::Global, DictionaryScope::Project))
}

fn rule_json(r: &ScopedRule) -> Value {
    json!({
        "scope": r.scope.name(),
        "id": r.rule.id,
        "search": r.rule.search,
        "replacement": r.rule.replacement,
        "whole_word": r.rule.whole_word,
        "case_sensitive": r.rule.case_sensitive,
        "priority": r.rule.priority,
    })
}

fn finding_text(f: &Finding) -> String {
    let range = f
        .range
        .map_or_else(String::new, |(s, e)| format!(" range={s}..{e}"));
    format!("{:?} rules={}{range}", f.code, f.rules.join(","))
}

pub async fn run(ctx: &Ctx, command: PronunciationCommand) -> Result<(), CliError> {
    let session = ctx.open_idle().await?;
    let core = &session.core;
    match command {
        PronunciationCommand::List(scope) => {
            let rules = core.pronunciation_rules(project_id(&scope)?).await?;
            let findings = check_rules(&rules);
            if ctx.json {
                print_json(&json!({
                    "ok": true,
                    "rules": rules.iter().map(rule_json).collect::<Vec<_>>(),
                    "findings": findings,
                }));
            } else {
                for r in &rules {
                    println!(
                        "{:<8} {:<6} prio={} {}{} {:?} -> {:?}",
                        r.scope.name(),
                        r.rule.id,
                        r.rule.priority,
                        if r.rule.whole_word {
                            "word"
                        } else {
                            "substring"
                        },
                        if r.rule.case_sensitive { "" } else { ",nocase" },
                        r.rule.search,
                        r.rule.replacement,
                    );
                }
                findings
                    .iter()
                    .for_each(|f| eprintln!("finding {}", finding_text(f)));
                if rules.is_empty() {
                    println!("no rules");
                }
            }
        }
        PronunciationCommand::Add {
            search,
            replacement,
            priority,
            substring,
            ignore_case,
            scope,
        } => {
            let rule = core
                .add_pronunciation(
                    scope_of(&scope)?,
                    NewRule {
                        search,
                        replacement,
                        whole_word: !substring,
                        case_sensitive: !ignore_case,
                        priority,
                    },
                )
                .await?;
            if ctx.json {
                print_json(&json!({"ok": true, "id": rule.id}));
            } else {
                println!("added {}", rule.id);
            }
        }
        PronunciationCommand::Remove { id, scope } => {
            core.remove_pronunciation(scope_of(&scope)?, &id).await?;
            if ctx.json {
                print_json(&json!({"ok": true, "removed": id}));
            } else {
                println!("removed {id}");
            }
        }
        PronunciationCommand::Apply {
            text,
            text_file,
            scope,
        } => {
            let raw = match (text, text_file) {
                (Some(t), _) if t != "-" => t,
                (_, Some(f)) if f.as_os_str() != "-" => {
                    check_user_path(&f, "text file")?;
                    let file = std::fs::File::open(&f).map_err(|e| {
                        CliError::invalid(format!("text file: cannot open ({:?})", e.kind()))
                    })?;
                    read_limited(file)?
                }
                (None, None) if std::io::stdin().is_terminal() => {
                    return Err(CliError::invalid(
                        "no text: pass it as argument, with --text-file, or on stdin",
                    ));
                }
                _ => read_limited(std::io::stdin().lock())?,
            };
            let applied: Applied = core.apply_pronunciation(project_id(&scope)?, &raw).await?;
            if ctx.json {
                print_json(&json!({
                    "ok": true,
                    "text": applied.text,
                    "replacements": applied.replacements.iter()
                        .map(|(rule, s, e)| json!({"rule": rule, "start": s, "end": e}))
                        .collect::<Vec<_>>(),
                    "findings": applied.findings,
                }));
            } else {
                print!("{}", applied.text);
                if !applied.text.ends_with('\n') {
                    println!();
                }
                applied
                    .findings
                    .iter()
                    .for_each(|f| eprintln!("finding {}", finding_text(f)));
            }
        }
    }
    session.shutdown().await;
    Ok(())
}
