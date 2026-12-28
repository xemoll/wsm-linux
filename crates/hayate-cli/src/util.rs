//! Small output helpers shared by the CLI commands.

use anyhow::{Context, Result};
use serde_json::Value;
use std::fs::{self, File};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub fn publish_file<T>(
    path: &Path,
    replace: bool,
    write: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    publish_file_if(path, replace, |_| Ok(true), write)
}

pub fn publish_file_if<T>(
    path: &Path,
    replace: bool,
    accept: impl FnOnce(&File) -> Result<bool>,
    write: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    let tmp = path.with_added_extension(format!("{}.tmp", std::process::id()));
    let file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("cannot create {}", tmp.display()))?;
    let result: Result<T> = (|| {
        let value = write(&tmp)?;
        file.sync_all()?;
        if !accept(&file)? {
            fs::remove_file(&tmp)?;
        } else if replace {
            fs::rename(&tmp, path)?;
        } else {
            fs::hard_link(&tmp, path)?;
        }
        Ok(value)
    })();
    if !replace || result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    let value = result.with_context(|| format!("cannot publish {}", path.display()))?;
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    File::open(parent)
        .and_then(|dir| dir.sync_all())
        .with_context(|| format!("published {} but cannot sync directory", path.display()))?;
    Ok(value)
}

pub fn print_json(v: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = n as f64;
    let mut idx = 0;
    while value >= 1024.0 && idx < UNITS.len() - 1 {
        value /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{n} B")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[idx])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[idx])
    } else {
        format!("{value:.2} {}", UNITS[idx])
    }
}

pub fn human_uptime(secs: i64) -> String {
    if secs < 0 {
        return "-".into();
    }
    let d = secs / 86400;
    let h = (secs % 86400) / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if d > 0 {
        format!("{d}d {h}h {m}m")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

pub fn human_age(now: i64, then: i64) -> String {
    if then <= 0 {
        "-".into()
    } else {
        human_uptime(now.saturating_sub(then))
    }
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Escape a string for POSIX single-quoted shell embedding.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Render an aligned table. The first row is treated as the header.
pub fn table(rows: &[Vec<String>]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let mut widths = vec![0usize; cols];
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            widths[i] = widths[i].max(c.chars().count());
        }
    }
    let mut out = String::new();
    for (ri, r) in rows.iter().enumerate() {
        let mut line = String::new();
        for (i, c) in r.iter().enumerate() {
            let w = widths[i];
            let pad = w.saturating_sub(c.chars().count());
            line.push_str(c);
            if i + 1 < r.len() {
                line.push_str(&" ".repeat(pad + 2));
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
        if ri == 0 {
            let total: usize = widths.iter().sum::<usize>() + 2 * (cols.saturating_sub(1));
            out.push_str(&"-".repeat(total));
            out.push('\n');
        }
    }
    out
}

pub fn tail_lines(path: &std::path::Path, n: usize) -> Result<Vec<String>> {
    let file = std::fs::File::open(path)?;
    hayate_proto::events::read_tail(file, path, n, 4 * 1024 * 1024).map_err(anyhow::Error::msg)
}
