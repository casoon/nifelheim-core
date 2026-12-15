//! `nifelheim terms`: show, accept and check the terms of use (ADR 0024). Works on the data
//! directory only, no core is opened. Accepting is an act of a person: the CLI acts as one
//! (`human:<--by>`), a gateway client is an agent and cannot accept.

use std::io::{BufRead, IsTerminal, Write};

use nifelheim_core::{
    Actor,
    terms::{self, Terms, TermsLang, TermsStatus},
};
use serde_json::json;

use crate::{
    cli::{TermsAcceptArgs, TermsCommand, TermsLangArgs},
    ctx::Ctx,
    error::CliError,
    fmt::print_json,
};

fn lang(args: &TermsLangArgs) -> TermsLang {
    TermsLang::parse(&args.lang).unwrap_or(TermsLang::De)
}

fn status_json(s: &TermsStatus) -> serde_json::Value {
    json!({
        "accepted": s.accepted,
        "current_version": s.current_version,
        "accepted_record": s.accepted_record,
        "records": s.records,
    })
}

fn print_status(ctx: &Ctx, s: &TermsStatus) {
    if ctx.json {
        print_json(&json!({"ok": true, "terms": status_json(s)}));
        return;
    }
    match &s.accepted_record {
        Some(r) => println!(
            "accepted: version {} ({}) at {} by {}",
            r.version,
            r.lang.code(),
            r.accepted_at,
            r.actor
        ),
        None => println!(
            "not accepted: version {} needs your acceptance (`nifelheim terms accept`)",
            s.current_version
        ),
    }
}

pub fn run(ctx: &Ctx, command: TermsCommand) -> Result<(), CliError> {
    match command {
        TermsCommand::Show(args) => {
            let t = Terms::builtin(lang(&args));
            if ctx.json {
                print_json(&json!({"ok": true, "terms": {
                    "version": t.version, "lang": t.lang.code(), "sha256": t.sha256, "text": t.text,
                }}));
            } else {
                print!("{}", t.text);
            }
            Ok(())
        }
        TermsCommand::Status => {
            print_status(ctx, &terms::status(&ctx.data_dir)?);
            Ok(())
        }
        TermsCommand::Accept(args) => accept(ctx, &args),
    }
}

fn accept(ctx: &Ctx, args: &TermsAcceptArgs) -> Result<(), CliError> {
    let t = Terms::builtin(lang(&args.lang));
    if !args.yes {
        if !ctx.json {
            print!("{}", t.text);
        }
        eprint!("Accept these terms (version {})? [yes/no] ", t.version);
        let _ = std::io::stderr().flush();
        let mut answer = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut answer)
            .map_err(|e| CliError::failure("io_error", format!("i/o error: {:?}", e.kind())))?;
        if !matches!(
            answer.trim().to_lowercase().as_str(),
            "yes" | "y" | "ja" | "j"
        ) {
            let hint = if std::io::stdin().is_terminal() {
                "not accepted"
            } else {
                "not accepted (no confirmation on stdin; pass --yes to accept without a prompt)"
            };
            return Err(CliError::invalid(hint));
        }
    }
    let record = terms::accept(&ctx.data_dir, &Actor::human(&args.by), t.lang)?;
    if ctx.json {
        print_json(&json!({"ok": true, "record": record}));
    } else {
        println!(
            "accepted: version {} ({}) at {}",
            record.version,
            record.lang.code(),
            record.accepted_at
        );
    }
    Ok(())
}
