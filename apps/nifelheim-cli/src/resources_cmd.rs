//! `nifelheim resources`: live system readings, independent of the core's exclusive lock so it
//! can watch a `speak` running in another process.

use std::time::Duration;

use nifelheim_models::ResourceSampler;
use serde_json::json;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::{
    cli::ResourcesArgs,
    ctx::Ctx,
    error::CliError,
    fmt::{gib, print_json, stderr_is_tty},
};

/// Resident memory of the biggest running nifelheim worker, found by its command line.
fn worker_ram(sys: &mut System) -> Option<u64> {
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_memory()
            .with_cmd(UpdateKind::OnlyIfNotSet),
    );
    sys.processes()
        .values()
        .filter(|p| p.cmd().iter().any(|a| a == "nifelheim_worker"))
        .map(sysinfo::Process::memory)
        .max()
}

pub async fn run(ctx: &Ctx, args: ResourcesArgs) -> Result<(), CliError> {
    if args.interval_ms == 0 {
        return Err(CliError::invalid("interval must be greater than zero"));
    }
    let interval = Duration::from_millis(args.interval_ms);
    let tty = stderr_is_tty() && !ctx.json && std::io::IsTerminal::is_terminal(&std::io::stdout());
    let mut sampler = ResourceSampler::new();
    let mut sys = System::new();
    // CPU load needs a baseline reading.
    sampler.sample();
    let mut n = 0u32;
    loop {
        tokio::time::sleep(interval).await;
        let s = sampler.sample();
        let worker = worker_ram(&mut sys);
        if ctx.json {
            print_json(&json!({
                "cpu_percent": s.cpu_percent_total,
                "ram_total_bytes": s.ram_total_bytes,
                "ram_available_bytes": s.ram_available_bytes,
                "swap_total_bytes": s.swap_total_bytes,
                "swap_used_bytes": s.swap_used_bytes,
                "worker_ram_bytes": worker,
            }));
        } else {
            let line = format!(
                "cpu {:5.1}% | ram {}/{} GiB (available {}) | swap {}/{} GiB | worker {}",
                s.cpu_percent_total,
                gib(s.ram_total_bytes - s.ram_available_bytes),
                gib(s.ram_total_bytes),
                gib(s.ram_available_bytes),
                gib(s.swap_used_bytes),
                gib(s.swap_total_bytes),
                worker.map_or("-".into(), |b| format!("{} GiB", gib(b))),
            );
            if tty {
                print!("\r\x1b[2K{line}");
                let _ = std::io::Write::flush(&mut std::io::stdout());
            } else {
                println!("{line}");
            }
        }
        n += 1;
        if args.count.is_some_and(|c| n >= c) {
            if tty {
                println!();
            }
            return Ok(());
        }
    }
}
