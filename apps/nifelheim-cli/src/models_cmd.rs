//! `nifelheim models ...`

use std::path::PathBuf;

use nifelheim_core::{Core, Event, ImportMode, ImportReport, ModelEntry};
use nifelheim_models::Compatibility;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::{
    cli::{ImportArgs, ModelsCommand},
    ctx::{Ctx, check_user_path},
    engine::AnyEngine,
    error::CliError,
    fmt::{GIB, MIB, print_json, stderr_is_tty},
};

fn compat_parts(c: Compatibility) -> (&'static str, Option<String>) {
    match c {
        Compatibility::Compatible => ("compatible", None),
        Compatibility::Warning(r) => ("warning", Some(r.to_string())),
        Compatibility::Blocked(r) => ("blocked", Some(r.to_string())),
    }
}

fn entry_json(e: &ModelEntry) -> Value {
    let m = &e.manifest;
    let (status, reason) = compat_parts(e.compatibility);
    json!({
        "id": m.id,
        "display_name": m.display_name,
        "variant": m.variant,
        "quantization": m.quantization,
        "source_repo": m.source_repo,
        "revision": m.revision,
        "installed": e.installed,
        "size_bytes": m.files.iter().filter_map(|f| f.size_bytes).sum::<u64>(),
        "peak_ram_mb": m.peak_ram_mb,
        "license": m.license.spdx,
        "commercial_status": m.commercial_status,
        "compatibility": {"status": status, "reason": reason},
        "fixed_voices": m.fixed_voices,
    })
}

pub async fn run(ctx: &Ctx, command: ModelsCommand) -> Result<(), CliError> {
    match command {
        ModelsCommand::List => list(ctx).await,
        ModelsCommand::Install { id } => install(ctx, &id).await,
        ModelsCommand::Verify { id } => verify(ctx, &id).await,
        ModelsCommand::Remove { id } => remove(ctx, &id).await,
        ModelsCommand::Voices { id } => voices(ctx, &id),
        ModelsCommand::ImportHfCache(args) => import(ctx, args).await,
    }
}

async fn list(ctx: &Ctx) -> Result<(), CliError> {
    let session = ctx.open_idle().await?;
    let entries = session.core.list_models().await;
    if ctx.json {
        print_json(&Value::Array(entries.iter().map(entry_json).collect()));
        return Ok(());
    }
    println!(
        "{:<34} {:<12} {:>8} {:>9}  {:<9} compatibility",
        "ID", "VARIANT", "SIZE", "PEAK RAM", "INSTALLED"
    );
    for e in &entries {
        let m = &e.manifest;
        let size: u64 = m.files.iter().filter_map(|f| f.size_bytes).sum();
        let (status, reason) = compat_parts(e.compatibility);
        println!(
            "{:<34} {:<12} {:>6.1}GB {:>7.1}GB  {:<9} {}{}",
            m.id,
            format!("{:?}", m.variant).to_lowercase(),
            size as f64 / GIB,
            f64::from(m.peak_ram_mb) / 1024.0,
            if e.installed { "yes" } else { "no" },
            status,
            reason.map(|r| format!(": {r}")).unwrap_or_default(),
        );
    }
    Ok(())
}

async fn install(ctx: &Ctx, id: &str) -> Result<(), CliError> {
    let session = ctx.open_idle().await?;
    let progress = (!ctx.json).then(|| tokio::spawn(print_install_progress(session.core.clone())));
    let result = session.core.install_model(id).await;
    if let Some(p) = progress {
        p.abort();
        if stderr_is_tty() {
            eprintln!();
        }
    }
    result?;
    if ctx.json {
        print_json(&json!({"ok": true, "model": id, "installed": true}));
    } else {
        println!("installed {id}");
    }
    Ok(())
}

async fn print_install_progress(core: Core<AnyEngine>) {
    let mut events = core.subscribe();
    let tty = stderr_is_tty();
    loop {
        match events.recv().await {
            Ok(Event::ModelInstallProgress {
                file,
                downloaded_bytes,
                total_bytes,
                ..
            }) => {
                let done = total_bytes == Some(downloaded_bytes);
                if tty {
                    eprint!(
                        "\r\x1b[2K{file}: {:.0}/{} MiB",
                        downloaded_bytes as f64 / MIB,
                        total_bytes.map_or("?".into(), |t| format!("{:.0}", t as f64 / MIB))
                    );
                } else if done {
                    eprintln!("{file}: done");
                }
            }
            Ok(_) | Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return,
        }
    }
}

async fn verify(ctx: &Ctx, id: &str) -> Result<(), CliError> {
    let session = ctx.open_idle().await?;
    session.core.verify_model(id).await?;
    if ctx.json {
        print_json(&json!({"ok": true, "model": id, "verified": true}));
    } else {
        println!("{id}: all files match the manifest");
    }
    Ok(())
}

async fn remove(ctx: &Ctx, id: &str) -> Result<(), CliError> {
    let session = ctx.open_idle().await?;
    session.core.remove_model(id).await?;
    if ctx.json {
        print_json(&json!({"ok": true, "model": id, "removed": true}));
    } else {
        println!("removed {id}");
    }
    Ok(())
}

/// Built-in speakers of a catalog model; no worker and no data directory involved.
fn voices(ctx: &Ctx, id: &str) -> Result<(), CliError> {
    let manifest = ctx
        .registry
        .get(id)
        .map_err(|_| CliError::invalid("unknown model id (see `nifelheim models list`)"))?;
    if ctx.json {
        print_json(&json!({"model": manifest.id, "fixed_voices": manifest.fixed_voices}));
        return Ok(());
    }
    if manifest.fixed_voices.is_empty() {
        println!("{id}: no built-in speakers");
        return Ok(());
    }
    println!(
        "{:<12} {:<12} {:<9} {:<18} languages",
        "ID", "NAME", "DEFAULT", "PROVENANCE"
    );
    for v in &manifest.fixed_voices {
        let provenance = serde_json::to_value(v.provenance)
            .ok()
            .and_then(|p| p.as_str().map(str::to_owned))
            .unwrap_or_default();
        println!(
            "{:<12} {:<12} {:<9} {:<18} {}",
            v.id,
            v.display_name,
            if v.default { "yes" } else { "" },
            provenance,
            v.languages.join(", "),
        );
    }
    Ok(())
}

fn default_hf_hub_dir() -> Result<PathBuf, CliError> {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(dir) = env("HF_HUB_CACHE") {
        return Ok(dir);
    }
    if let Some(home) = env("HF_HOME") {
        return Ok(home.join("hub"));
    }
    env("HOME")
        .map(|h| h.join(".cache/huggingface/hub"))
        .ok_or_else(|| CliError::invalid("HOME is not set; pass --hf-cache"))
}

fn import_json(r: &ImportReport) -> Value {
    json!({
        "model": r.model_id,
        "status": "imported",
        "files_linked": r.files_linked,
        "files_copied": r.files_copied,
        "files_present": r.files_present,
        "bytes": r.bytes,
    })
}

async fn import(ctx: &Ctx, args: ImportArgs) -> Result<(), CliError> {
    let hub = match args.hf_cache {
        Some(dir) => {
            check_user_path(&dir, "hf cache")?;
            dir
        }
        None => default_hf_hub_dir()?,
    };
    let mode = if args.copy {
        ImportMode::Copy
    } else {
        ImportMode::HardLink
    };
    let session = ctx.open_idle().await?;
    let explicit = args.id.is_some();
    let ids: Vec<String> = match args.id {
        Some(id) => vec![id],
        None => ctx.registry.list().iter().map(|m| m.id.clone()).collect(),
    };
    let mut results = Vec::new();
    for id in ids {
        match session
            .core
            .import_model_from_hf_cache(&id, &hub, mode)
            .await
        {
            Ok(report) => {
                if !ctx.json {
                    println!(
                        "{id}: imported ({} linked, {} copied, {} already present, {:.2} GB)",
                        report.files_linked,
                        report.files_copied,
                        report.files_present,
                        report.bytes as f64 / GIB
                    );
                }
                results.push(import_json(&report));
            }
            // A catalog model that was never downloaded is not an error when importing "all".
            Err(nifelheim_core::CoreError::NotFound(_)) if !explicit => {
                if !ctx.json {
                    println!("{id}: not in the Hugging Face cache, skipped");
                }
                results.push(json!({"model": id, "status": "not_found"}));
            }
            Err(e) => return Err(e.into()),
        }
    }
    if ctx.json {
        print_json(&json!({"ok": true, "results": results}));
    }
    Ok(())
}
