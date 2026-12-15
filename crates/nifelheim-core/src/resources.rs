use std::{sync::Arc, time::Duration};

use nifelheim_models::{ResourceSampler, ResourceSnapshot};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::task::JoinHandle;

use crate::event::{Event, EventBus};

/// Resolves the PID of the current worker process, if any.
pub type WorkerPidFn = Arc<dyn Fn() -> Option<u32> + Send + Sync>;

/// System readings plus the worker process memory (bytes).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ResourceReport {
    pub snapshot: ResourceSnapshot,
    #[serde(default)]
    pub worker_cpu_percent: Option<f32>,
    pub worker_ram_bytes: Option<u64>,
}

pub(crate) fn spawn_sampler(
    bus: EventBus,
    interval: Duration,
    worker_pid: Option<WorkerPidFn>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut sampler = ResourceSampler::new();
        let mut sys = System::new();
        // CPU load needs a baseline reading.
        sampler.sample();
        loop {
            tokio::time::sleep(interval).await;
            let snapshot = sampler.sample();
            let worker = worker_pid
                .as_ref()
                .and_then(|f| f())
                .and_then(|pid| worker_usage(&mut sys, pid));
            bus.emit(Event::Resources(ResourceReport {
                snapshot,
                worker_ram_bytes: worker.map(|(ram, _)| ram),
                worker_cpu_percent: worker.map(|(_, cpu)| cpu),
            }));
        }
    })
}

/// Resident memory of the worker process and everything it started. The worker is often a
/// launcher (`uv run ...`) whose child is the process that actually holds the model.
fn worker_usage(sys: &mut System, pid: u32) -> Option<(u64, f32)> {
    let root = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_memory().with_cpu(),
    );
    sys.process(root)?;
    let mut tree = vec![root];
    let mut total = 0;
    let mut cpu = 0.0;
    while let Some(parent) = tree.pop() {
        if let Some(p) = sys.process(parent) {
            total += p.memory();
            cpu += p.cpu_usage();
        }
        tree.extend(
            sys.processes()
                .iter()
                .filter(|(_, p)| p.parent() == Some(parent))
                .map(|(pid, _)| *pid),
        );
    }
    Some((total, cpu))
}
