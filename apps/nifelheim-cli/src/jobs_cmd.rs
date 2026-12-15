//! `nifelheim jobs ...`

use std::time::Instant;

use nifelheim_api::dto::JobDto;
use nifelheim_core::Core;
use nifelheim_domain::JobId;
use nifelheim_store::Job;
use reqwest::Method;
use serde_json::{Value, json};

use crate::{
    cli::{JobsCommand, ResumeArgs},
    ctx::{Ctx, check_user_path},
    engine::AnyEngine,
    error::CliError,
    fmt::{print_json, state_json, state_text},
    gateway_client::Gateway,
    speak::{parse_out, run_job},
};

fn parse_id(id: &str) -> Result<JobId, CliError> {
    id.parse().map_err(|_| CliError::invalid("invalid job id"))
}

pub async fn run(ctx: &Ctx, command: JobsCommand) -> Result<(), CliError> {
    // A running `nifelheim serve` holds the data directory: its gateway does the work.
    if let Some(gateway) = Gateway::discover(&ctx.data_dir).await {
        return via_gateway(ctx, &gateway, command).await;
    }
    match command {
        JobsCommand::List => list(ctx).await,
        JobsCommand::Status { id } => status(ctx, parse_id(&id)?).await,
        JobsCommand::Pause { id } => pause(ctx, parse_id(&id)?).await,
        JobsCommand::Resume(args) => resume(ctx, args).await,
        JobsCommand::Cancel { id } => cancel(ctx, parse_id(&id)?).await,
    }
}

/// Technical summary of a job; never the text. The same document as the gateway's `job`
/// (`nifelheim_api::dto::JobDto`), so the three adapters agree on ids and fields.
async fn summary(core: &Core<AnyEngine>, job: &Job) -> Result<Value, CliError> {
    let confirmed = core.job_assets(job.id).await?.len();
    Ok(serde_json::to_value(JobDto::build(job, confirmed)).unwrap_or_default())
}

async fn list(ctx: &Ctx) -> Result<(), CliError> {
    let session = ctx.open_idle().await?;
    let mut docs = Vec::new();
    let mut jobs = session.core.jobs(None).await?;
    jobs.sort_by_key(|j| j.created_at_ms);
    for job in &jobs {
        docs.push((summary(&session.core, job).await?, job.state));
    }
    if ctx.json {
        print_json(&Value::Array(docs.into_iter().map(|d| d.0).collect()));
        return Ok(());
    }
    println!(
        "{:<36}  {:<18} {:<12} {:>9}  MODEL",
        "JOB", "STATE", "KIND", "SEGMENTS"
    );
    for (doc, state) in docs {
        println!(
            "{:<36}  {:<18} {:<12} {:>9}  {}",
            doc["job_id"].as_str().unwrap_or("-"),
            state_text(state),
            doc["kind"].as_str().unwrap_or("-"),
            format!(
                "{}/{}",
                doc["segments_confirmed"],
                doc["segments"]
                    .as_u64()
                    .map_or("?".into(), |n| n.to_string())
            ),
            doc["model"].as_str().unwrap_or("-"),
        );
    }
    Ok(())
}

async fn status(ctx: &Ctx, id: JobId) -> Result<(), CliError> {
    let session = ctx.open_idle().await?;
    let job = session.core.job(id).await?;
    let mut doc = summary(&session.core, &job).await?;
    let assets: Vec<Value> = session
        .core
        .job_assets(id)
        .await?
        .into_iter()
        .map(|a| json!({"path": a.rel_path.as_str(), "sha256": a.sha256.as_str(), "size_bytes": a.size_bytes}))
        .collect();
    if ctx.json {
        doc["assets"] = Value::Array(assets);
        print_json(&doc);
        return Ok(());
    }
    println!("job      {id}");
    println!("state    {}", state_text(job.state));
    println!("model    {}", doc["model"].as_str().unwrap_or("-"));
    println!(
        "segments {}/{} confirmed",
        doc["segments_confirmed"],
        doc["segments"]
            .as_u64()
            .map_or("?".into(), |n| n.to_string())
    );
    println!("retries  {}", job.retry_count);
    if let Some(class) = job.last_error_class {
        println!("last error class: {class:?}");
    }
    Ok(())
}

async fn pause(ctx: &Ctx, id: JobId) -> Result<(), CliError> {
    let session = ctx.open_idle().await?;
    let job = session.core.pause_job(id).await.map_err(|e| match e {
        nifelheim_core::CoreError::NotFound(_) => CliError::invalid(
            "job is not running in this process; pause a running `speak` with Ctrl-C",
        ),
        other => other.into(),
    })?;
    if ctx.json {
        print_json(
            &json!({"ok": true, "job_id": id.to_string(), "state": state_json(job.state)["state"]}),
        );
    } else {
        println!("job {id}: {}", state_text(job.state));
    }
    Ok(())
}

async fn cancel(ctx: &Ctx, id: JobId) -> Result<(), CliError> {
    let session = ctx.open_idle().await?;
    let job = session.core.cancel_job(id).await?;
    if ctx.json {
        print_json(
            &json!({"ok": true, "job_id": id.to_string(), "state": state_json(job.state)["state"]}),
        );
    } else {
        println!("job {id}: {}", state_text(job.state));
    }
    Ok(())
}

async fn resume(ctx: &Ctx, args: ResumeArgs) -> Result<(), CliError> {
    let id = parse_id(&args.id)?;
    let out = parse_out(args.out.as_deref())?;
    let started = Instant::now();
    let session = ctx
        .open_with(
            args.engine,
            args.stats.then_some(std::time::Duration::from_millis(500)),
        )
        .await?;
    let startup = started.elapsed();
    let result = run_job(ctx, &session, args.engine, id, out, args.stats, startup).await;
    session.shutdown().await;
    result
}

fn gateway_job_path(id: JobId, suffix: &str) -> String {
    format!("/v1/jobs/{id}{suffix}")
}

fn rested(doc: &Value) -> bool {
    matches!(
        doc["job"]["state"].as_str(),
        Some("paused" | "completed" | "failed" | "cancelled")
    )
}

fn print_state(ctx: &Ctx, id: JobId, doc: &Value) {
    let state = doc["job"]["state"].as_str().unwrap_or("-");
    if ctx.json {
        print_json(&json!({"ok": true, "job_id": id.to_string(), "state": state}));
    } else {
        println!("job {id}: {state}");
    }
}

/// The same commands against the running gateway of this data directory.
async fn via_gateway(ctx: &Ctx, gw: &Gateway, command: JobsCommand) -> Result<(), CliError> {
    match command {
        JobsCommand::List => {
            let doc = gw.request(Method::GET, "/v1/jobs", None).await?;
            let jobs = doc["jobs"].as_array().cloned().unwrap_or_default();
            if ctx.json {
                print_json(&Value::Array(jobs));
                return Ok(());
            }
            println!(
                "{:<36}  {:<18} {:<12} {:>9}  MODEL",
                "JOB", "STATE", "KIND", "SEGMENTS"
            );
            for j in jobs {
                println!(
                    "{:<36}  {:<18} {:<12} {:>9}  {}",
                    j["job_id"].as_str().unwrap_or("-"),
                    j["state"].as_str().unwrap_or("-"),
                    j["kind"].as_str().unwrap_or("-"),
                    format!("{}/{}", j["segments_confirmed"], j["segments"]),
                    j["model"].as_str().unwrap_or("-"),
                );
            }
            Ok(())
        }
        JobsCommand::Status { id } => {
            let id = parse_id(&id)?;
            // The same document as the local `jobs status --json`: the job and its assets.
            let doc = gw
                .request(Method::GET, &gateway_job_path(id, "/assets"), None)
                .await?;
            if ctx.json {
                let mut job = doc["job"].clone();
                job["assets"] = doc["assets"].clone();
                print_json(&job);
            } else {
                let j = &doc["job"];
                println!("job      {id}");
                println!("state    {}", j["state"].as_str().unwrap_or("-"));
                println!("model    {}", j["model"].as_str().unwrap_or("-"));
                println!(
                    "segments {}/{} confirmed",
                    j["segments_confirmed"], j["segments"]
                );
                println!("retries  {}", j["retry_count"]);
            }
            Ok(())
        }
        JobsCommand::Pause { id } => {
            let id = parse_id(&id)?;
            let doc = gw
                .request(Method::POST, &gateway_job_path(id, "/pause"), None)
                .await?;
            print_state(ctx, id, &doc);
            Ok(())
        }
        JobsCommand::Cancel { id } => {
            let id = parse_id(&id)?;
            let doc = gw
                .request(Method::DELETE, &gateway_job_path(id, ""), None)
                .await?;
            print_state(ctx, id, &doc);
            Ok(())
        }
        JobsCommand::Resume(args) => {
            let id = parse_id(&args.id)?;
            let out = match args.out.as_deref() {
                Some(p) => {
                    check_user_path(p, "output")?;
                    if p.extension().is_none_or(|e| e != "wav") {
                        return Err(CliError::invalid(
                            "output: through the gateway only .wav can be written",
                        ));
                    }
                    Some(p.to_path_buf())
                }
                None => None,
            };
            let mut doc = gw
                .request(Method::POST, &gateway_job_path(id, "/resume"), None)
                .await?;
            // With an output file, wait for the job like a local `resume` does.
            if out.is_some() {
                while !rested(&doc) {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    doc = gw
                        .request(Method::GET, &gateway_job_path(id, ""), None)
                        .await?;
                }
            }
            if let Some(path) = out {
                if doc["job"]["state"] != "completed" {
                    return Err(
                        CliError::failure("job_failed", "the job did not complete").with_job(id)
                    );
                }
                let wav = gw.bytes(&gateway_job_path(id, "/audio")).await?;
                std::fs::write(&path, wav)
                    .map_err(|_| CliError::invalid("output: cannot write the file"))?;
            }
            print_state(ctx, id, &doc);
            Ok(())
        }
    }
}
