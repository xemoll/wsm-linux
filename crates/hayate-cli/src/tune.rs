//! `wsm-linux tune`: inspect and apply the host kernel settings macOS guests need.

use anyhow::{bail, Context, Result};
use serde_json::json;
use std::fs;
use std::path::Path;

use hayate_proto::VERSION;

use super::{diagnostics::parse_meminfo_kib, util, Ctx};

const MODPROBE_CONF: &str = "/etc/modprobe.d/hayate-kvm.conf";
const IGNORE_MSRS_PARAM: &str = "/sys/module/kvm/parameters/ignore_msrs";
const REPORT_IGNORED_MSRS_PARAM: &str = "/sys/module/kvm/parameters/report_ignored_msrs";
const NR_HUGEPAGES: &str = "/proc/sys/vm/nr_hugepages";
const HUGEPAGES_SYSCTL: &str = "/etc/sysctl.d/90-hayate-hugepages.conf";
const HUGEPAGES_TMPFILES: &str = "/etc/tmpfiles.d/hayate-hugepages.conf";

fn read_trim(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn pool_pages(mib: u64, page_kib: u64, total: u64, available_kib: u64) -> Result<u64> {
    if page_kib != 2048 {
        bail!("--hugepages requires a default hugepage size of 2 MiB");
    }
    if mib == 0 || mib & 1 != 0 {
        bail!("--hugepages must be a positive multiple of 2 MiB");
    }
    let pages = mib / 2;
    let available_mib = available_kib / 1024;
    if pages.saturating_sub(total) > available_mib.saturating_sub(4096) / 2 {
        bail!("cannot grow the hugepage pool to {mib} MiB: {available_mib} MiB available, keeping 4096 MiB for Linux and other applications");
    }
    Ok(pages)
}

fn euid() -> u32 {
    unsafe { libc::geteuid() }
}

fn write_file(path: &str, content: &str, actions: &mut Vec<String>) -> Result<()> {
    if let Some(parent) = Path::new(path).parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
    }
    fs::write(path, content).with_context(|| format!("cannot write {path}"))?;
    actions.push(format!("wrote {path}"));
    Ok(())
}

pub fn run(ctx: &Ctx, apply: bool, hugepages: Option<u64>) -> Result<i32> {
    let uid = euid();
    let ignore_msrs = read_trim(IGNORE_MSRS_PARAM).unwrap_or_else(|| "N".to_string());
    let mut memory = parse_meminfo_kib(&fs::read_to_string("/proc/meminfo")?);
    let hp_total = memory.get("HugePages_Total").copied().unwrap_or_default();
    let hp_free = memory.get("HugePages_Free").copied().unwrap_or_default();
    let hp_size = memory.get("Hugepagesize").copied().unwrap_or_default();
    let conf = read_trim(MODPROBE_CONF);
    let conf_present = Path::new(MODPROBE_CONF).is_file();
    let ignore_on = ignore_msrs.eq_ignore_ascii_case("Y") || ignore_msrs == "1";

    if !apply {
        if hugepages.is_some() {
            bail!("--hugepages requires --apply and changes the system-wide pool");
        }
        let v = json!({
            "applied": false,
            "euid": uid,
            "version": VERSION,
            "ignore_msrs": ignore_msrs,
            "ignore_msrs_ok": ignore_on,
            "modprobe_conf": MODPROBE_CONF,
            "modprobe_conf_present": conf_present,
            "modprobe_conf_content": conf,
            "hugepages_total": hp_total,
            "hugepages_free": hp_free,
            "hugepages_size_kib": hp_size,
        });
        if ctx.json {
            util::print_json(&v)?;
        } else {
            println!("wsm-linux tune — kernel settings for macOS guests");
            println!(
                "  KVM ignore_msrs       {} ({})",
                ignore_msrs,
                if ignore_on { "ok" } else { "needs fixing" }
            );
            println!(
                "  modprobe config       {} ({})",
                MODPROBE_CONF,
                if conf_present { "present" } else { "absent" }
            );
            if let Some(c) = &conf {
                for l in c.lines() {
                    println!("    {l}");
                }
            }
            println!(
                "  hugepages             {hp_total} total / {hp_free} free x {hp_size} KiB ({:.1} GiB pool)",
                hp_total as f64 * hp_size as f64 / (1024.0 * 1024.0)
            );
            println!();
            if !ignore_on {
                println!("  sudo wsm-linux tune --apply  # enable ignore_msrs if needed for macOS");
            }
            println!("  Hugepages are optional. Other apps cannot use reserved RAM.");
        }
        return Ok(if ignore_on { 0 } else { 1 });
    }

    if uid != 0 {
        bail!(
            "--apply needs root: run `sudo wsm-linux tune --apply{}`",
            if hugepages.is_some() {
                " --hugepages N"
            } else {
                ""
            }
        );
    }

    let pool = hugepages
        .map(|mib| {
            let available = memory.get("MemAvailable").copied().unwrap_or_default();
            pool_pages(mib, hp_size, hp_total, available).map(|pages| (mib, pages))
        })
        .transpose()?;
    let mut actions: Vec<String> = Vec::new();
    // 1. Modprobe configuration (persistent across reboots).
    let wanted_conf = "options kvm ignore_msrs=1 report_ignored_msrs=0\n";
    if conf.as_deref() != Some(wanted_conf.trim()) {
        write_file(MODPROBE_CONF, wanted_conf, &mut actions)?;
    } else {
        actions.push(format!("{MODPROBE_CONF} already up to date"));
    }
    // 2. Live parameter (takes effect for new VMs without reloading KVM).
    let mut live_ok = ignore_on;
    if Path::new(IGNORE_MSRS_PARAM).exists() {
        match fs::write(IGNORE_MSRS_PARAM, "1\n") {
            Ok(()) => {
                live_ok = true;
                actions.push(format!("set {IGNORE_MSRS_PARAM}=1"));
            }
            Err(e) => {
                actions.push(format!(
                    "could not write {IGNORE_MSRS_PARAM} ({e}); it will apply after reboot/reload"
                ));
            }
        }
    } else {
        actions.push(format!(
            "{IGNORE_MSRS_PARAM} not present (kvm not loaded yet); config applies on next boot"
        ));
    }
    if Path::new(REPORT_IGNORED_MSRS_PARAM).exists() {
        match fs::write(REPORT_IGNORED_MSRS_PARAM, "0\n") {
            Ok(()) => actions.push(format!("set {REPORT_IGNORED_MSRS_PARAM}=0")),
            Err(e) => actions.push(format!("could not write {REPORT_IGNORED_MSRS_PARAM} ({e})")),
        }
    }

    // 3. Optional hugepage pool.
    let mut hp_note: Option<String> = None;
    if let Some((mib, pages)) = pool {
        fs::write(NR_HUGEPAGES, format!("{pages}\n"))
            .with_context(|| format!("cannot write {NR_HUGEPAGES}"))?;
        actions.push(format!(
            "requested {pages} hugepages of {hp_size} KiB ({mib} MiB) via {NR_HUGEPAGES}"
        ));
        write_file(
            HUGEPAGES_SYSCTL,
            &format!("vm.nr_hugepages = {pages}\n"),
            &mut actions,
        )?;
        write_file(
            HUGEPAGES_TMPFILES,
            "# Hayate: allow kvm group users to allocate 2 MiB hugepages in /dev/hugepages\nd /dev/hugepages 1775 root kvm -\n",
            &mut actions,
        )?;
        if Path::new("/dev/hugepages").is_dir() {
            let status = std::process::Command::new("chown")
                .args(["root:kvm", "/dev/hugepages"])
                .status();
            let mode = std::process::Command::new("chmod")
                .args(["1775", "/dev/hugepages"])
                .status();
            if status.map(|s| s.success()).unwrap_or(false)
                && mode.map(|s| s.success()).unwrap_or(false)
            {
                actions.push("set /dev/hugepages to root:kvm 1775".to_string());
            } else {
                actions.push(
                    "warning: could not chown/chmod /dev/hugepages (root:kvm 1775)".to_string(),
                );
            }
        }
        memory = parse_meminfo_kib(&fs::read_to_string("/proc/meminfo")?);
        let now_total = memory.get("HugePages_Total").copied().unwrap_or_default();
        if now_total < pages {
            let note = format!(
                "only {now_total} of {pages} hugepages are allocated now; memory may be fragmented — reboot or free RAM and re-run"
            );
            actions.push(note.clone());
            hp_note = Some(note);
        }
    }

    let v = json!({
        "applied": true,
        "euid": uid,
        "version": VERSION,
        "ignore_msrs": if live_ok { "Y" } else { &ignore_msrs },
        "ignore_msrs_ok": live_ok,
        "modprobe_conf": MODPROBE_CONF,
        "hugepages_total": memory.get("HugePages_Total").copied().unwrap_or_default(),
        "hugepages_free": memory.get("HugePages_Free").copied().unwrap_or_default(),
        "hugepages_size_kib": hp_size,
        "hugepages_note": hp_note,
        "actions": actions,
    });
    if ctx.json {
        util::print_json(&v)?;
    } else {
        println!("wsm-linux tune --apply");
        for a in &actions {
            println!("  - {a}");
        }
        if !live_ok {
            println!("  ! ignore_msrs is not active yet; reboot before starting a macOS VM");
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::pool_pages;

    #[test]
    fn pool_growth_leaves_memory_for_running_apps() {
        let available = 6144 * 1024;
        assert_eq!(pool_pages(8192, 2048, 3072, available).unwrap(), 4096);
        assert!(pool_pages(8192, 2048, 3071, available).is_err());
        assert_eq!(pool_pages(4096, 2048, 4096, 0).unwrap(), 2048);
        assert!(pool_pages(8192, 1048576, 0, u64::MAX).is_err());
        for invalid in [0, 1, 4097, u64::MAX - 1, u64::MAX] {
            assert!(pool_pages(invalid, 2048, 0, u64::MAX).is_err());
        }
    }
}
