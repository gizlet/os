//! On-demand, offscreen checks. Never take DRM master or run an app's private
//! player from the system CLI. Each driver probe gets a separate deadline.

use super::{read_optional_trimmed, report, sorted_dir_entries};
use gizlet_base::process;
use gizlet_packages::apps;
use serde::Serialize;
use std::fmt::Write;
use std::path::Path;
use std::time::{Duration, Instant};

const PROBE_TIMEOUT: Duration = Duration::from_secs(6);
const VIDEO: &str = "gizlet-video-info";
const SAMPLE: &str = "share/gizlet/video-sample.h264";

#[derive(Serialize)]
struct VideoNode {
    path: String,
    name: Option<String>,
    driver: Option<String>,
}

fn video_nodes(dir: &Path) -> Vec<VideoNode> {
    sorted_dir_entries(dir)
        .into_iter()
        .filter_map(|entry| {
            let node = entry.file_name()?.to_str()?;
            node.strip_prefix("video")?.parse::<u32>().ok()?;
            let driver = std::fs::read_link(entry.join("device/driver")).ok();
            Some(VideoNode {
                path: format!("/dev/{node}"),
                name: read_optional_trimmed(&entry.join("name")),
                driver: driver
                    .as_deref()
                    .and_then(Path::file_name)
                    .map(|name| name.to_string_lossy().into_owned()),
            })
        })
        .collect()
}

#[derive(Serialize)]
struct Probe {
    status: &'static str,
    elapsed_ms: u128,
    lines: Vec<String>,
}

impl Probe {
    fn run(program: &Path, args: &[&str]) -> Self {
        let start = Instant::now();
        let (status, lines) = match program.to_str().filter(|_| program.is_file()) {
            None => ("missing", Vec::new()),
            Some(path) => match process::run_status_for(PROBE_TIMEOUT, path, args) {
                Ok((status, out, _)) if status.success() => {
                    // Only include stdout from known tools. Loader and driver errors
                    // on stderr can contain private paths and environment values.
                    let text = report::redact_text(&process::strip_ansi(&out));
                    let lines = text
                        .lines()
                        .take(128)
                        .map(|s| s.chars().take(256).collect())
                        .collect();
                    ("ok", lines)
                }
                Ok(_) => ("failed", Vec::new()),
                Err(_) if start.elapsed() >= PROBE_TIMEOUT => ("timeout", Vec::new()),
                Err(_) => ("failed", Vec::new()),
            },
        };
        Self {
            status,
            elapsed_ms: start.elapsed().as_millis(),
            lines,
        }
    }

    fn runtime(root: &Path, tool: &str, args: &[&str]) -> Self {
        let bin = root.join("bin");
        let helper = bin.join(tool);
        if !helper.is_file() {
            return Self {
                status: "missing",
                elapsed_ms: 0,
                lines: Vec::new(),
            };
        }
        let mut argv = vec![helper.to_str().unwrap_or_default()];
        argv.extend_from_slice(args);
        Self::run(&bin.join("gizlet-run"), &argv)
    }

    fn render(&self, out: &mut String, label: &str) {
        let _ = writeln!(out, "{label}: {} ({} ms)", self.status, self.elapsed_ms);
        for line in &self.lines {
            let _ = writeln!(out, "  {line}");
        }
    }
}

#[derive(Serialize)]
struct Decode {
    path: &'static str,
    decoder: Option<String>,
    format: Option<String>,
    attempts: Vec<Attempt>,
}

#[derive(Serialize)]
struct Attempt {
    decoder: String,
    status: &'static str,
    elapsed_ms: u128,
}

#[derive(Serialize)]
struct Media {
    status: &'static str,
    hwdec: Vec<String>,
    sdl_video_drivers: Vec<String>,
    h264_1080p: Decode,
}

fn media(probe: Probe, mut decode: impl FnMut(&str) -> Probe) -> Media {
    let values = |prefix: &str| -> Vec<String> {
        probe
            .lines
            .iter()
            .filter_map(|line| line.strip_prefix(prefix))
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)))
            .map(String::from)
            .collect()
    };
    let hwdec = values("hwdec ");
    let mut candidates = values("h264 ");
    // Preserve GStreamer's rank within each group. Test the registered V4L2
    // decoders first, then the software fallback, even after a child crashes.
    candidates.sort_by_key(|name| !hwdec.contains(name));
    let mut result = Decode {
        path: "unavailable",
        decoder: None,
        format: None,
        attempts: Vec::new(),
    };
    for decoder in candidates {
        let attempt = decode(&decoder);
        let format = attempt
            .lines
            .iter()
            .find_map(|s| s.strip_prefix("frame "))
            .filter(|s| !s.is_empty());
        let status = if attempt.status == "ok" && format.is_none() {
            "failed"
        } else {
            attempt.status
        };
        result.attempts.push(Attempt {
            decoder: decoder.clone(),
            status,
            elapsed_ms: attempt.elapsed_ms,
        });
        if status == "ok" {
            result.path = if hwdec.contains(&decoder) {
                "hardware"
            } else {
                "software"
            };
            result.decoder = Some(decoder);
            result.format = format.map(String::from);
            break;
        }
        result.path = "failed";
    }
    Media {
        status: probe.status,
        hwdec,
        sdl_video_drivers: values("sdl "),
        h264_1080p: result,
    }
}

#[derive(Serialize)]
struct Mpv {
    hwdec: Probe,
    vo: Probe,
}

#[derive(Serialize)]
struct Report {
    board: String,
    runtime_id: Option<String>,
    v4l2: Vec<VideoNode>,
    drm: Vec<report::DrmConnectorInfo>,
    media: Media,
    opengl_es: Probe,
    vulkan: Probe,
    system_mpv: Option<Mpv>,
}

impl Report {
    fn collect(root: &Path) -> Self {
        let sample = root.join(SAMPLE);
        let media = media(Probe::runtime(root, VIDEO, &[]), |name| {
            Probe::runtime(root, VIDEO, &[name, sample.to_str().unwrap_or_default()])
        });
        // The stock image has no mpv. Never search app folders or a caller's PATH.
        let mpv = Path::new("/usr/bin/mpv");
        let system_mpv = mpv.is_file().then(|| Mpv {
            hwdec: Probe::run(mpv, &["--no-config", "--load-scripts=no", "--hwdec=help"]),
            vo: Probe::run(mpv, &["--no-config", "--load-scripts=no", "--vo=help"]),
        });
        Self {
            board: super::detect_board_model().short_name().to_owned(),
            runtime_id: read_optional_trimmed(&root.join("runtime-id")),
            v4l2: video_nodes(Path::new("/sys/class/video4linux")),
            drm: report::drm_connectors(),
            media,
            opengl_es: Probe::runtime(root, "gizlet-gl-info", &[]),
            vulkan: Probe::runtime(root, "gizlet-vk-info", &[]),
            system_mpv,
        }
    }

    fn render_text(&self) -> String {
        let mut out = format!(
            "Video diagnostics | {} | Runtime 1 {}\n",
            self.board,
            self.runtime_id.as_deref().unwrap_or("unknown")
        );
        if self.v4l2.is_empty() {
            out.push_str("V4L2: no video nodes found\n");
        }
        for node in &self.v4l2 {
            let _ = writeln!(
                out,
                "V4L2: {}  {}  driver={}",
                node.path,
                node.name.as_deref().unwrap_or("unknown"),
                node.driver.as_deref().unwrap_or("unknown")
            );
        }
        let list = |items: &[String]| {
            if items.is_empty() {
                "none".into()
            } else {
                items.join(", ")
            }
        };
        let m = &self.media;
        if m.status == "ok" {
            let _ = writeln!(out, "GStreamer hwdec (registered): {}", list(&m.hwdec));
        } else {
            let _ = writeln!(out, "Runtime 1 video probe: {}", m.status);
        }
        let d = &m.h264_1080p;
        let _ = write!(out, "H.264 1920x1080 (one frame, offscreen): {}", d.path);
        if let (Some(name), Some(format)) = (&d.decoder, &d.format) {
            let _ = write!(out, " via {name} ({format})");
        }
        out.push('\n');
        for a in &d.attempts {
            let _ = writeln!(out, "  {}: {} ({} ms)", a.decoder, a.status, a.elapsed_ms);
        }
        if m.status == "ok" {
            let _ = writeln!(
                out,
                "SDL2 video drivers (compiled): {}",
                list(&m.sdl_video_drivers)
            );
        }
        for connector in &self.drm {
            let _ = writeln!(
                out,
                "DRM: {} {} {}",
                connector.name,
                connector.status.as_deref().unwrap_or("unknown"),
                connector.modes.join(", ")
            );
        }
        self.opengl_es.render(&mut out, "OpenGL ES (offscreen)");
        self.vulkan.render(&mut out, "Vulkan (enumeration)");
        if let Some(mpv) = &self.system_mpv {
            mpv.hwdec.render(&mut out, "System mpv hwdec (compiled)");
            mpv.vo.render(&mut out, "System mpv VO (compiled)");
        } else {
            out.push_str("System mpv: not installed (app bundles are separate)\n");
        }
        out
    }
}

pub fn command(library: &apps::Library, args: &[String]) -> Result<(), String> {
    if !args.is_empty() && args != ["--json"] {
        return Err("usage: gizlet diag video [--json]".into());
    }
    let report = Report::collect(&apps::runtime_1_root(library));
    if args.is_empty() {
        print!("{}", report.render_text());
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(status: &'static str, output: &str) -> Probe {
        Probe {
            status,
            lines: output.lines().map(String::from).collect(),
            elapsed_ms: 1,
        }
    }

    const INVENTORY: &str = "sdl KMSDRM\nsdl wayland\nh264 avdec_h264\nhwdec v4l2slvp8dec\nhwdec v4l2slh264dec\nh264 v4l2slh264dec";

    #[test]
    fn prefer_hardware_only_after_a_decoded_frame() {
        let m = media(probe("ok", INVENTORY), |name| {
            assert_eq!(name, "v4l2slh264dec");
            probe("ok", "frame NV12")
        });
        assert_eq!(m.sdl_video_drivers, ["KMSDRM", "wayland"]);
        assert_eq!(m.hwdec, ["v4l2slvp8dec", "v4l2slh264dec"]);
        assert_eq!(m.h264_1080p.path, "hardware");
        assert_eq!(m.h264_1080p.format.as_deref(), Some("NV12"));
        assert_eq!(m.h264_1080p.attempts.len(), 1);
    }

    #[test]
    fn a_timeout_or_missing_frame_falls_back_and_keeps_the_failed_attempt() {
        for status in ["timeout", "failed", "ok"] {
            let m = media(probe("ok", INVENTORY), |name| match name {
                "v4l2slh264dec" => probe(status, ""),
                "avdec_h264" => probe("ok", "frame I420"),
                _ => panic!("unexpected decoder {name}"),
            });
            let d = m.h264_1080p;
            assert_eq!(d.path, "software");
            assert_eq!(d.decoder.as_deref(), Some("avdec_h264"));
            assert_eq!(d.attempts.len(), 2);
            assert_eq!(
                d.attempts[0].status,
                if status == "ok" { "failed" } else { status }
            );
        }
    }

    #[test]
    fn distinguish_no_probe_no_decoder_and_decode_failure() {
        let missing = media(probe("missing", ""), |_| unreachable!());
        assert_eq!(missing.status, "missing");
        assert_eq!(missing.h264_1080p.path, "unavailable");
        let other_codec = media(probe("ok", "hwdec v4l2slvp9dec"), |_| unreachable!());
        assert_eq!(other_codec.h264_1080p.path, "unavailable");
        let failed = media(probe("ok", INVENTORY), |_| probe("failed", ""));
        assert_eq!(failed.h264_1080p.path, "failed");
        assert!(failed.h264_1080p.decoder.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn read_actual_video_nodes_including_those_without_driver_links() {
        let dir = gizlet_base::testing::temp("diag-video-nodes");
        std::fs::create_dir_all(dir.join("video3/device")).unwrap();
        std::fs::write(dir.join("video3/name"), "rockchip,px30-vpu-dec\n").unwrap();
        std::os::unix::fs::symlink("../../drivers/hantro-vpu", dir.join("video3/device/driver")).unwrap();
        std::fs::create_dir_all(dir.join("video0")).unwrap();
        std::fs::create_dir_all(dir.join("video-test")).unwrap();
        let nodes = video_nodes(&dir);
        assert_eq!(nodes.len(), 2);
        assert!(nodes[0].driver.is_none());
        assert_eq!(nodes[1].path, "/dev/video3");
        assert_eq!(nodes[1].name.as_deref(), Some("rockchip,px30-vpu-dec"));
        assert_eq!(nodes[1].driver.as_deref(), Some("hantro-vpu"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
