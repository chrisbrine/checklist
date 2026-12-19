//! Separate process RSS, allocator usage, and container file cache snapshots.

use super::alloc::{AllocatorSnapshot, CountingAllocator};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProcessRss {
    pub(crate) rss_bytes: Option<u64>,
    pub(crate) peak_rss_bytes: Option<u64>,
    pub(crate) rss_anon_bytes: Option<u64>,
    pub(crate) rss_file_bytes: Option<u64>,
    pub(crate) rss_shmem_bytes: Option<u64>,
    pub(crate) pss_bytes: Option<u64>,
    pub(crate) pss_anon_bytes: Option<u64>,
    pub(crate) pss_file_bytes: Option<u64>,
    pub(crate) private_dirty_bytes: Option<u64>,
    pub(crate) unavailable_reason: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContainerFileCache {
    pub(crate) scope: &'static str,
    pub(crate) current_bytes: Option<u64>,
    pub(crate) peak_bytes: Option<u64>,
    pub(crate) file_bytes: u64,
    pub(crate) active_file_bytes: Option<u64>,
    pub(crate) inactive_file_bytes: Option<u64>,
    pub(crate) file_mapped_bytes: Option<u64>,
    pub(crate) file_dirty_bytes: Option<u64>,
    pub(crate) anon_bytes: Option<u64>,
    pub(crate) slab_bytes: Option<u64>,
    pub(crate) kernel_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MemorySeparation {
    pub(crate) process_rss: ProcessRss,
    pub(crate) allocator_usage: AllocatorSnapshot,
    pub(crate) container_file_cache: Option<ContainerFileCache>,
    pub(crate) container_file_cache_unavailable: Option<&'static str>,
}

impl MemorySeparation {
    pub(crate) fn capture(alloc: &CountingAllocator) -> Self {
        let (container_file_cache, container_file_cache_unavailable) = read_container_file_cache();
        Self {
            process_rss: read_process_rss(),
            allocator_usage: alloc.snapshot(),
            container_file_cache,
            container_file_cache_unavailable,
        }
    }

    pub(crate) fn unavailable_metrics(&self) -> Vec<(&'static str, &'static str)> {
        let mut out = Vec::new();
        if let Some(reason) = self.process_rss.unavailable_reason {
            out.push(("process_rss", reason));
        } else if self.process_rss.pss_bytes.is_none() {
            out.push(("process_pss", "proc_smaps_rollup_unreadable"));
        }
        if let Some(reason) = self.allocator_usage.jemalloc_unavailable {
            out.push(("allocator_jemalloc_stats", reason));
        }
        if let Some(reason) = self.container_file_cache_unavailable {
            out.push(("container_file_cache", reason));
        }
        out
    }

    pub(crate) fn to_json(&self) -> Value {
        let alloc = &self.allocator_usage;
        let jemalloc = alloc.jemalloc.as_ref().map(|j| {
            json!({
                "allocated_bytes": j.allocated_bytes,
                "active_bytes": j.active_bytes,
                "resident_bytes": j.resident_bytes,
                "mapped_bytes": j.mapped_bytes,
                "retained_bytes": j.retained_bytes,
            })
        });
        let cgroup = self.container_file_cache.as_ref().map(|c| {
            json!({
                "scope": c.scope,
                "current_bytes": c.current_bytes,
                "peak_bytes": c.peak_bytes,
                "file_bytes": c.file_bytes,
                "active_file_bytes": c.active_file_bytes,
                "inactive_file_bytes": c.inactive_file_bytes,
                "file_mapped_bytes": c.file_mapped_bytes,
                "file_dirty_bytes": c.file_dirty_bytes,
                "anon_bytes": c.anon_bytes,
                "slab_bytes": c.slab_bytes,
                "kernel_bytes": c.kernel_bytes,
            })
        });
        json!({
            "process_rss": {
                "rss_bytes": self.process_rss.rss_bytes,
                "peak_rss_bytes": self.process_rss.peak_rss_bytes,
                "rss_anon_bytes": self.process_rss.rss_anon_bytes,
                "rss_file_bytes": self.process_rss.rss_file_bytes,
                "rss_shmem_bytes": self.process_rss.rss_shmem_bytes,
                "pss_bytes": self.process_rss.pss_bytes,
                "pss_anon_bytes": self.process_rss.pss_anon_bytes,
                "pss_file_bytes": self.process_rss.pss_file_bytes,
                "private_dirty_bytes": self.process_rss.private_dirty_bytes,
                "unavailable_reason": self.process_rss.unavailable_reason,
            },
            "allocator_usage": {
                "backend": alloc.backend,
                "current_allocated_bytes": alloc.current_allocated_bytes,
                "window_peak_allocated_bytes": alloc.window_peak_allocated_bytes,
                "process_peak_allocated_bytes": alloc.process_peak_allocated_bytes,
                "window_allocated_total_bytes": alloc.window_allocated_total_bytes,
                "window_alloc_ops": alloc.window_alloc_ops,
                "window_dealloc_ops": alloc.window_dealloc_ops,
                "jemalloc": jemalloc,
                "jemalloc_unavailable_reason": alloc.jemalloc_unavailable,
            },
            "container_file_cache": cgroup,
            "container_file_cache_unavailable_reason": self.container_file_cache_unavailable,
        })
    }
}

pub(crate) fn parse_proc_status(status: &str, smaps: Option<&str>) -> ProcessRss {
    let mut rss = ProcessRss {
        rss_bytes: parse_kib_bytes(status, "VmRSS:"),
        peak_rss_bytes: parse_kib_bytes(status, "VmHWM:"),
        rss_anon_bytes: parse_kib_bytes(status, "RssAnon:"),
        rss_file_bytes: parse_kib_bytes(status, "RssFile:"),
        rss_shmem_bytes: parse_kib_bytes(status, "RssShmem:"),
        ..ProcessRss::default()
    };
    if let Some(rollup) = smaps {
        rss.pss_bytes = parse_kib_bytes(rollup, "Pss:");
        rss.pss_anon_bytes = parse_kib_bytes(rollup, "Pss_Anon:");
        rss.pss_file_bytes = parse_kib_bytes(rollup, "Pss_File:");
        rss.private_dirty_bytes = parse_kib_bytes(rollup, "Private_Dirty:");
    }
    if rss.rss_bytes.is_none() {
        rss.unavailable_reason = Some("proc_status_missing_rss");
    }
    rss
}

pub(crate) fn parse_cgroup_v2_relpath(proc_cgroup: &str) -> Option<&str> {
    proc_cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::trim)
        .filter(|rel| rel.starts_with('/'))
}

pub(crate) fn parse_cgroup_memory_stat(
    scope: &'static str,
    stat_text: &str,
    current_text: Option<&str>,
    peak_text: Option<&str>,
) -> Option<ContainerFileCache> {
    let field = |name: &str| -> Option<u64> {
        stat_text.lines().find_map(|line| {
            let mut parts = line.split_whitespace();
            (parts.next() == Some(name))
                .then(|| parts.next()?.parse().ok())
                .flatten()
        })
    };
    let file_bytes = field("file")?;
    Some(ContainerFileCache {
        scope,
        current_bytes: current_text.and_then(|s| s.trim().parse().ok()),
        peak_bytes: peak_text.and_then(|s| s.trim().parse().ok()),
        file_bytes,
        active_file_bytes: field("active_file"),
        inactive_file_bytes: field("inactive_file"),
        file_mapped_bytes: field("file_mapped"),
        file_dirty_bytes: field("file_dirty"),
        anon_bytes: field("anon"),
        slab_bytes: field("slab"),
        kernel_bytes: field("kernel"),
    })
}

fn parse_kib_bytes(text: &str, prefix: &str) -> Option<u64> {
    let kib: u64 = text
        .lines()
        .find_map(|line| line.strip_prefix(prefix))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some(kib.saturating_mul(1024))
}

#[cfg(target_os = "linux")]
fn read_process_rss() -> ProcessRss {
    let Ok(status) = fs::read_to_string("/proc/self/status") else {
        return ProcessRss {
            unavailable_reason: Some("proc_status_unreadable"),
            ..ProcessRss::default()
        };
    };
    let smaps = fs::read_to_string("/proc/self/smaps_rollup").ok();
    parse_proc_status(&status, smaps.as_deref())
}

#[cfg(not(target_os = "linux"))]
fn read_process_rss() -> ProcessRss {
    ProcessRss {
        unavailable_reason: Some("non_linux_procfs"),
        ..ProcessRss::default()
    }
}

#[cfg(target_os = "linux")]
fn read_container_file_cache() -> (Option<ContainerFileCache>, Option<&'static str>) {
    let Ok(cg_text) = fs::read_to_string("/proc/self/cgroup") else {
        return (None, Some("proc_cgroup_unreadable"));
    };
    let Some(rel) = parse_cgroup_v2_relpath(&cg_text) else {
        return (None, Some("cgroup_v2_path_missing"));
    };
    let (dir, scope) = cgroup_v2_dir(rel);
    let Ok(stat_text) = fs::read_to_string(dir.join("memory.stat")) else {
        return (None, Some("cgroup_memory_stat_unreadable"));
    };
    let current = fs::read_to_string(dir.join("memory.current")).ok();
    let peak = fs::read_to_string(dir.join("memory.peak")).ok();
    match parse_cgroup_memory_stat(scope, &stat_text, current.as_deref(), peak.as_deref()) {
        Some(parsed) => (Some(parsed), None),
        None => (None, Some("cgroup_memory_stat_missing_file")),
    }
}

#[cfg(not(target_os = "linux"))]
fn read_container_file_cache() -> (Option<ContainerFileCache>, Option<&'static str>) {
    (None, Some("non_linux_cgroup"))
}

pub(crate) fn cgroup_v2_dir(rel: &str) -> (PathBuf, &'static str) {
    let trimmed = rel.trim_start_matches('/');
    if trimmed.is_empty() {
        (PathBuf::from("/sys/fs/cgroup"), "container_root")
    } else {
        (
            PathBuf::from("/sys/fs/cgroup").join(trimmed),
            "cgroup_v2_leaf",
        )
    }
}
