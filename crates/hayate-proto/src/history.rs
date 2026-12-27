//! Rolling VM metric history, CPU rate derivation and window statistics.
//! Shared by the TUI dashboard, daemon status endpoints and reports.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// One raw metric sample for a VM.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    /// Wall-clock milliseconds since the Unix epoch.
    pub ts_ms: u64,
    pub rss_kib: u64,
    pub cpu_seconds: f64,
    pub threads: i64,
    pub vcpus: i64,
}

/// Derived per-interval CPU usage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CpuRate {
    pub ts_ms: u64,
    /// CPU cores consumed (sum across host threads).
    pub cores: f64,
    /// Percentage of the VM's configured vCPUs.
    pub percent: f64,
}

/// Aggregate statistics over a window of samples.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Summary {
    pub count: usize,
    pub first_ts_ms: u64,
    pub last_ts_ms: u64,
    pub duration_ms: u64,
    pub rss_min_kib: u64,
    pub rss_max_kib: u64,
    pub rss_latest_kib: u64,
    pub rss_growth_kib: i64,
    pub threads_max: i64,
    pub cpu_latest_cores: f64,
    pub cpu_peak_cores: f64,
    pub cpu_avg_percent: f64,
    pub cpu_peak_percent: f64,
}

/// Bounded FIFO of metric samples, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct History {
    capacity: usize,
    samples: VecDeque<Sample>,
}

impl History {
    /// Create a history holding at most `capacity` samples (minimum 1).
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            samples: VecDeque::new(),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }

    /// Change the capacity, dropping the oldest samples if needed.
    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity.max(1);
        while self.samples.len() > self.capacity {
            self.samples.pop_front();
        }
    }

    /// Append a sample, evicting the oldest when full.
    pub fn push(&mut self, sample: Sample) {
        while self.samples.len() >= self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    pub fn samples(&self) -> impl Iterator<Item = &Sample> {
        self.samples.iter()
    }

    pub fn latest(&self) -> Option<&Sample> {
        self.samples.back()
    }

    pub fn oldest(&self) -> Option<&Sample> {
        self.samples.front()
    }

    /// Return samples with `start_ms <= ts_ms <= end_ms`.
    pub fn between(&self, start_ms: u64, end_ms: u64) -> Vec<Sample> {
        self.samples
            .iter()
            .copied()
            .filter(|s| s.ts_ms >= start_ms && s.ts_ms <= end_ms)
            .collect()
    }

    /// Return samples in the half-open window `(now - window_ms, now]`.
    pub fn window(&self, now_ms: u64, window_ms: u64) -> Vec<Sample> {
        let start = now_ms.saturating_sub(window_ms);
        self.samples
            .iter()
            .copied()
            .filter(|s| s.ts_ms > start && s.ts_ms <= now_ms)
            .collect()
    }

    /// Return the newest `n` samples in chronological order.
    pub fn last_n(&self, n: usize) -> Vec<Sample> {
        let skip = self.samples.len().saturating_sub(n);
        self.samples.iter().skip(skip).copied().collect()
    }

    /// Compute CPU rates for every consecutive pair of samples.
    pub fn cpu_rates(&self) -> Vec<CpuRate> {
        let mut out = Vec::new();
        for pair in self.samples.iter().zip(self.samples.iter().skip(1)) {
            if let Some(rate) = rate_between(pair.0, pair.1) {
                out.push(rate);
            }
        }
        out
    }

    /// Compute aggregate statistics across the stored samples.
    pub fn summary(&self) -> Summary {
        summarize(self.samples.iter().copied().collect::<Vec<_>>().as_slice())
    }
}

/// Computes CPU consumption between two samples. Returns `None` when time
/// does not advance or the counter goes backwards (process restart).
pub fn rate_between(prev: &Sample, next: &Sample) -> Option<CpuRate> {
    let dt_ms = next.ts_ms.checked_sub(prev.ts_ms)?;
    if dt_ms == 0 {
        return None;
    }
    let delta_cpu = next.cpu_seconds - prev.cpu_seconds;
    if !delta_cpu.is_finite() || delta_cpu < 0.0 {
        return None;
    }
    let cores = delta_cpu / (dt_ms as f64 / 1000.0);
    let vcpus = next.vcpus.max(1) as f64;
    let percent = (cores / vcpus * 100.0).clamp(0.0, 100.0);
    Some(CpuRate {
        ts_ms: next.ts_ms,
        cores,
        percent,
    })
}

/// Compute aggregate statistics for a slice of samples (chronological order).
pub fn summarize(samples: &[Sample]) -> Summary {
    if samples.is_empty() {
        return Summary::default();
    }
    let first = samples[0];
    let last = samples[samples.len() - 1];
    let rss_min = samples.iter().map(|s| s.rss_kib).min().unwrap_or(0);
    let rss_max = samples.iter().map(|s| s.rss_kib).max().unwrap_or(0);
    let threads_max = samples.iter().map(|s| s.threads).max().unwrap_or(0);
    let mut rates = Vec::with_capacity(samples.len());
    for pair in samples.windows(2) {
        if let Some(r) = rate_between(&pair[0], &pair[1]) {
            rates.push(r);
        }
    }
    let cpu_latest_cores = rates.last().map(|r| r.cores).unwrap_or(0.0);
    let cpu_peak_cores = rates.iter().map(|r| r.cores).fold(0.0_f64, f64::max);
    let cpu_peak_percent = rates.iter().map(|r| r.percent).fold(0.0_f64, f64::max);
    let cpu_avg_percent = if rates.is_empty() {
        0.0
    } else {
        rates.iter().map(|r| r.percent).sum::<f64>() / rates.len() as f64
    };
    Summary {
        count: samples.len(),
        first_ts_ms: first.ts_ms,
        last_ts_ms: last.ts_ms,
        duration_ms: last.ts_ms.saturating_sub(first.ts_ms),
        rss_min_kib: rss_min,
        rss_max_kib: rss_max,
        rss_latest_kib: last.rss_kib,
        rss_growth_kib: last.rss_kib as i64 - first.rss_kib as i64,
        threads_max,
        cpu_latest_cores,
        cpu_peak_cores,
        cpu_avg_percent,
        cpu_peak_percent,
    }
}

/// Nearest-rank percentile over unsorted values. Returns `None` if empty or
/// `p` is outside `0..=100`.
pub fn percentile(values: &[f64], p: f64) -> Option<f64> {
    if values.is_empty() || !(0.0..=100.0).contains(&p) || !p.is_finite() {
        return None;
    }
    let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(|a, b| a.total_cmp(b));
    let rank = (p / 100.0 * (sorted.len() - 1) as f64).round() as usize;
    Some(sorted[rank.min(sorted.len() - 1)])
}

/// Least-squares slope of RSS (KiB per second) over the samples, useful for
/// spotting memory leaks. Returns 0.0 when fewer than two distinct timestamps.
pub fn rss_slope_kib_per_s(samples: &[Sample]) -> f64 {
    if samples.len() < 2 {
        return 0.0;
    }
    let t0 = samples[0].ts_ms;
    let xs: Vec<f64> = samples
        .iter()
        .map(|s| (s.ts_ms - t0) as f64 / 1000.0)
        .collect();
    let ys: Vec<f64> = samples.iter().map(|s| s.rss_kib as f64).collect();
    let n = xs.len() as f64;
    let mean_x = xs.iter().sum::<f64>() / n;
    let mean_y = ys.iter().sum::<f64>() / n;
    let mut num = 0.0;
    let mut den = 0.0;
    for (x, y) in xs.iter().zip(ys.iter()) {
        num += (x - mean_x) * (y - mean_y);
        den += (x - mean_x) * (x - mean_x);
    }
    if den <= f64::EPSILON {
        0.0
    } else {
        num / den
    }
}

/// Detect a leak-like upward RSS trend: at least `min_samples` samples, a
/// positive slope above `min_kib_per_s`, and sustained growth.
pub fn looks_like_leak(samples: &[Sample], min_samples: usize, min_kib_per_s: f64) -> bool {
    if samples.len() < min_samples.max(2) {
        return false;
    }
    let slope = rss_slope_kib_per_s(samples);
    let first = samples[0].rss_kib as i64;
    let last = samples[samples.len() - 1].rss_kib as i64;
    slope > min_kib_per_s && last > first
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ts: u64, rss: u64, cpu: f64, vcpus: i64) -> Sample {
        Sample {
            ts_ms: ts,
            rss_kib: rss,
            cpu_seconds: cpu,
            threads: 4,
            vcpus,
        }
    }

    #[test]
    fn ring_evicts_oldest() {
        let mut h = History::new(3);
        for i in 1..=5 {
            h.push(sample(i * 1000, i * 100, i as f64, 2));
        }
        assert_eq!(h.len(), 3);
        assert_eq!(h.capacity(), 3);
        let stamps: Vec<u64> = h.samples().map(|s| s.ts_ms).collect();
        assert_eq!(stamps, vec![3000, 4000, 5000]);
        assert_eq!(h.oldest().unwrap().ts_ms, 3000);
        assert_eq!(h.latest().unwrap().ts_ms, 5000);
    }

    #[test]
    fn capacity_can_shrink_and_grow() {
        let mut h = History::new(5);
        for i in 0..5 {
            h.push(sample(i * 1000, 100, 0.0, 1));
        }
        h.set_capacity(2);
        assert_eq!(h.len(), 2);
        assert_eq!(h.latest().unwrap().ts_ms, 4000);
        h.set_capacity(4);
        assert_eq!(h.capacity(), 4);
        assert_eq!(h.len(), 2);
        h.clear();
        assert!(h.is_empty());
    }

    #[test]
    fn cpu_rate_between_samples() {
        let a = sample(1000, 100, 1.0, 4);
        let b = sample(3000, 200, 2.0, 4);
        let r = rate_between(&a, &b).unwrap();
        assert!((r.cores - 0.5).abs() < 1e-9);
        assert!((r.percent - 12.5).abs() < 1e-9);
        assert_eq!(r.ts_ms, 3000);
    }

    #[test]
    fn cpu_rate_rejects_restart_and_zero_dt() {
        let a = sample(1000, 100, 5.0, 2);
        assert!(rate_between(&a, &a).is_none());
        let restarted = sample(2000, 200, 1.0, 2);
        assert!(rate_between(&a, &restarted).is_none());
        let backwards = sample(500, 100, 6.0, 2);
        assert!(rate_between(&a, &backwards).is_none());
    }

    #[test]
    fn history_summary_aggregates() {
        let mut h = History::new(10);
        h.push(sample(0, 1000, 10.0, 2));
        h.push(sample(1000, 1500, 11.0, 2));
        h.push(sample(2000, 1200, 12.0, 2));
        let s = h.summary();
        assert_eq!(s.count, 3);
        assert_eq!(s.duration_ms, 2000);
        assert_eq!(s.rss_min_kib, 1000);
        assert_eq!(s.rss_max_kib, 1500);
        assert_eq!(s.rss_latest_kib, 1200);
        assert_eq!(s.rss_growth_kib, 200);
        assert!((s.cpu_latest_cores - 1.0).abs() < 1e-9);
        assert!((s.cpu_peak_percent - 50.0).abs() < 1e-9);
        assert!((s.cpu_avg_percent - 50.0).abs() < 1e-9);
        assert_eq!(s.threads_max, 4);
        assert!((s.cpu_peak_cores - 1.0).abs() < 1e-9);
    }

    #[test]
    fn empty_summary_is_zero() {
        let s = summarize(&[]);
        assert_eq!(s.count, 0);
        assert_eq!(s.cpu_peak_percent, 0.0);
        assert_eq!(History::new(4).summary(), Summary::default());
    }

    #[test]
    fn window_and_range_queries() {
        let mut h = History::new(10);
        for i in 0..10 {
            h.push(sample(i * 1000, 100, i as f64, 1));
        }
        let w = h.window(9000, 3000);
        let stamps: Vec<u64> = w.iter().map(|s| s.ts_ms).collect();
        assert_eq!(stamps, vec![7000, 8000, 9000]);
        let b = h.between(2000, 4000);
        assert_eq!(b.len(), 3);
        let tail = h.last_n(2);
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[1].ts_ms, 9000);
        assert_eq!(h.last_n(0).len(), 0);
    }

    #[test]
    fn percentiles() {
        let values = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(percentile(&values, 0.0), Some(1.0));
        assert_eq!(percentile(&values, 50.0), Some(3.0));
        assert_eq!(percentile(&values, 100.0), Some(5.0));
        assert_eq!(percentile(&[], 50.0), None);
        assert_eq!(percentile(&values, 101.0), None);
        assert_eq!(percentile(&[f64::NAN, 2.0], 100.0), Some(2.0));
    }

    #[test]
    fn leak_detection() {
        let growing: Vec<Sample> = (0..5)
            .map(|i| sample(i * 1000, 1000 + i * 200, i as f64, 1))
            .collect();
        assert!(looks_like_leak(&growing, 5, 100.0));
        assert!(!looks_like_leak(&growing[..3], 5, 100.0));
        let flat: Vec<Sample> = (0..5)
            .map(|i| sample(i * 1000, 1000, i as f64, 1))
            .collect();
        assert!(!looks_like_leak(&flat, 5, 1.0));
        let falling: Vec<Sample> = (0..5)
            .map(|i| sample(i * 1000, 2000 - i * 100, i as f64, 1))
            .collect();
        assert!(!looks_like_leak(&falling, 5, 1.0));
        assert!(rss_slope_kib_per_s(&growing) > 190.0);
        assert_eq!(rss_slope_kib_per_s(&[]), 0.0);
    }

    #[test]
    fn history_serializes_roundtrip() {
        let mut h = History::new(4);
        h.push(sample(1000, 2048, 0.5, 2));
        let json = serde_json::to_string(&h).unwrap();
        let back: History = serde_json::from_str(&json).unwrap();
        assert_eq!(h, back);
        assert_eq!(back.len(), 1);
    }
}
