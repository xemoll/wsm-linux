//! Parsing and formatting helpers for sizes, durations and rates used across
//! Hayate's CLI, daemon and reports.

use std::fmt;

/// Parse a human size such as `64G`, `4096M`, `512MiB`, `1048576` into bytes.
/// Suffixes are binary (1 KiB = 1024 bytes). Returns `None` for empty input,
/// negative values, unknown suffixes or overflow.
pub fn parse_size(input: &str) -> Option<u64> {
    let s = input.trim();
    if s.is_empty() || s.starts_with('-') || s.starts_with('+') {
        return None;
    }
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let (num, suffix) = s.split_at(split);
    if num.is_empty() {
        return None;
    }
    let value: f64 = num.parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let mult: f64 = match suffix.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let bytes = value * mult;
    if bytes > u64::MAX as f64 {
        return None;
    }
    Some(bytes.round() as u64)
}

/// Parse a size and return it in MiB.
pub fn parse_mib(input: &str) -> Option<u64> {
    parse_size(input).map(|b| b / (1024 * 1024))
}

/// Parse a size and return it in KiB.
pub fn parse_kib(input: &str) -> Option<u64> {
    parse_size(input).map(|b| b / 1024)
}

/// Format bytes using binary units with one decimal for values >= 1 KiB.
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < KIB * KIB {
        format!("{:.1} KiB", b / KIB)
    } else if b < KIB * KIB * KIB {
        format!("{:.1} MiB", b / (KIB * KIB))
    } else if b < KIB * KIB * KIB * KIB {
        format!("{:.2} GiB", b / (KIB * KIB * KIB))
    } else {
        format!("{:.2} TiB", b / (KIB * KIB * KIB * KIB))
    }
}

/// Format KiB with binary units.
pub fn format_kib(kib: u64) -> String {
    format_bytes(kib.saturating_mul(1024))
}

/// Format MiB compactly, switching to GiB at 1024 MiB.
pub fn format_mib(mib: u64) -> String {
    if mib >= 1024 {
        format!("{:.1} GiB", mib as f64 / 1024.0)
    } else {
        format!("{mib} MiB")
    }
}

/// Parse a duration such as `250ms`, `5s`, `2m`, `1h` or a plain number of
/// seconds into milliseconds. Sub-millisecond values round to zero.
pub fn parse_duration_ms(input: &str) -> Option<u64> {
    let s = input.trim();
    if s.is_empty() || s.starts_with('-') || s.starts_with('+') {
        return None;
    }
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    if num.is_empty() {
        return None;
    }
    let value: f64 = num.parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let ms_per_unit: f64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "s" | "sec" | "secs" | "second" | "seconds" => 1000.0,
        "ms" | "milli" | "millis" => 1.0,
        "m" | "min" | "mins" | "minute" | "minutes" => 60_000.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000.0,
        "d" | "day" | "days" => 86_400_000.0,
        _ => return None,
    };
    let ms = value * ms_per_unit;
    if ms > u64::MAX as f64 {
        return None;
    }
    Some(ms.round() as u64)
}

/// Format milliseconds as a compact duration (`850ms`, `4.2s`, `3m05s`,
/// `2h04m`).
pub fn format_duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else if ms < 3_600_000 {
        let total = ms / 1000;
        format!("{}m{:02}s", total / 60, total % 60)
    } else if ms < 86_400_000 {
        let total_min = ms / 60_000;
        format!("{}h{:02}m", total_min / 60, total_min % 60)
    } else {
        let total_h = ms / 3_600_000;
        format!("{}d{:02}h", total_h / 24, total_h % 24)
    }
}

/// Parse a percentage in `0..=100`.
pub fn parse_percent(input: &str) -> Option<f64> {
    let s = input.trim().trim_end_matches('%').trim();
    let value: f64 = s.parse().ok()?;
    if value.is_finite() && (0.0..=100.0).contains(&value) {
        Some(value)
    } else {
        None
    }
}

/// Format a percentage from a ratio where 1.0 means 100%.
pub fn format_ratio(ratio: f64) -> String {
    if !ratio.is_finite() {
        return "0%".to_string();
    }
    format!("{:.0}%", (ratio.clamp(0.0, 1.0)) * 100.0)
}

/// Parse a TCP/UDP port (`1..=65535`).
pub fn parse_port(input: &str) -> Option<u16> {
    let port: u32 = input.trim().parse().ok()?;
    if (1..=65535).contains(&port) {
        Some(port as u16)
    } else {
        None
    }
}

/// Format a transfer rate given an amount and elapsed milliseconds.
pub fn format_rate_per_sec(amount: u64, elapsed_ms: u64) -> String {
    if elapsed_ms == 0 || amount == 0 {
        return "0 B/s".to_string();
    }
    let per_sec = amount as f64 * 1000.0 / elapsed_ms as f64;
    format!("{}/s", format_bytes(per_sec.round() as u64))
}

/// Format a throughput in KiB/s using MiB/s above 1024 KiB/s.
pub fn format_throughput_kib(kib_per_s: f64) -> String {
    if !kib_per_s.is_finite() || kib_per_s <= 0.0 {
        return "0 KiB/s".to_string();
    }
    if kib_per_s >= 1024.0 {
        format!("{:.2} MiB/s", kib_per_s / 1024.0)
    } else {
        format!("{kib_per_s:.1} KiB/s")
    }
}

/// Validate a host:port pair, returning `(host, port)`.
pub fn parse_host_port(input: &str) -> Option<(String, u16)> {
    let (host, port) = input.trim().rsplit_once(':')?;
    if host.is_empty() || host.contains(char::is_whitespace) {
        return None;
    }
    Some((host.to_string(), parse_port(port)?))
}

/// Parse an SSH `hostfwd` fragment in the form
/// `tcp:127.0.0.1:2222-:22` and return `(bind, host_port, guest_port)`.
pub fn parse_hostfwd(fragment: &str) -> Option<(String, u16, u16)> {
    let rest = fragment.trim().strip_prefix("tcp:")?;
    let (left, right) = rest.split_once('-')?;
    let (bind, host_port) = left.rsplit_once(':')?;
    let guest_port = right.rsplit_once(':').map(|(_, p)| p).unwrap_or(right);
    Some((
        bind.to_string(),
        parse_port(host_port)?,
        parse_port(guest_port)?,
    ))
}

/// A validated 1-based page/page-size pair used for list pagination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    pub index: usize,
    pub size: usize,
}

impl Page {
    pub fn new(index: usize, size: usize) -> Option<Self> {
        if size == 0 || index == 0 {
            return None;
        }
        Some(Self { index, size })
    }

    /// Number of pages for `total` items (at least 1).
    pub fn page_count(self, total: usize) -> usize {
        total.div_ceil(self.size).max(1)
    }

    /// Zero-based item range `[start, end)` clipped to `total`.
    pub fn range(self, total: usize) -> (usize, usize) {
        let start = (self.index - 1).saturating_mul(self.size).min(total);
        let end = (start + self.size).min(total);
        (start, end)
    }
}

impl fmt::Display for Page {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.index, self.size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_parsing_accepts_binary_suffixes() {
        assert_eq!(parse_size("512"), Some(512));
        assert_eq!(parse_size("1k"), Some(1024));
        assert_eq!(parse_size("64M"), Some(64 * 1024 * 1024));
        assert_eq!(parse_size("2GiB"), Some(2 * 1024 * 1024 * 1024));
        assert_eq!(parse_size("1.5M"), Some(1_572_864));
        assert_eq!(parse_mib("4096M"), Some(4096));
        assert_eq!(parse_kib("1M"), Some(1024));
    }

    #[test]
    fn size_parsing_rejects_bad_values() {
        assert_eq!(parse_size(""), None);
        assert_eq!(parse_size("-1G"), None);
        assert_eq!(parse_size("abc"), None);
        assert_eq!(parse_size("12XB"), None);
        assert_eq!(parse_size("1.2.3G"), None);
        assert_eq!(parse_size("999999999999999999999999T"), None);
    }

    #[test]
    fn size_formatting_switches_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(1024 * 1024), "1.0 MiB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GiB");
        assert_eq!(format_bytes(2 * 1024_u64.pow(4)), "2.00 TiB");
        assert_eq!(format_mib(512), "512 MiB");
        assert_eq!(format_mib(2048), "2.0 GiB");
        assert_eq!(format_kib(2048), "2.0 MiB");
    }

    #[test]
    fn durations_parse_and_format() {
        assert_eq!(parse_duration_ms("250ms"), Some(250));
        assert_eq!(parse_duration_ms("5"), Some(5000));
        assert_eq!(parse_duration_ms("2s"), Some(2000));
        assert_eq!(parse_duration_ms("3m"), Some(180_000));
        assert_eq!(parse_duration_ms("1.5h"), Some(5_400_000));
        assert_eq!(parse_duration_ms("2d"), Some(172_800_000));
        assert_eq!(parse_duration_ms("-5s"), None);
        assert_eq!(parse_duration_ms("5w"), None);
        assert_eq!(format_duration_ms(0), "0ms");
        assert_eq!(format_duration_ms(900), "900ms");
        assert_eq!(format_duration_ms(4200), "4.2s");
        assert_eq!(format_duration_ms(185_000), "3m05s");
        assert_eq!(format_duration_ms(7_440_000), "2h04m");
        assert_eq!(format_duration_ms(2 * 86_400_000 + 3 * 3_600_000), "2d03h");
    }

    #[test]
    fn percent_helpers_clamp_and_parse() {
        assert_eq!(parse_percent("50"), Some(50.0));
        assert_eq!(parse_percent("12.5%"), Some(12.5));
        assert_eq!(parse_percent("101"), None);
        assert_eq!(parse_percent("-1"), None);
        assert_eq!(format_ratio(0.256), "26%");
        assert_eq!(format_ratio(2.0), "100%");
        assert_eq!(format_ratio(f64::NAN), "0%");
    }

    #[test]
    fn ports_and_hostfwd() {
        assert_eq!(parse_port("2222"), Some(2222));
        assert_eq!(parse_port("0"), None);
        assert_eq!(parse_port("65536"), None);
        assert_eq!(parse_port("ssh"), None);
        assert_eq!(
            parse_host_port("127.0.0.1:2222"),
            Some(("127.0.0.1".to_string(), 2222))
        );
        assert_eq!(parse_host_port("missing-port"), None);
        assert_eq!(
            parse_hostfwd("tcp:127.0.0.1:2222-:22"),
            Some(("127.0.0.1".to_string(), 2222, 22))
        );
        assert_eq!(parse_hostfwd("udp:1:2-:3"), None);
    }

    #[test]
    fn rates_format_cleanly() {
        assert_eq!(format_rate_per_sec(1024, 1000), "1.0 KiB/s");
        assert_eq!(format_rate_per_sec(0, 1000), "0 B/s");
        assert_eq!(format_rate_per_sec(1024, 0), "0 B/s");
        assert_eq!(format_throughput_kib(512.0), "512.0 KiB/s");
        assert_eq!(format_throughput_kib(2048.0), "2.00 MiB/s");
        assert_eq!(format_throughput_kib(f64::NAN), "0 KiB/s");
    }

    #[test]
    fn pagination_ranges() {
        let p = Page::new(2, 10).unwrap();
        assert_eq!(p.range(25), (10, 20));
        assert_eq!(p.range(12), (10, 12));
        assert_eq!(p.page_count(25), 3);
        assert_eq!(p.page_count(0), 1);
        assert_eq!(p.to_string(), "2/10");
        assert!(Page::new(0, 10).is_none());
        assert!(Page::new(1, 0).is_none());
    }
}
