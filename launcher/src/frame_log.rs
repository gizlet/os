//! Optional per-frame timing recorder enabled by `GIZLET_FRAME_LOG=PATH`.
//!
//! Samples are buffered in memory while the launcher runs so disk writes never
//! perturb frame times, then flushed as CSV with a percentile summary on exit.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameSample {
    pub frame: u64,
    pub dt_us: u64,
    pub input_us: u64,
    pub refresh_us: u64,
    pub update_us: u64,
    pub draw_us: u64,
    pub swap_us: u64,
    pub total_us: u64,
}

pub struct FrameLog {
    path: PathBuf,
    samples: Vec<FrameSample>,
}

pub struct FrameTimer {
    start: Instant,
    stage: Instant,
    input_us: u64,
    refresh_us: u64,
    update_us: u64,
    draw_us: u64,
}

impl FrameTimer {
    pub fn start() -> Self {
        let now = Instant::now();
        Self { start: now, stage: now, input_us: 0, refresh_us: 0, update_us: 0, draw_us: 0 }
    }

    fn lap(&mut self) -> u64 {
        let now = Instant::now();
        let us = micros(now.saturating_duration_since(self.stage));
        self.stage = now;
        us
    }

    pub fn mark_input(&mut self) {
        self.input_us = self.lap();
    }

    pub fn mark_refresh(&mut self) {
        self.refresh_us = self.lap();
    }

    pub fn mark_update(&mut self) {
        self.update_us = self.lap();
    }

    pub fn mark_draw(&mut self) {
        self.draw_us = self.lap();
    }

    pub fn finish(mut self, frame: u64, dt_us: u64) -> FrameSample {
        let swap_us = self.lap();
        let total_us = micros(self.stage.saturating_duration_since(self.start));
        FrameSample {
            frame,
            dt_us,
            input_us: self.input_us,
            refresh_us: self.refresh_us,
            update_us: self.update_us,
            draw_us: self.draw_us,
            swap_us,
            total_us,
        }
    }
}

fn micros(duration: Duration) -> u64 {
    duration.as_micros().min(u64::MAX as u128) as u64
}

fn percentile(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() * pct).div_ceil(100)).saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

fn stats(samples: &[FrameSample], field: impl Fn(&FrameSample) -> u64) -> (f64, f64, f64, f64) {
    let mut values: Vec<u64> = samples.iter().map(field).collect();
    values.sort_unstable();
    let ms = |us: u64| us as f64 / 1000.0;
    (ms(percentile(&values, 50)), ms(percentile(&values, 95)), ms(percentile(&values, 99)), ms(values.last().copied().unwrap_or(0)))
}

fn to_csv(samples: &[FrameSample]) -> String {
    let mut out = String::with_capacity(samples.len() * 48 + 64);
    out.push_str("frame,dt_us,input_us,refresh_us,update_us,draw_us,swap_us,total_us\n");
    for s in samples {
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{},{}",
            s.frame, s.dt_us, s.input_us, s.refresh_us, s.update_us, s.draw_us, s.swap_us, s.total_us
        );
    }
    out
}

fn format_summary(samples: &[FrameSample]) -> String {
    let (dt50, dt95, dt99, dtmax) = stats(samples, |s| s.dt_us);
    let (d50, d95, _, _) = stats(samples, |s| s.draw_us);
    let (s50, s95, _, _) = stats(samples, |s| s.swap_us);
    let (t50, t95, _, tmax) = stats(samples, |s| s.total_us);
    format!(
        "gizlet-launcher: frames={} dt_ms(p50/p95/p99/max)={dt50:.2}/{dt95:.2}/{dt99:.2}/{dtmax:.2} draw_ms(p50/p95)={d50:.2}/{d95:.2} swap_ms(p50/p95)={s50:.2}/{s95:.2} total_ms(p50/p95/max)={t50:.2}/{t95:.2}/{tmax:.2}",
        samples.len()
    )
}

impl FrameLog {
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os("GIZLET_FRAME_LOG").filter(|p| !p.is_empty())?;
        Some(Self { path: PathBuf::from(path), samples: Vec::with_capacity(1024) })
    }

    pub fn push(&mut self, sample: FrameSample) {
        self.samples.push(sample);
    }

    pub fn flush(&mut self) {
        if self.samples.is_empty() {
            return;
        }
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(error) = std::fs::write(&self.path, to_csv(&self.samples)) {
            eprintln!("gizlet-launcher: could not write {}: {error}", self.path.display());
        }
        eprintln!("{}", format_summary(&self.samples));
        self.samples.clear();
    }
}

impl Drop for FrameLog {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_and_csv_format_match_samples() {
        let samples: Vec<FrameSample> = (1..=20)
            .map(|i| FrameSample {
                frame: i,
                dt_us: i * 1000,
                input_us: 100,
                refresh_us: if i % 10 == 0 { 500 } else { 0 },
                update_us: 200,
                draw_us: 1500 + i * 100,
                swap_us: 12000,
                total_us: 13800 + i * 100,
            })
            .collect();
        let csv = to_csv(&samples);
        assert!(csv.starts_with("frame,dt_us,input_us,refresh_us,update_us,draw_us,swap_us,total_us\n"));
        assert_eq!(csv.lines().count(), 21);
        assert!(csv.contains("1,1000,100,0,200,1600,12000,13900\n"));
        let summary = format_summary(&samples);
        assert!(summary.contains("frames=20"), "{summary}");
        assert!(summary.contains("dt_ms(p50/p95/p99/max)=10.00/19.00/20.00/20.00"), "{summary}");
    }
}
