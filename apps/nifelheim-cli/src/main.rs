//! `nifelheim`: thin command line adapter over `nifelheim-core`.
//!
//! Output goes to stdout (results) and stderr (progress, errors); `--json` makes both
//! machine-readable. Nothing the user typed is logged or echoed in errors (NFR-08).

mod audiobook_cmd;
mod bench_cmd;
mod cast_cmd;
mod check_cmd;
mod cli;
mod convert_cmd;
mod ctx;
mod dialog_cmd;
mod doctor_cmd;
mod embedded_worker;
mod engine;
mod error;
mod figuren_cmd;
mod files;
mod fmt;
mod gateway_client;
mod gemini;
mod jobs_cmd;
mod models_cmd;
mod onml_cmd;
mod production_cmd;
mod pronunciation_cmd;
mod quality_cmd;
mod resources_cmd;
mod serve;
mod speak;
mod terms_cmd;
mod transcribe_cmd;
mod video_cmd;
mod voices_cmd;

use std::process::ExitCode;

use clap::Parser;

use cli::{Cli, Command, WorkerCommand};
use ctx::Ctx;
use error::CliError;

async fn run(cli: Cli) -> Result<(), CliError> {
    // ONML commands work on single files and need neither data directory nor core.
    if let Command::Onml(c) = cli.command {
        return onml_cmd::run(c, cli.json);
    }
    // Transcript files are worked on one at a time: no data directory, no core.
    if let Command::Transcribe(c) = cli.command {
        return transcribe_cmd::run(c, cli.json).await;
    }
    if let Command::Quality(c) = cli.command {
        return quality_cmd::run(c, cli.json);
    }
    // The checks of single files need no data directory and no core.
    if matches!(
        &cli.command,
        Command::Check(cli::CheckCommand::Onml(_) | cli::CheckCommand::Audio(_))
    ) {
        let Command::Check(c) = cli.command else {
            unreachable!("matched above")
        };
        return check_cmd::standalone(c, cli.json);
    }
    if let Command::Completions(a) = &cli.command {
        let mut cmd = <Cli as clap::CommandFactory>::command();
        let mut script = Vec::new();
        clap_complete::generate(a.shell, &mut cmd, "nifelheim", &mut script);
        // A closed pipe (`| head`) is not an error.
        let _ = std::io::Write::write_all(&mut std::io::stdout(), &script);
        return Ok(());
    }
    if let Command::Bench(a) = &cli.command
        && a.example_suite
    {
        return bench_cmd::example(cli.json);
    }
    let ctx = Ctx::new(&cli)?;
    match cli.command {
        Command::Terms(c) => terms_cmd::run(&ctx, c),
        Command::Onml(_)
        | Command::Transcribe(_)
        | Command::Quality(_)
        | Command::Completions(_) => {
            unreachable!("handled above")
        }
        Command::Doctor => doctor_cmd::run(&ctx).await,
        Command::Worker(WorkerCommand::Path) => engine::print_worker_path(&ctx),
        Command::Serve(a) => serve::run(&ctx, a).await,
        Command::Bench(a) => bench_cmd::run(&ctx, a).await,
        Command::Models(c) => models_cmd::run(&ctx, c).await,
        Command::Speak(a) => speak::speak(&ctx, a).await,
        Command::Jobs(c) => jobs_cmd::run(&ctx, c).await,
        Command::Resources(a) => resources_cmd::run(&ctx, a).await,
        Command::Voices(c) => voices_cmd::run(&ctx, c).await,
        Command::Pronunciation(c) => pronunciation_cmd::run(&ctx, c).await,
        Command::Cast(a) => cast_cmd::run(&ctx, a).await,
        Command::Audiobook(c) => audiobook_cmd::run(&ctx, c).await,
        Command::Check(c) => check_cmd::run(&ctx, c).await,
        Command::Production(c) => production_cmd::run(&ctx, c).await,
        Command::Dialog(c) => dialog_cmd::run(&ctx, c).await,
        Command::Convert(c) => convert_cmd::run(&ctx, c).await,
        Command::Video(c) => video_cmd::run(&ctx, c).await,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            e.report(json);
            ExitCode::from(e.exit)
        }
    }
}
