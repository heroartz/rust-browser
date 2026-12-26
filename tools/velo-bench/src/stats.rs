//! Pure statistical aggregation engine (`p50`, `p95`, `min`, `max`, `stddev`, `IQR`, `Δ%`).

use serde::{Deserialize, Serialize};

/// Complete distribution summary for a benchmark metric across `N` runs.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SummaryStats {
    pub n: usize,
    pub p50: f64,
    pub p95: f64,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub stddev: f64,
    pub iqr: f64,
    pub samples: Vec<f64>,
}

impl SummaryStats {
    /// Computes exact percentile, spread, and dispersion metrics from finite samples.
    #[must_use]
    pub fn from_samples(raw: &[f64]) -> Self {
        let mut sorted: Vec<f64> = raw.iter().copied().filter(|v| v.is_finite()).collect();
        if sorted.is_empty() {
            return Self::default();
        }
        sorted.sort_by(f64::total_cmp);
        let n = sorted.len();
        let min = sorted[0];
        let max = sorted[n - 1];
        let mean = sorted.iter().sum::<f64>() / (n as f64);
        let variance = if n > 1 {
            sorted
                .iter()
                .map(|v| {
                    let d = v - mean;
                    d * d
                })
                .sum::<f64>()
                / ((n - 1) as f64)
        } else {
            0.0
        };
        let stddev = variance.sqrt();
        let p25 = linear_percentile(&sorted, 0.25);
        let p50 = linear_percentile(&sorted, 0.50);
        let p75 = linear_percentile(&sorted, 0.75);
        let p95 = linear_percentile(&sorted, 0.95);

        Self {
            n,
            p50: round2(p50),
            p95: round2(p95),
            min: round2(min),
            max: round2(max),
            mean: round2(mean),
            stddev: round2(stddev),
            iqr: round2((p75 - p25).max(0.0)),
            samples: raw.iter().copied().map(round2).collect(),
        }
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.n == 0
    }
}

/// Linearly interpolated percentile on a non-empty ascending slice (`p` in `0.0..=1.0`).
#[must_use]
pub fn linear_percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let clamped = p.clamp(0.0, 1.0);
    let idx = clamped * ((sorted.len() - 1) as f64);
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        let frac = idx - (lo as f64);
        sorted[lo] + (sorted[hi] - sorted[lo]) * frac
    }
}

/// Percentage delta of Velo relative to another browser:
/// `((velo - competitor) / competitor) * 100.0`.
/// Negative values mean Velo is lower (faster / less RAM).
#[must_use]
pub fn delta_percent_vs_competitor(velo: f64, competitor: f64) -> Option<f64> {
    if !velo.is_finite() || !competitor.is_finite() || competitor.abs() < 1e-9 {
        return None;
    }
    Some(round1(((velo - competitor) / competitor) * 100.0))
}

/// Formats a `Δ%` badge cleanly (e.g. `"-62.4%"` or `"+4.1%"`).
#[must_use]
pub fn format_delta(delta: Option<f64>) -> String {
    match delta {
        Some(v) if v > 0.05 => format!("+{v:.1}%"),
        Some(v) if v < -0.05 => format!("{v:.1}%"),
        Some(_) => String::from("0.0%"),
        None => String::from("—"),
    }
}

#[inline]
#[must_use]
pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[inline]
#[must_use]
pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_exact_percentiles_iqr_and_stddev() {
        let stats = SummaryStats::from_samples(&[10.0, 20.0, 30.0, 40.0, 50.0]);
        assert_eq!(stats.n, 5);
        assert!((stats.p50 - 30.0).abs() < 1e-6);
        assert!((stats.p95 - 48.0).abs() < 1e-6);
        assert!((stats.min - 10.0).abs() < 1e-6);
        assert!((stats.max - 50.0).abs() < 1e-6);
        assert!((stats.iqr - 20.0).abs() < 1e-6);
        assert!((stats.stddev - 15.81).abs() < 0.02);
    }

    #[test]
    fn computes_delta_percent_and_handles_zero_denominator() {
        assert_eq!(delta_percent_vs_competitor(120.0, 300.0), Some(-60.0));
        assert_eq!(delta_percent_vs_competitor(150.0, 100.0), Some(50.0));
        assert_eq!(delta_percent_vs_competitor(10.0, 0.0), None);
        assert_eq!(format_delta(Some(-62.44)), "-62.4%");
        assert_eq!(format_delta(Some(12.3)), "+12.3%");
    }
}
