//! `nifelheim bench`: runs a suite through the core (ADR 0016).

use nifelheim_bench::{BenchError, ModelReport, Report, RunInfo, Suite, run as run_suite};
use nifelheim_domain::ErrorClass;

use crate::{
    cli::{BenchArgs, EngineKind},
    ctx::{Ctx, check_user_path},
    error::{CliError, EXIT_FAILURE, EXIT_INVALID_INPUT, EXIT_RESOURCES},
    fmt::print_json,
};

const MAX_SUITE_BYTES: u64 = 256 << 10;

fn bench_error(e: BenchError) -> CliError {
    let exit = match e.class() {
        ErrorClass::InvalidInput | ErrorClass::UnsupportedCapability => EXIT_INVALID_INPUT,
        ErrorClass::ResourceExhausted => EXIT_RESOURCES,
        _ => EXIT_FAILURE,
    };
    CliError::new(exit, e.code(), e.to_string())
}

/// `--example-suite`: the suite file to start from. Needs no data directory.
pub fn example(_json: bool) -> Result<(), CliError> {
    let suite = serde_json::to_string_pretty(&Suite::example())
        .map_err(|_| CliError::failure("internal", "cannot write the example"))?;
    println!("{suite}");
    Ok(())
}

pub async fn run(ctx: &Ctx, args: BenchArgs) -> Result<(), CliError> {
    let path = args
        .suite
        .as_deref()
        .ok_or_else(|| CliError::invalid("--suite is required"))?;
    check_user_path(path, "suite file")?;
    let meta = std::fs::metadata(path).map_err(|_| CliError::invalid("suite file: unreadable"))?;
    if !meta.is_file() || meta.len() > MAX_SUITE_BYTES {
        return Err(CliError::invalid("suite file: not a usable file"));
    }
    let bytes = std::fs::read(path).map_err(|_| CliError::invalid("suite file: unreadable"))?;
    let suite = Suite::parse(&bytes).map_err(bench_error)?;
    if let Some(out) = &args.out {
        check_user_path(out, "report file")?;
    }

    let session = ctx.open_with(args.engine, None).await?;
    let info = RunInfo {
        engine: args.engine.name().to_owned(),
        synthetic: args.engine == EngineKind::Mock,
    };
    let report = run_suite(&session.core, &suite, &info).await;
    session.shutdown().await;
    let report = report.map_err(bench_error)?;

    let doc = report.to_json();
    if let Some(out) = &args.out {
        let pretty = serde_json::to_vec_pretty(&doc).unwrap_or_default();
        std::fs::write(out, pretty)
            .map_err(|_| CliError::invalid("report file: cannot write the file"))?;
    }
    if ctx.json {
        print_json(&doc);
    } else {
        print_text(&report);
    }
    if report.complete() {
        Ok(())
    } else {
        Err(CliError::invalid("not every model could be measured"))
    }
}

fn fmt_opt(v: Option<f64>) -> String {
    v.map_or("-".into(), |v| format!("{v:.2}"))
}

fn print_model(m: &ModelReport) {
    match (&m.error, &m.rtf) {
        (Some(e), _) => println!("{:<28} failed: {}", m.model_id, e.code),
        (None, rtf) => println!(
            "{:<28} load {:>6} ms | RTF min {} median {} max {} | quality {}",
            m.model_id,
            m.load_ms.map_or("-".into(), |v| v.to_string()),
            fmt_opt(rtf.map(|s| s.min)),
            fmt_opt(rtf.map(|s| s.median)),
            fmt_opt(rtf.map(|s| s.max)),
            match m.quality.as_ref() {
                Some(q) if q.passed => "passed",
                Some(_) => "findings",
                None => "-",
            },
        ),
    }
}

fn print_text(report: &Report) {
    println!(
        "suite {} ({}), engine {}, {} run(s) after {} warm-up, {} segment(s)",
        report.suite_name,
        &report.suite_sha256[..12],
        report.engine,
        report.runs,
        report.warmup,
        report.segments,
    );
    if report.synthetic {
        println!("SYNTHETIC: fake engine, the figures are test data and say nothing about a model");
    }
    let e = &report.environment;
    println!(
        "{} {}, {} cpus, {} MiB RAM",
        e.os, e.arch, e.cpus, e.ram_total_mb
    );
    for m in &report.models {
        print_model(m);
    }
}
