use sysinfo::{MemoryRefreshKind, RefreshKind, System};

use crate::manifest::{CommercialStatus, Manifest};

const MIB: u64 = 1024 * 1024;

/// Source of memory readings (MiB). Implemented via sysinfo and by a fixed mock.
pub trait MemoryProbe {
    fn total_mb(&self) -> u64;
    /// Memory currently available to start new work (not just installed).
    fn available_mb(&self) -> u64;
}

/// Live readings via sysinfo.
#[derive(Debug, Default, Clone, Copy)]
pub struct SysinfoMemoryProbe;

impl SysinfoMemoryProbe {
    fn read() -> System {
        System::new_with_specifics(
            RefreshKind::nothing().with_memory(MemoryRefreshKind::everything()),
        )
    }
}

impl MemoryProbe for SysinfoMemoryProbe {
    fn total_mb(&self) -> u64 {
        Self::read().total_memory() / MIB
    }

    fn available_mb(&self) -> u64 {
        available_bytes(&Self::read()) / MIB
    }
}

/// Available memory in bytes. On macOS `sysinfo` 0.37 reports only free pages (or `0` on
/// macOS 27), while the system hands back file cache and inactive pages on demand. There the
/// largest of three readings counts: `sysinfo`, `vm_stat` (free + inactive + speculative +
/// purgeable) and the kernel's own share of available memory (`kern.memorystatus_level`, the
/// value behind `memory_pressure`), never more than the installed memory.
pub fn available_bytes(sys: &System) -> u64 {
    let reported = sys.available_memory();
    #[cfg(target_os = "macos")]
    {
        let total = sys.total_memory();
        let level = memorystatus_level().map(|pct| total / 100 * pct);
        return [Some(reported), vm_stat_available(), level]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(reported)
            .min(total);
    }
    #[allow(unreachable_code)]
    reported
}

/// Percentage of memory the kernel counts as available (0 to 100).
#[cfg(target_os = "macos")]
fn memorystatus_level() -> Option<u64> {
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.memorystatus_level"])
        .output()
        .ok()?;
    parse_level(&String::from_utf8_lossy(&out.stdout))
}

fn parse_level(text: &str) -> Option<u64> {
    text.trim().parse().ok().filter(|v| *v <= 100)
}

#[cfg(target_os = "macos")]
fn vm_stat_available() -> Option<u64> {
    let out = std::process::Command::new("/usr/bin/vm_stat")
        .output()
        .ok()?;
    parse_vm_stat(&String::from_utf8_lossy(&out.stdout))
}

fn parse_vm_stat(text: &str) -> Option<u64> {
    let page: u64 = text
        .lines()
        .next()?
        .split("page size of ")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let pages = |name: &str| -> u64 {
        text.lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|v| {
                v.trim_start_matches(':')
                    .trim()
                    .trim_end_matches('.')
                    .parse()
                    .ok()
            })
            .unwrap_or(0)
    };
    let total = pages("Pages free")
        + pages("Pages inactive")
        + pages("Pages speculative")
        + pages("Pages purgeable");
    (total > 0).then_some(total * page)
}

/// Fixed readings for tests.
#[derive(Debug, Clone, Copy)]
pub struct FixedMemoryProbe {
    pub total_mb: u64,
    pub available_mb: u64,
}

impl MemoryProbe for FixedMemoryProbe {
    fn total_mb(&self) -> u64 {
        self.total_mb
    }

    fn available_mb(&self) -> u64 {
        self.available_mb
    }
}

/// Whether the app runs in commercial mode (strict license policy, PRO-05/SEC-05).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LicenseMode {
    Commercial,
    NonCommercial,
}

/// Why a model is blocked or flagged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CompatReason {
    #[error("license status unknown; blocked in commercial mode")]
    LicenseUnknown,
    #[error("non-commercial license; blocked in commercial mode")]
    LicenseNonCommercial,
    #[error("needs {required_mb} MiB but the device has only {total_mb} MiB in total")]
    ExceedsTotalMemory { required_mb: u64, total_mb: u64 },
    #[error("needs {required_mb} MiB but only {available_mb} MiB are available now")]
    InsufficientAvailableMemory { required_mb: u64, available_mb: u64 },
    #[error("only {available_mb} MiB available for a peak of {required_mb} MiB: little headroom")]
    TightMemory { required_mb: u64, available_mb: u64 },
}

/// Result of the compatibility check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compatibility {
    Compatible,
    Warning(CompatReason),
    Blocked(CompatReason),
}

/// Compares the manifest's measured peak RAM with the currently available memory and
/// applies the license policy. Warns when less than 20 % headroom remains.
pub fn check_compatibility(
    manifest: &Manifest,
    probe: &dyn MemoryProbe,
    mode: LicenseMode,
) -> Compatibility {
    if mode == LicenseMode::Commercial {
        match manifest.commercial_status {
            CommercialStatus::Allowed | CommercialStatus::Conditional => {}
            CommercialStatus::Unknown => {
                return Compatibility::Blocked(CompatReason::LicenseUnknown);
            }
            CommercialStatus::NonCommercial => {
                return Compatibility::Blocked(CompatReason::LicenseNonCommercial);
            }
        }
    }
    let required_mb = u64::from(manifest.peak_ram_mb);
    let (total_mb, available_mb) = (probe.total_mb(), probe.available_mb());
    if required_mb > total_mb {
        Compatibility::Blocked(CompatReason::ExceedsTotalMemory {
            required_mb,
            total_mb,
        })
    } else if required_mb > available_mb {
        Compatibility::Blocked(CompatReason::InsufficientAvailableMemory {
            required_mb,
            available_mb,
        })
    } else if available_mb < required_mb + required_mb / 5 {
        Compatibility::Warning(CompatReason::TightMemory {
            required_mb,
            available_mb,
        })
    } else {
        Compatibility::Compatible
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Registry;

    fn model(id: &str) -> Manifest {
        Registry::builtin().get(id).unwrap().clone()
    }

    fn mem(total_mb: u64, available_mb: u64) -> FixedMemoryProbe {
        FixedMemoryProbe {
            total_mb,
            available_mb,
        }
    }

    #[test]
    fn memory_rules() {
        let m = model("voxcpm2-bf16"); // 9700
        let c = |p| check_compatibility(&m, &p, LicenseMode::Commercial);
        assert_eq!(c(mem(49152, 30000)), Compatibility::Compatible);
        assert!(matches!(
            c(mem(16384, 11000)),
            Compatibility::Warning(CompatReason::TightMemory { .. })
        ));
        assert!(matches!(
            c(mem(16384, 8000)),
            Compatibility::Blocked(CompatReason::InsufficientAvailableMemory { .. })
        ));
        assert!(matches!(
            c(mem(8192, 8000)),
            Compatibility::Blocked(CompatReason::ExceedsTotalMemory { .. })
        ));
    }

    #[test]
    fn license_blocks_in_commercial_mode_only() {
        let big = mem(65536, 60000);
        for status in [CommercialStatus::Unknown, CommercialStatus::NonCommercial] {
            let mut m = model("voxcpm2-8bit");
            m.commercial_status = status;
            assert!(matches!(
                check_compatibility(&m, &big, LicenseMode::Commercial),
                Compatibility::Blocked(
                    CompatReason::LicenseUnknown | CompatReason::LicenseNonCommercial
                )
            ));
            assert_eq!(
                check_compatibility(&m, &big, LicenseMode::NonCommercial),
                Compatibility::Compatible
            );
        }
    }

    #[test]
    fn conditional_license_does_not_block_commercial_mode() {
        let m = model("fish-audio-drama-3-4bit");
        assert_eq!(m.commercial_status, CommercialStatus::Conditional);
        assert_eq!(
            check_compatibility(&m, &mem(65536, 60000), LicenseMode::Commercial),
            Compatibility::Compatible
        );
    }

    #[test]
    fn vm_stat_output_is_parsed() {
        let text = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free:                                     100.\nPages inactive:                                 200.\nPages speculative:                              10.\nPages purgeable:                                5.\n";
        assert_eq!(parse_vm_stat(text), Some(315 * 16384));
        assert_eq!(parse_vm_stat("garbage"), None);
    }

    #[test]
    fn memorystatus_level_is_a_percentage() {
        assert_eq!(parse_level("57\n"), Some(57));
        assert_eq!(parse_level("101"), None);
        assert_eq!(parse_level("x"), None);
    }

    #[test]
    fn sysinfo_probe_reads_memory() {
        let p = SysinfoMemoryProbe;
        assert!(p.total_mb() > 0);
        assert!(p.available_mb() > 0);
        assert!(p.available_mb() <= p.total_mb());
    }
}
