use serde::{Deserialize, Serialize};
use sysinfo::{
    CpuRefreshKind, MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, RefreshKind,
    System,
};

/// Point-in-time resource readings (bytes, percent). Pure data source for later streams.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ResourceSnapshot {
    /// Total CPU load in percent (0..=100); 0 on the very first sample.
    pub cpu_percent_total: f32,
    pub ram_total_bytes: u64,
    pub ram_available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    /// Resident memory of the current process; `None` if unreadable.
    pub process_ram_bytes: Option<u64>,
}

/// Stateful sampler (CPU load needs two readings to be meaningful).
pub struct ResourceSampler {
    sys: System,
    pid: Option<Pid>,
}

impl Default for ResourceSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl ResourceSampler {
    pub fn new() -> Self {
        let sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::nothing().with_cpu_usage())
                .with_memory(MemoryRefreshKind::everything()),
        );
        Self {
            sys,
            pid: sysinfo::get_current_pid().ok(),
        }
    }

    pub fn sample(&mut self) -> ResourceSnapshot {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        let process_ram_bytes = self.pid.and_then(|pid| {
            self.sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[pid]),
                true,
                ProcessRefreshKind::nothing().with_memory(),
            );
            self.sys.process(pid).map(sysinfo::Process::memory)
        });
        ResourceSnapshot {
            cpu_percent_total: self.sys.global_cpu_usage(),
            ram_total_bytes: self.sys.total_memory(),
            ram_available_bytes: crate::compat::available_bytes(&self.sys),
            swap_total_bytes: self.sys.total_swap(),
            swap_used_bytes: self.sys.used_swap(),
            process_ram_bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_is_plausible() {
        let mut s = ResourceSampler::new();
        let a = s.sample();
        let b = s.sample();
        assert!(a.ram_total_bytes > 0);
        assert!(b.ram_available_bytes <= b.ram_total_bytes);
        assert!(b.swap_used_bytes <= b.swap_total_bytes);
        assert!(b.process_ram_bytes.is_some_and(|p| p > 0));
        assert!((0.0..=100.0).contains(&b.cpu_percent_total));
        let json = serde_json::to_string(&b).unwrap();
        assert_eq!(serde_json::from_str::<ResourceSnapshot>(&json).unwrap(), b);
    }
}
