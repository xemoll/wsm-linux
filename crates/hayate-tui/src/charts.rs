//! Tiny text visualisation helpers for the Monitor and VM detail panes.
//!
//! Everything here is pure: values in, Unicode/ASCII strings out. That keeps
//! the dashboard readable over plain SSH sessions and makes the rendering
//! unit-testable.

/// Unicode block sparkline glyphs from low to high.
pub const SPARK_GLYPHS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Render `values` as a sparkline of at most `width` glyphs.
pub fn sparkline(values: &[f64], width: usize) -> String {
    if values.is_empty() || width == 0 {
        return String::new();
    }
    let start = values.len().saturating_sub(width);
    let slice = &values[start..];
    let finite: Vec<f64> = slice
        .iter()
        .map(|v| if v.is_finite() { *v } else { 0.0 })
        .collect();
    let max = finite.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let min = finite.iter().copied().fold(f64::INFINITY, f64::min);
    let span = max - min;
    if span <= f64::EPSILON {
        return SPARK_GLYPHS[0].to_string().repeat(finite.len());
    }
    finite
        .iter()
        .map(|v| {
            let norm = ((v - min) / span).clamp(0.0, 1.0);
            let idx = (norm * (SPARK_GLYPHS.len() - 1) as f64).round() as usize;
            SPARK_GLYPHS[idx.min(SPARK_GLYPHS.len() - 1)]
        })
        .collect()
}

/// Render a horizontal bar (`█` filled, `░` empty) with a fractional ratio.
pub fn bar(ratio: f64, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let ratio = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let filled = (ratio * width as f64).round() as usize;
    let filled = filled.min(width);
    let mut out = String::with_capacity(width * 3);
    for _ in 0..filled {
        out.push('█');
    }
    for _ in filled..width {
        out.push('░');
    }
    out
}

/// Human readable binary size from KiB.
pub fn human_kib(kib: u64) -> String {
    if kib >= 1024 * 1024 {
        format!("{:.1} GiB", kib as f64 / (1024.0 * 1024.0))
    } else if kib >= 1024 {
        format!("{:.1} MiB", kib as f64 / 1024.0)
    } else {
        format!("{kib} KiB")
    }
}

/// Human readable size from bytes.
pub fn human_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Format seconds as `1h 02m`, `3m 05s` or `42s`.
pub fn human_duration(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "-".to_string();
    }
    let total = seconds.round() as u64;
    if total >= 3600 {
        format!("{}h {:02}m", total / 3600, (total % 3600) / 60)
    } else if total >= 60 {
        format!("{}m {:02}s", total / 60, total % 60)
    } else {
        format!("{total}s")
    }
}

/// Compute per-interval CPU fraction (0.0..=N) from cumulative CPU seconds.
pub fn cpu_rate(prev_cpu_s: f64, next_cpu_s: f64, dt_s: f64) -> f64 {
    if dt_s <= 0.0 || !prev_cpu_s.is_finite() || !next_cpu_s.is_finite() {
        return 0.0;
    }
    ((next_cpu_s - prev_cpu_s) / dt_s).max(0.0)
}

/// Format a CPU fraction as a percentage of `vcpus` cores.
pub fn cpu_percent(rate: f64, vcpus: i64) -> f64 {
    let cores = vcpus.max(1) as f64;
    (rate / cores * 100.0).clamp(0.0, 100.0)
}

/// Rolling resource sample for one VM.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VmSample {
    /// Resident memory in MiB.
    pub rss_mib: f64,
    /// CPU usage as a fraction of one core (1.0 == one full core).
    pub cpu_cores: f64,
    /// Guest uptime in seconds.
    pub uptime_s: f64,
}

/// Rolling host sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostSample {
    pub available_gib: f64,
    pub total_gib: f64,
    pub jitter_score: f64,
    pub ksm: bool,
}

impl HostSample {
    /// Fraction of host memory currently in use (0..=1).
    pub fn used_ratio(&self) -> f64 {
        if self.total_gib <= 0.0 {
            return 0.0;
        }
        ((self.total_gib - self.available_gib) / self.total_gib).clamp(0.0, 1.0)
    }
}

/// Fixed-capacity sample history (oldest dropped first).
#[derive(Debug, Clone)]
pub struct History<T> {
    samples: Vec<T>,
    capacity: usize,
}

impl<T: Copy> History<T> {
    /// Create a history holding at most `capacity` samples.
    pub fn new(capacity: usize) -> Self {
        Self {
            samples: Vec::new(),
            capacity: capacity.max(1),
        }
    }

    /// Append a sample, dropping the oldest when full.
    pub fn push(&mut self, sample: T) {
        if self.samples.len() >= self.capacity {
            let overflow = self.samples.len() + 1 - self.capacity;
            self.samples.drain(0..overflow);
        }
        self.samples.push(sample);
    }

    /// Samples oldest first.
    pub fn samples(&self) -> &[T] {
        &self.samples
    }

    /// Number of stored samples.
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Most recent sample.
    pub fn last(&self) -> Option<&T> {
        self.samples.last()
    }

    /// Capacity.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Clear all samples.
    pub fn clear(&mut self) {
        self.samples.clear();
    }
}

/// Extract a numeric series from samples using a field function.
pub fn series<T: Copy>(history: &History<T>, f: impl Fn(T) -> f64) -> Vec<f64> {
    history.samples().iter().map(|s| f(*s)).collect()
}

/// Formats a throughput rate (KiB/s) compactly.
pub fn rate_kib_s(kib: u64) -> String {
    if kib >= 1024 {
        format!("{:.1} MiB/s", kib as f64 / 1024.0)
    } else {
        format!("{kib} KiB/s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparkline_handles_empty_and_flat() {
        assert_eq!(sparkline(&[], 10), "");
        assert_eq!(sparkline(&[1.0, 2.0], 0), "");
        assert_eq!(sparkline(&[5.0, 5.0, 5.0], 10), "▁▁▁");
    }

    #[test]
    fn sparkline_maps_range_and_trims_to_width() {
        let line = sparkline(&[0.0, 0.5, 1.0], 3);
        assert_eq!(line.chars().count(), 3);
        assert_eq!(line.chars().next(), Some('▁'));
        assert_eq!(line.chars().last(), Some('█'));
        let trimmed = sparkline(&[1.0, 2.0, 3.0, 4.0, 5.0], 2);
        assert_eq!(trimmed.chars().count(), 2);
        assert_eq!(trimmed, "▁█");
    }

    #[test]
    fn sparkline_tolerates_non_finite_values() {
        let line = sparkline(&[f64::NAN, 1.0, f64::INFINITY], 3);
        assert_eq!(line.chars().count(), 3);
    }

    #[test]
    fn bars_fill_fraction() {
        assert_eq!(bar(0.0, 4), "░░░░");
        assert_eq!(bar(1.0, 4), "████");
        assert_eq!(bar(0.5, 4), "██░░");
        assert_eq!(bar(2.0, 4), "████");
        assert_eq!(bar(-1.0, 4), "░░░░");
        assert_eq!(bar(0.5, 0), "");
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_kib(512), "512 KiB");
        assert_eq!(human_kib(2048), "2.0 MiB");
        assert_eq!(human_kib(1024 * 1024 * 3), "3.0 GiB");
        assert_eq!(human_bytes(999), "999 B");
        assert_eq!(human_bytes(2048), "2.0 KiB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(human_bytes(3 * 1024 * 1024 * 1024), "3.00 GiB");
    }

    #[test]
    fn durations() {
        assert_eq!(human_duration(42.0), "42s");
        assert_eq!(human_duration(125.0), "2m 05s");
        assert_eq!(human_duration(3720.0), "1h 02m");
        assert_eq!(human_duration(-1.0), "-");
        assert_eq!(human_duration(f64::NAN), "-");
    }

    #[test]
    fn cpu_rates_and_percent() {
        assert_eq!(cpu_rate(10.0, 12.0, 2.0), 1.0);
        assert_eq!(cpu_rate(12.0, 10.0, 2.0), 0.0);
        assert_eq!(cpu_rate(1.0, 2.0, 0.0), 0.0);
        assert_eq!(cpu_percent(2.0, 4), 50.0);
        assert_eq!(cpu_percent(8.0, 4), 100.0);
        assert_eq!(cpu_percent(1.0, 0), 100.0);
    }

    #[test]
    fn host_ratio() {
        let h = HostSample {
            available_gib: 4.0,
            total_gib: 16.0,
            jitter_score: 95.0,
            ksm: true,
        };
        assert!((h.used_ratio() - 0.75).abs() < 1e-9);
        let zero = HostSample {
            total_gib: 0.0,
            ..h
        };
        assert_eq!(zero.used_ratio(), 0.0);
    }

    #[test]
    fn history_is_bounded() {
        let mut h = History::new(3);
        assert!(h.is_empty());
        for i in 0..5 {
            h.push(i);
        }
        assert_eq!(h.len(), 3);
        assert_eq!(h.capacity(), 3);
        assert_eq!(h.samples(), &[2, 3, 4]);
        assert_eq!(h.last(), Some(&4));
        assert_eq!(series(&h, |v| v as f64 * 2.0), vec![4.0, 6.0, 8.0]);
        h.clear();
        assert!(h.is_empty());
        assert_eq!(h.last(), None);
    }

    #[test]
    fn history_min_capacity_is_one() {
        let mut h = History::new(0);
        h.push(1);
        h.push(2);
        assert_eq!(h.samples(), &[2]);
    }

    #[test]
    fn rate_format() {
        assert_eq!(rate_kib_s(500), "500 KiB/s");
        assert_eq!(rate_kib_s(2048), "2.0 MiB/s");
    }
}
