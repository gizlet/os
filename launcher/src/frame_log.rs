//! Optional per-frame timing recorder enabled by `GIZLET_FRAME_LOG=PATH`.
//!
//! Samples are buffered in memory while the launcher runs so disk writes never
//! perturb frame times, then flushed as CSV with startup milestones and a
//! percentile summary (`p50/p95/p99/max`) on exit.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StartupMilestones {
    pub app_new_us: u64,
    pub splash_wait_us: u64,
    pub init_win_us: u64,
    pub fonts_us: u64,
    pub first_frame_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameSample {
    pub frame: u64,
    pub page: &'static str,
    pub dt_us: u64,
    pub input_us: u64,
    pub refresh_us: u64,
    pub update_us: u64,
    pub prepare_art_us: u64,
    pub prepare_font_us: u64,
    pub prepare_tile_us: u64,
    pub prepare_carousel_us: u64,
    pub draw_us: u64,
    pub swap_us: u64,
    pub end_targets_us: u64,
    pub total_us: u64,
    pub fbo_bakes: u32,
}

pub struct FrameLog {
    path: PathBuf,
    boot_start: Instant,
    milestones: StartupMilestones,
    samples: Vec<FrameSample>,
}

pub struct FrameTimer {
    start: Instant,
    stage: Instant,
    page: &'static str,
    input_us: u64,
    refresh_us: u64,
    update_us: u64,
    prepare_art_us: u64,
    prepare_font_us: u64,
    prepare_tile_us: u64,
    prepare_carousel_us: u64,
    draw_us: u64,
    swap_us: u64,
    end_targets_us: u64,
    fbo_bakes: u32,
}

impl FrameTimer {
    pub fn start() -> Self {
        let now = Instant::now();
        Self {
            start: now,
            stage: now,
            page: "",
            input_us: 0,
            refresh_us: 0,
            update_us: 0,
            prepare_art_us: 0,
            prepare_font_us: 0,
            prepare_tile_us: 0,
            prepare_carousel_us: 0,
            draw_us: 0,
            swap_us: 0,
            end_targets_us: 0,
            fbo_bakes: 0,
        }
    }

    fn lap(&mut self) -> u64 {
        let now = Instant::now();
        let us = micros(now.saturating_duration_since(self.stage));
        self.stage = now;
        us
    }

    pub fn set_page(&mut self, page: &'static str) {
        self.page = page;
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

    pub fn mark_prepare_art(&mut self) {
        self.prepare_art_us = self.lap();
    }

    pub fn mark_prepare_font(&mut self) {
        self.prepare_font_us = self.lap();
    }

    pub fn mark_prepare_tile(&mut self) {
        self.prepare_tile_us = self.lap();
    }

    pub fn mark_prepare_carousel(&mut self, fbo_bakes: u32) {
        self.prepare_carousel_us = self.lap();
        self.fbo_bakes = fbo_bakes;
    }

    pub fn mark_draw(&mut self) {
        self.draw_us = self.lap();
    }

    pub fn mark_swap(&mut self) {
        self.swap_us = self.lap();
    }

    pub fn mark_end_targets(&mut self) {
        self.end_targets_us = self.lap();
    }

    pub fn finish(self, frame: u64, dt_us: u64) -> FrameSample {
        let total_us = micros(self.stage.saturating_duration_since(self.start));
        FrameSample {
            frame,
            page: self.page,
            dt_us,
            input_us: self.input_us,
            refresh_us: self.refresh_us,
            update_us: self.update_us,
            prepare_art_us: self.prepare_art_us,
            prepare_font_us: self.prepare_font_us,
            prepare_tile_us: self.prepare_tile_us,
            prepare_carousel_us: self.prepare_carousel_us,
            draw_us: self.draw_us,
            swap_us: self.swap_us,
            end_targets_us: self.end_targets_us,
            total_us,
            fbo_bakes: self.fbo_bakes,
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

fn to_csv(milestones: &StartupMilestones, samples: &[FrameSample]) -> String {
    let mut out = String::with_capacity(samples.len() * 96 + 256);
    let _ = writeln!(
        out,
        "# startup_us: app_new={} splash_wait={} init_win={} fonts={} first_frame={}",
        milestones.app_new_us,
        milestones.splash_wait_us,
        milestones.init_win_us,
        milestones.fonts_us,
        milestones.first_frame_us
    );
    out.push_str(
        "frame,page,dt_us,input_us,refresh_us,update_us,prepare_art_us,prepare_font_us,prepare_tile_us,prepare_carousel_us,draw_us,swap_us,end_targets_us,total_us,fbo_bakes\n",
    );
    for s in samples {
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            s.frame,
            s.page,
            s.dt_us,
            s.input_us,
            s.refresh_us,
            s.update_us,
            s.prepare_art_us,
            s.prepare_font_us,
            s.prepare_tile_us,
            s.prepare_carousel_us,
            s.draw_us,
            s.swap_us,
            s.end_targets_us,
            s.total_us,
            s.fbo_bakes
        );
    }
    out
}

fn format_summary(milestones: &StartupMilestones, samples: &[FrameSample]) -> String {
    let (dt50, dt95, dt99, dtmax) = stats(samples, |s| s.dt_us);
    let (p50, p95, p99, pmax) =
        stats(samples, |s| s.prepare_art_us + s.prepare_font_us + s.prepare_tile_us + s.prepare_carousel_us);
    let (d50, d95, d99, dmax) = stats(samples, |s| s.draw_us);
    let (s50, s95, s99, smax) = stats(samples, |s| s.swap_us);
    let (t50, t95, t99, tmax) = stats(samples, |s| s.total_us);
    let total_bakes: u64 = samples.iter().map(|s| u64::from(s.fbo_bakes)).sum();
    let ms = |us: u64| us as f64 / 1000.0;
    format!(
        "gizlet-launcher: startup_ms(app_new/splash/init_win/fonts/first_frame)={:.1}/{:.1}/{:.1}/{:.1}/{:.1} frames={} bakes={} dt_ms(p50/p95/p99/max)={dt50:.2}/{dt95:.2}/{dt99:.2}/{dtmax:.2} prep_ms(p50/p95/p99/max)={p50:.2}/{p95:.2}/{p99:.2}/{pmax:.2} draw_ms(p50/p95/p99/max)={d50:.2}/{d95:.2}/{d99:.2}/{dmax:.2} swap_ms(p50/p95/p99/max)={s50:.2}/{s95:.2}/{s99:.2}/{smax:.2} total_ms(p50/p95/p99/max)={t50:.2}/{t95:.2}/{t99:.2}/{tmax:.2}",
        ms(milestones.app_new_us),
        ms(milestones.splash_wait_us),
        ms(milestones.init_win_us),
        ms(milestones.fonts_us),
        ms(milestones.first_frame_us),
        samples.len(),
        total_bakes,
    )
}

impl FrameLog {
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os("GIZLET_FRAME_LOG").filter(|p| !p.is_empty())?;
        Some(Self {
            path: PathBuf::from(path),
            boot_start: Instant::now(),
            milestones: StartupMilestones::default(),
            samples: Vec::with_capacity(1024),
        })
    }

    pub fn mark_app_new(&mut self) {
        self.milestones.app_new_us = micros(self.boot_start.elapsed());
    }

    pub fn mark_splash_wait(&mut self) {
        self.milestones.splash_wait_us = micros(self.boot_start.elapsed());
    }

    pub fn mark_init_win(&mut self) {
        self.milestones.init_win_us = micros(self.boot_start.elapsed());
    }

    pub fn mark_fonts(&mut self) {
        self.milestones.fonts_us = micros(self.boot_start.elapsed());
    }

    pub fn mark_first_frame(&mut self) {
        if self.milestones.first_frame_us == 0 {
            self.milestones.first_frame_us = micros(self.boot_start.elapsed());
        }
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
        if let Err(error) = std::fs::write(&self.path, to_csv(&self.milestones, &self.samples)) {
            eprintln!("gizlet-launcher: could not write {}: {error}", self.path.display());
        }
        eprintln!("{}", format_summary(&self.milestones, &self.samples));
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
        let milestones = StartupMilestones {
            app_new_us: 10_000,
            splash_wait_us: 20_000,
            init_win_us: 120_000,
            fonts_us: 150_000,
            first_frame_us: 175_000,
        };
        let samples: Vec<FrameSample> = (1..=20)
            .map(|i| FrameSample {
                frame: i,
                page: "Home",
                dt_us: i * 1000,
                input_us: 100,
                refresh_us: if i % 10 == 0 { 500 } else { 0 },
                update_us: 200,
                prepare_art_us: 50,
                prepare_font_us: 30,
                prepare_tile_us: 20,
                prepare_carousel_us: 120,
                draw_us: 1500 + i * 100,
                swap_us: 12000,
                end_targets_us: 15,
                total_us: 14035 + i * 100,
                fbo_bakes: if i <= 2 { 2 } else { 0 },
            })
            .collect();
        let csv = to_csv(&milestones, &samples);
        assert!(csv.starts_with("# startup_us: app_new=10000 "));
        assert!(csv.contains("frame,page,dt_us,input_us,refresh_us,update_us,prepare_art_us,prepare_font_us,prepare_tile_us,prepare_carousel_us,draw_us,swap_us,end_targets_us,total_us,fbo_bakes\n"));
        assert_eq!(csv.lines().count(), 22);
        assert!(csv.contains("1,Home,1000,100,0,200,50,30,20,120,1600,12000,15,14135,2\n"));
        let summary = format_summary(&milestones, &samples);
        assert!(summary.contains("frames=20 bakes=4"), "{summary}");
        assert!(summary.contains("dt_ms(p50/p95/p99/max)=10.00/19.00/20.00/20.00"), "{summary}");
    }
}
