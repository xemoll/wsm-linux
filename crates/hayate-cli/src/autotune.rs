//! Live QEMU thread affinity autotuner (`wsm-linux autotune`).
//!
//! QEMU dynamically spawns new `worker` and `iou-wrk-*` threads during heavy
//! disk I/O (e.g. macOS Recovery downloads). By default those threads inherit
//! a broad mask that can overlap SMT siblings of pinned `CPU n/KVM` threads.
//! `wsm-linux autotune` detects those newly spawned threads and moves them to
//! unused physical cores using `sched_setaffinity` without restarting the VM.

use std::collections::BTreeSet;
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use hayate_proto::{paths, state};
use serde_json::json;

use super::diagnostics::{
    detect_smt_contention, format_cpu_list, parse_status_affinity, read_smt_siblings,
    scan_process_threads, ThreadAffinity,
};
use super::{util, Ctx};

/// Action taken for one thread during an autotune pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebalanceAction {
    pub tid: u32,
    pub comm: String,
    pub old_cpus: Vec<u32>,
    pub new_cpus: Vec<u32>,
    pub applied: bool,
    pub error: Option<String>,
}

/// Summary of one autotune pass against a running VM process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutotunePass {
    pub pid: u32,
    pub threads_scanned: usize,
    pub vcpu_count: usize,
    pub target_housekeeping_cpus: Vec<u32>,
    pub actions: Vec<RebalanceAction>,
}

impl AutotunePass {
    pub fn applied_count(&self) -> usize {
        self.actions.iter().filter(|a| a.applied).count()
    }

    pub fn failed_count(&self) -> usize {
        self.actions.iter().filter(|a| !a.applied).count()
    }
}

/// Compute the set of logical CPUs that belong to physical cores NOT occupied by any vCPU.
pub fn compute_free_housekeeping_cpus(
    threads: &[ThreadAffinity],
    siblings: &std::collections::BTreeMap<u32, Vec<u32>>,
) -> Vec<u32> {
    let mut busy = BTreeSet::new();
    for t in threads {
        if t.is_vcpu {
            for &c in &t.allowed_cpus {
                busy.insert(c);
                if let Some(sibs) = siblings.get(&c) {
                    for &s in sibs {
                        busy.insert(s);
                    }
                }
            }
        }
    }
    let mut free = BTreeSet::new();
    for (&cpu, sibs) in siblings {
        if !busy.contains(&cpu) {
            free.insert(cpu);
        }
        for &s in sibs {
            if !busy.contains(&s) {
                free.insert(s);
            }
        }
    }
    free.into_iter().collect()
}

/// Apply Linux `sched_setaffinity(2)` to move thread `tid` onto `cpus`.
pub fn set_thread_affinity(tid: u32, cpus: &[u32]) -> std::io::Result<()> {
    if cpus.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "target CPU list is empty",
        ));
    }
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        for &cpu in cpus {
            if (cpu as usize) < (libc::CPU_SETSIZE as usize) {
                libc::CPU_SET(cpu as usize, &mut set);
            }
        }
        let rc = libc::sched_setaffinity(tid as libc::pid_t, std::mem::size_of_val(&set), &set);
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
}

/// Execute one live rebalancing pass for `pid` (optionally dry-run).
pub fn run_pass(pid: u32, dry_run: bool) -> AutotunePass {
    let threads = scan_process_threads(pid);
    let siblings = read_smt_siblings();
    let vcpu_count = threads.iter().filter(|t| t.is_vcpu).count();
    let mut target = compute_free_housekeeping_cpus(&threads, &siblings);
    let allowed = parse_status_affinity(
        &std::fs::read_to_string("/proc/thread-self/status").unwrap_or_default(),
    );
    target.retain(|cpu| allowed.binary_search(cpu).is_ok());
    let conflicts = detect_smt_contention(&threads, &siblings);

    let mut pass = AutotunePass {
        pid,
        threads_scanned: threads.len(),
        vcpu_count,
        target_housekeeping_cpus: target.clone(),
        actions: Vec::new(),
    };

    if target.is_empty() || conflicts.is_empty() {
        return pass;
    }

    for (t, _overlap) in conflicts {
        if dry_run {
            pass.actions.push(RebalanceAction {
                tid: t.tid,
                comm: t.comm,
                old_cpus: t.allowed_cpus,
                new_cpus: target.clone(),
                applied: true,
                error: None,
            });
            continue;
        }
        match set_thread_affinity(t.tid, &target) {
            Ok(()) => pass.actions.push(RebalanceAction {
                tid: t.tid,
                comm: t.comm,
                old_cpus: t.allowed_cpus,
                new_cpus: target.clone(),
                applied: true,
                error: None,
            }),
            Err(e) => pass.actions.push(RebalanceAction {
                tid: t.tid,
                comm: t.comm,
                old_cpus: t.allowed_cpus,
                new_cpus: target.clone(),
                applied: false,
                error: Some(e.to_string()),
            }),
        }
    }
    pass
}

/// CLI handler for `wsm-linux autotune <name> [--dry-run] [--passes N] [--interval-ms MS]`.
pub fn cmd_autotune(
    ctx: &Ctx,
    name: &str,
    dry_run: bool,
    passes: u32,
    interval_ms: u64,
) -> Result<i32> {
    let vm_dir = paths::vm_dir(name);
    let st = state::read_state(&vm_dir)
        .map_err(|e| anyhow!(e))?
        .ok_or_else(|| anyhow!("no state for VM '{name}' — start it with `wsm-linux up {name}`"))?;
    if !st.qemu_alive(&vm_dir) {
        bail!("VM '{name}' is not running");
    }
    let pid = st.qemu_pid as u32;
    let total_passes = passes.max(1);
    let interval = Duration::from_millis(interval_ms.max(250));
    let mut results = Vec::new();

    for i in 0..total_passes {
        if i > 0 {
            thread::sleep(interval);
            if !st.qemu_alive(&vm_dir) {
                break;
            }
        }
        let pass = run_pass(pid, dry_run);
        if !ctx.json {
            let mode = if dry_run { "dry-run" } else { "applied" };
            println!(
                "wsm-linux autotune [{}/{}] ({mode})  vm={name}  pid={pid}  target=[{}]  scanned={}  moved={}  failed={}",
                i + 1,
                total_passes,
                format_cpu_list(&pass.target_housekeeping_cpus),
                pass.threads_scanned,
                pass.applied_count(),
                pass.failed_count()
            );
            for a in &pass.actions {
                if a.applied {
                    println!(
                        "  -> tid={} ({}) [{}] => [{}]",
                        a.tid,
                        a.comm,
                        format_cpu_list(&a.old_cpus),
                        format_cpu_list(&a.new_cpus)
                    );
                } else {
                    println!(
                        "  !! tid={} ({}) failed: {}",
                        a.tid,
                        a.comm,
                        a.error.as_deref().unwrap_or("unknown")
                    );
                }
            }
        }
        results.push(pass);
    }

    if ctx.json {
        let arr: Vec<_> = results
            .iter()
            .map(|p| {
                json!({
                    "pid": p.pid,
                    "threads_scanned": p.threads_scanned,
                    "vcpu_count": p.vcpu_count,
                    "target_cpus": p.target_housekeeping_cpus,
                    "applied": p.applied_count(),
                    "failed": p.failed_count(),
                    "actions": p.actions.iter().map(|a| json!({
                        "tid": a.tid,
                        "comm": a.comm,
                        "old_cpus": a.old_cpus,
                        "new_cpus": a.new_cpus,
                        "applied": a.applied,
                        "error": a.error,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        util::print_json(&json!({
            "vm": name,
            "pid": pid,
            "dry_run": dry_run,
            "passes": arr,
        }))?;
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn free_housekeeping_excludes_vcpu_smt_siblings() {
        let mut sibs = BTreeMap::new();
        sibs.insert(0, vec![0, 6]);
        sibs.insert(1, vec![1, 7]);
        sibs.insert(2, vec![2, 8]);
        sibs.insert(3, vec![3, 9]);
        sibs.insert(4, vec![4, 10]);
        sibs.insert(5, vec![5, 11]);

        let threads = vec![
            ThreadAffinity {
                tid: 10,
                comm: "CPU 0/KVM".into(),
                allowed_cpus: vec![0],
                is_vcpu: true,
                vcpu_index: Some(0),
            },
            ThreadAffinity {
                tid: 11,
                comm: "CPU 1/KVM".into(),
                allowed_cpus: vec![1],
                is_vcpu: true,
                vcpu_index: Some(1),
            },
            ThreadAffinity {
                tid: 12,
                comm: "CPU 2/KVM".into(),
                allowed_cpus: vec![2],
                is_vcpu: true,
                vcpu_index: Some(2),
            },
            ThreadAffinity {
                tid: 13,
                comm: "CPU 3/KVM".into(),
                allowed_cpus: vec![3],
                is_vcpu: true,
                vcpu_index: Some(3),
            },
        ];
        let free = compute_free_housekeeping_cpus(&threads, &sibs);
        assert_eq!(free, vec![4, 5, 10, 11]);
    }

    #[test]
    fn free_housekeeping_empty_when_all_cores_taken() {
        let mut sibs = BTreeMap::new();
        sibs.insert(0, vec![0, 1]);
        let threads = vec![ThreadAffinity {
            tid: 1,
            comm: "CPU 0/KVM".into(),
            allowed_cpus: vec![0],
            is_vcpu: true,
            vcpu_index: Some(0),
        }];
        let free = compute_free_housekeeping_cpus(&threads, &sibs);
        assert!(free.is_empty());
    }
}
