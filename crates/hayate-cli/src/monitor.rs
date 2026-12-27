//! Live VM & host performance monitor (`wsm-linux watch`).
//!
//! Reads `/proc/<pid>/stat`, `/proc/<pid>/io`, `/proc/<pid>/status`, and disk
//! image sizes to compute rolling deltas (CPU %, MiB/s read/write, VmRSS,
//! context switch rate) with compact Unicode sparklines and optional JSON/CSV output.

use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Result};
use hayate_proto::{paths, state};
use serde_json::{json, Value};

use super::{util, Ctx};

const SPARK_CHARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Raw cumulative process counters read from `/proc/<pid>`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcSample {
    pub timestamp_ms: u64,
    pub pid: u32,
    pub utime_ticks: u64,
    pub stime_ticks: u64,
    pub rss_kib: u64,
    pub rss_anon_kib: u64,
    pub rss_shmem_kib: u64,
    pub threads: u32,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub vol_ctxt: u64,
    pub nonvol_ctxt: u64,
    pub disk_file_bytes: u64,
}

/// Computed interval metrics between two `ProcSample` snapshots.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcDelta {
    pub elapsed_s: f64,
    pub cpu_percent: f64,
    pub read_bytes_per_s: f64,
    pub write_bytes_per_s: f64,
    pub disk_growth_bytes_per_s: f64,
    pub ctxt_switches_per_s: f64,
    pub rss_kib: u64,
    pub disk_file_bytes: u64,
    pub threads: u32,
}

/// Fixed-capacity ring buffer for rolling sparkline metrics.
#[derive(Debug, Clone)]
pub struct RingBuffer<T> {
    cap: usize,
    data: VecDeque<T>,
}

impl<T> RingBuffer<T> {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            data: VecDeque::with_capacity(cap.max(1)),
        }
    }

    pub fn push(&mut self, value: T) {
        if self.data.len() == self.cap {
            self.data.pop_front();
        }
        self.data.push_back(value);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.data.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.data.iter()
    }
}

/// Render a slice of non-negative values as a Unicode sparkline.
pub fn sparkline(values: &[f64]) -> String {
    if values.is_empty() {
        return String::new();
    }
    let max = values
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .fold(0.0f64, f64::max);
    let mut out = String::with_capacity(values.len() * 3);
    for &v in values {
        if max <= 0.0 || !v.is_finite() || v <= 0.0 {
            out.push(SPARK_CHARS[0]);
        } else {
            let ratio = (v / max).clamp(0.0, 1.0);
            let idx = (ratio * (SPARK_CHARS.len() - 1) as f64).round() as usize;
            out.push(SPARK_CHARS[idx]);
        }
    }
    out
}

/// Parse `utime` (field 14) and `stime` (field 15) from `/proc/<pid>/stat`.
pub fn parse_proc_stat_ticks(stat_text: &str) -> Option<(u64, u64)> {
    // Process comm can contain spaces and parentheses; anchor on the last ')'.
    let close = stat_text.rfind(')')?;
    let rest = stat_text.get(close + 1..)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // fields[0] is state (field 3), so utime (14) -> index 11, stime (15) -> index 12.
    let utime = fields.get(11)?.parse::<u64>().ok()?;
    let stime = fields.get(12)?.parse::<u64>().ok()?;
    Some((utime, stime))
}

/// Parse `read_bytes` and `write_bytes` from `/proc/<pid>/io`.
pub fn parse_proc_io(io_text: &str) -> (u64, u64) {
    let mut r = 0u64;
    let mut w = 0u64;
    for line in io_text.lines() {
        if let Some(rest) = line.strip_prefix("read_bytes:") {
            r = rest.trim().parse::<u64>().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("write_bytes:") {
            w = rest.trim().parse::<u64>().unwrap_or(0);
        }
    }
    (r, w)
}

/// Parse RSS, thread count, and context switches from `/proc/<pid>/status`.
pub fn parse_proc_status(status_text: &str) -> (u64, u64, u64, u32, u64, u64) {
    let mut rss = 0u64;
    let mut anon = 0u64;
    let mut shmem = 0u64;
    let mut threads = 0u32;
    let mut vol = 0u64;
    let mut nonvol = 0u64;
    for line in status_text.lines() {
        let Some((k, rest)) = line.split_once(':') else {
            continue;
        };
        let first_num = rest
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        match k.trim() {
            "VmRSS" => rss = first_num,
            "RssAnon" => anon = first_num,
            "RssShmem" => shmem = first_num,
            "Threads" => threads = first_num as u32,
            "voluntary_ctxt_switches" => vol = first_num,
            "nonvoluntary_ctxt_switches" => nonvol = first_num,
            _ => {}
        }
    }
    (rss, anon, shmem, threads, vol, nonvol)
}

/// Capture one raw snapshot from `/proc/<pid>` and an optional VM disk path.
pub fn sample_process(pid: u32, disk_path: Option<&Path>) -> Option<ProcSample> {
    let base = Path::new("/proc").join(pid.to_string());
    let stat_text = fs::read_to_string(base.join("stat")).ok()?;
    let (utime_ticks, stime_ticks) = parse_proc_stat_ticks(&stat_text)?;
    let status_text = fs::read_to_string(base.join("status")).unwrap_or_default();
    let (rss_kib, rss_anon_kib, rss_shmem_kib, threads, vol_ctxt, nonvol_ctxt) =
        parse_proc_status(&status_text);
    let io_text = fs::read_to_string(base.join("io")).unwrap_or_default();
    let (read_bytes, write_bytes) = parse_proc_io(&io_text);
    let disk_file_bytes = disk_path
        .and_then(|p| fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    Some(ProcSample {
        timestamp_ms,
        pid,
        utime_ticks,
        stime_ticks,
        rss_kib,
        rss_anon_kib,
        rss_shmem_kib,
        threads,
        read_bytes,
        write_bytes,
        vol_ctxt,
        nonvol_ctxt,
        disk_file_bytes,
    })
}

/// Compute rate metrics between two consecutive snapshots.
pub fn compute_delta(prev: &ProcSample, curr: &ProcSample, clk_tck: f64) -> ProcDelta {
    let dt_ms = curr.timestamp_ms.saturating_sub(prev.timestamp_ms);
    let elapsed_s = (dt_ms as f64 / 1000.0).max(0.001);
    let tick_rate = clk_tck.max(1.0);
    let d_cpu_ticks = (curr.utime_ticks.saturating_add(curr.stime_ticks))
        .saturating_sub(prev.utime_ticks.saturating_add(prev.stime_ticks));
    let cpu_s = d_cpu_ticks as f64 / tick_rate;
    let cpu_percent = (cpu_s / elapsed_s) * 100.0;
    let read_bytes_per_s = curr.read_bytes.saturating_sub(prev.read_bytes) as f64 / elapsed_s;
    let write_bytes_per_s = curr.write_bytes.saturating_sub(prev.write_bytes) as f64 / elapsed_s;
    let disk_growth_bytes_per_s =
        curr.disk_file_bytes.saturating_sub(prev.disk_file_bytes) as f64 / elapsed_s;
    let d_ctxt = (curr.vol_ctxt.saturating_add(curr.nonvol_ctxt))
        .saturating_sub(prev.vol_ctxt.saturating_add(prev.nonvol_ctxt));
    let ctxt_switches_per_s = d_ctxt as f64 / elapsed_s;

    ProcDelta {
        elapsed_s,
        cpu_percent,
        read_bytes_per_s,
        write_bytes_per_s,
        disk_growth_bytes_per_s,
        ctxt_switches_per_s,
        rss_kib: curr.rss_kib,
        disk_file_bytes: curr.disk_file_bytes,
        threads: curr.threads,
    }
}

/// Format a `ProcDelta` row as CSV (without trailing newline).
pub fn delta_to_csv_row(ts_ms: u64, d: &ProcDelta) -> String {
    format!(
        "{ts_ms},{:.2},{:.0},{:.0},{:.0},{:.1},{},{},{}",
        d.cpu_percent,
        d.read_bytes_per_s,
        d.write_bytes_per_s,
        d.disk_growth_bytes_per_s,
        d.ctxt_switches_per_s,
        d.rss_kib,
        d.disk_file_bytes,
        d.threads
    )
}

/// Return the CSV header matching `delta_to_csv_row`.
pub fn csv_header() -> &'static str {
    "timestamp_ms,cpu_percent,read_bytes_per_s,write_bytes_per_s,disk_growth_bytes_per_s,ctxt_switches_per_s,rss_kib,disk_file_bytes,threads"
}

fn host_clk_tck() -> f64 {
    let v = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if v > 0 {
        v as f64
    } else {
        100.0
    }
}

/// Format a JSON object for one `ProcDelta`.
pub fn delta_to_json(vm: &str, pid: u32, d: &ProcDelta) -> Value {
    json!({
        "vm": vm,
        "pid": pid,
        "elapsed_s": (d.elapsed_s * 100.0).round() / 100.0,
        "cpu_percent": (d.cpu_percent * 10.0).round() / 10.0,
        "read_bytes_per_s": d.read_bytes_per_s.round() as u64,
        "write_bytes_per_s": d.write_bytes_per_s.round() as u64,
        "disk_growth_bytes_per_s": d.disk_growth_bytes_per_s.round() as u64,
        "ctxt_switches_per_s": d.ctxt_switches_per_s.round() as u64,
        "rss_kib": d.rss_kib,
        "disk_file_bytes": d.disk_file_bytes,
        "threads": d.threads,
    })
}

/// Compute average over a slice of f64 values.
pub fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.iter().sum::<f64>() / values.len() as f64
}

/// CLI handler for `wsm-linux watch <name> [--samples N] [--interval-ms MS] [--csv]`.
pub fn cmd_watch(ctx: &Ctx, name: &str, samples: u32, interval_ms: u64, csv: bool) -> Result<i32> {
    hayate_proto::validate_vm_name(name).map_err(anyhow::Error::msg)?;
    let vm_dir = paths::vm_dir(name);
    let st = state::read_state(&vm_dir)
        .map_err(|e| anyhow!(e))?
        .ok_or_else(|| anyhow!("no state for VM '{name}' — start it with `wsm-linux up {name}`"))?;
    if !st.qemu_alive(&vm_dir) {
        bail!("VM '{name}' is not running");
    }
    let pid = st.qemu_pid as u32;
    let disk_path = super::vm::disk_path(&vm_dir).ok();
    let disk_opt = disk_path.as_deref().filter(|path| path.is_file());
    let clk = host_clk_tck();
    let interval = Duration::from_millis(interval_ms.max(200));

    let mut prev = sample_process(pid, disk_opt)
        .ok_or_else(|| anyhow!("cannot read /proc/{pid} for VM '{name}'"))?;
    let mut cpu_hist = RingBuffer::new(24);
    let mut wr_hist = RingBuffer::new(24);
    let mut json_rows = Vec::new();

    if csv && !ctx.json {
        println!("{}", csv_header());
    } else if !ctx.json {
        println!(
            "wsm-linux watch  vm={name}  pid={pid}  interval={}ms  samples={samples}",
            interval.as_millis()
        );
    }

    for _i in 0..samples.max(1) {
        let start = Instant::now();
        thread::sleep(interval);
        if !st.qemu_alive(&vm_dir) {
            break;
        }
        let Some(curr) = sample_process(pid, disk_opt) else {
            break;
        };
        let d = compute_delta(&prev, &curr, clk);
        cpu_hist.push(d.cpu_percent);
        wr_hist.push(d.write_bytes_per_s);

        if ctx.json {
            json_rows.push(delta_to_json(name, pid, &d));
        } else if csv {
            println!("{}", delta_to_csv_row(curr.timestamp_ms, &d));
        } else {
            let cpu_vec: Vec<f64> = cpu_hist.iter().copied().collect();
            let wr_vec: Vec<f64> = wr_hist.iter().copied().collect();
            println!(
                "  cpu={:>5.1}% {} | wr={:>9}/s {} | disk={:>8} | rss={:>8} | ctxt={:>7.0}/s",
                d.cpu_percent,
                sparkline(&cpu_vec),
                util::human_bytes(d.write_bytes_per_s.round() as u64),
                sparkline(&wr_vec),
                util::human_bytes(d.disk_file_bytes),
                util::human_bytes(d.rss_kib.saturating_mul(1024)),
                d.ctxt_switches_per_s,
            );
        }
        prev = curr;
        let _ = start.elapsed();
    }

    if ctx.json {
        let cpu_vals: Vec<f64> = cpu_hist.iter().copied().collect();
        let wr_vals: Vec<f64> = wr_hist.iter().copied().collect();
        util::print_json(&json!({
            "vm": name,
            "pid": pid,
            "samples": json_rows,
            "avg_cpu_percent": (mean(&cpu_vals) * 10.0).round() / 10.0,
            "avg_write_bytes_per_s": mean(&wr_vals).round() as u64,
        }))?;
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_stat_handles_spaces_in_comm() {
        let line =
            "419407 (qemu system x86) S 1 1 1 0 -1 4194304 100 0 0 0 1234 567 0 0 20 0 12 0 0 0 0";
        assert_eq!(parse_proc_stat_ticks(line), Some((1234, 567)));
    }

    #[test]
    fn parse_io_and_status_fields() {
        let io = "rchar: 100\nwchar: 200\nread_bytes: 4096\nwrite_bytes: 8192\n";
        assert_eq!(parse_proc_io(io), (4096, 8192));

        let st = "VmRSS:\t  512000 kB\nRssAnon:\t  40000 kB\nRssShmem:\t 460000 kB\nThreads:\t11\nvoluntary_ctxt_switches:\t120\nnonvoluntary_ctxt_switches:\t30\n";
        assert_eq!(parse_proc_status(st), (512000, 40000, 460000, 11, 120, 30));
    }

    #[test]
    fn compute_delta_rates() {
        let prev = ProcSample {
            timestamp_ms: 1000,
            pid: 42,
            utime_ticks: 100,
            stime_ticks: 50,
            rss_kib: 1000,
            write_bytes: 0,
            disk_file_bytes: 1_000_000,
            vol_ctxt: 10,
            nonvol_ctxt: 5,
            threads: 4,
            ..Default::default()
        };
        let curr = ProcSample {
            timestamp_ms: 3000,
            pid: 42,
            utime_ticks: 200,
            stime_ticks: 100,
            rss_kib: 1200,
            write_bytes: 4_096_000,
            disk_file_bytes: 5_000_000,
            vol_ctxt: 50,
            nonvol_ctxt: 25,
            threads: 5,
            ..Default::default()
        };
        let d = compute_delta(&prev, &curr, 100.0);
        assert!((d.elapsed_s - 2.0).abs() < 1e-6);
        assert!((d.cpu_percent - 75.0).abs() < 1e-6);
        assert!((d.write_bytes_per_s - 2_048_000.0).abs() < 1e-6);
        assert!((d.disk_growth_bytes_per_s - 2_000_000.0).abs() < 1e-6);
        assert!((d.ctxt_switches_per_s - 30.0).abs() < 1e-6);
    }

    #[test]
    fn sparkline_and_ring_buffer() {
        let mut rb = RingBuffer::new(3);
        assert!(rb.is_empty());
        rb.push(1.0);
        rb.push(2.0);
        rb.push(3.0);
        rb.push(4.0);
        assert_eq!(rb.len(), 3);
        let vals: Vec<f64> = rb.iter().copied().collect();
        assert_eq!(vals, vec![2.0, 3.0, 4.0]);

        let sp = sparkline(&[0.0, 5.0, 10.0]);
        assert_eq!(sp.chars().count(), 3);
        assert_eq!(sp.chars().next(), Some('▁'));
        assert_eq!(sp.chars().last(), Some('█'));
    }

    #[test]
    fn csv_format_matches_header() {
        let d = ProcDelta {
            cpu_percent: 42.5,
            read_bytes_per_s: 100.0,
            write_bytes_per_s: 2048.0,
            disk_growth_bytes_per_s: 2048.0,
            ctxt_switches_per_s: 15.0,
            rss_kib: 5000,
            disk_file_bytes: 99999,
            threads: 8,
            elapsed_s: 1.0,
        };
        let row = delta_to_csv_row(12345, &d);
        assert_eq!(row.split(',').count(), csv_header().split(',').count());
    }
}
