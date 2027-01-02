//! The Gizlet launcher: a home screen, settings and a button test, drawn with
//! rayui's painter in logical units so one layout fits the R36S's 640×480
//! panel, a desktop window and anything between.
//!
//! Options: `--probe` prints what the device reports and exits; `--version`.
//! The session (`gizlet session`, see `gizlet_session::handoff`) starts it with
//! `--open PAGE` (a page for the profile's launcher, which gets the screen back
//! when it is left) and `--stay-home`.
//!
//! Environment:
//! - `GIZLET_WINDOW=WIDTHxHEIGHT`: the window size on desktops (default 1280x720).
//! - `GIZLET_FULLSCREEN=1`: a borderless full-screen window.
//! - `GIZLET_FAKE_DEVICES=1`: simulated battery, backlight, volume, Wi-Fi and ssh;
//!   with `GIZLET_FAKE_CHARGING=1` the battery charges.
//! - `GIZLET_PREFIX`: the data root, with `device/` and `profiles/` (see
//!   `gizlet_base::profiles`); `/data` on Gizlet OS.
//! - `GIZLET_SCRIPT`: scripted input, see `script.rs`.
//! - `GIZLET_FRAME_LOG`: path to write per-frame microsecond timings (CSV) on exit.
//! - `GIZLET_HIDDEN=1`: on a computer, a hidden window that never takes the
//!   focus, for scripted screenshots.
//! - `GIZLET_CUSTOM_BATCH=1`: force the handheld `48×2048` custom `rlgl`
//!   render batch on desktop builds for parity testing.

mod ai_ui;
mod app;
mod compat_test;
mod assets;
mod cast_ui;
mod custom_audio;
mod frame_log;
mod fs_watch;
mod i18n;
mod ime;
mod input;
mod keyboard;
mod lan_ui;
mod printers;
mod qr;
mod remote_ui;
mod script;
mod search_index;
mod storefront;
mod system;
mod theme;
mod ui;
mod welcome;
mod welcome_audio;
mod zones;

use gizlet_base::{clock, paths, settings, version};
use gizlet_packages::apps;
use gizlet_session::handoff::{self, BuiltinArgs, LauncherMode, Target};
use gizlet_session::splash::{self, Splash};
use rayui::ffi::{self, ConfigFlags as F};
use rayui::paint::{Painter, MIN_LONG_SIDE, SHORT_SIDE};
use rayui::platform::{fonts::Fonts, sound};
use rayui::theme::Theme;
use std::ffi::CString;

gizlet_base::same_target!();

/// Without a window system: raylib's DRM platform on the whole panel.
const KMS: bool = cfg!(feature = "gizlet-os");
/// Frames per second while anything moves; controls are polled as often when idle.
const ACTIVE_FPS: i32 = 60;
/// After the boot splash finishes its 260 ms fade-out, Frame 0 fades in smoothly
/// over this long (GPU textures and icons are already uploaded during the splash).
const BOOT_FADE_SECONDS: f64 = 0.12;
/// The focus pulses this long after the last input, then fades out.
const PULSE_FOR_SECONDS: f64 = 3.0;
const PULSE_FADE_SECONDS: f32 = 1.0;
/// A still screen is redrawn this often, for the clock.
const STILL_REDRAW_SECONDS: f64 = 1.0;
/// How much larger than rayui's logical units the Launcher draws every page
/// but the button test: the screen holds this much fewer units, so type and
/// targets read comfortably on the R36S's 640×480 panel.
/// At `1.5`, one logical unit equals one physical pixel on the R36S `640×480` panel.
const ZOOM: f32 = 1.5;
const BGM_GAIN: f32 = 0.143;
const BGM_FADE_SECS: f32 = 0.35;

fn main() {
    // Root never reads configuration from the apps' home (`~/.asoundrc` and the like).
    gizlet_base::users::secure_root_env();
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.first().map(String::as_str) {
        None => {}
        // The desktop shelf starts another copy to supervise the selected app.
        Some("run") if !KMS => std::process::exit(gizlet_cli::main(&args)),
        // Systemd runs `service exec ID` with this program.
        Some("service") => std::process::exit(gizlet_cli::main(&args)),
        // On a computer, Remote Connection runs this program as its service.
        Some("remote") if !KMS => std::process::exit(gizlet_cli::main(&args)),
        Some("--version") => {
            println!("gizlet-launcher {}", version::launcher_release_tag().as_deref().unwrap_or("development"));
            return;
        }
        // Keep the dictionary notices accessible even on OTA-updated cards with an older rootfs.
        Some("--ime-notices") => {
            print!("{}", rayui::ime::BUNDLED_NOTICES);
            return;
        }
        Some("--probe") => {
            probe();
            return;
        }
        Some("--castd") if args.len() == 1 => {
            if let Err(error) = gizlet_cast::daemon::run(paths::prefix()) {
                eprintln!("gizlet-castd: {error}");
                std::process::exit(1);
            }
            return;
        }
        #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
        Some("--system-ui") if args.len() == 1 => {
            if let Err(error) = gizlet_system_ui::service::run(None) {
                eprintln!("system ui: {error}");
                std::process::exit(1);
            }
            return;
        }
        // Older base systems start the system UI service as the volume keys' listener.
        #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
        Some("--volume-keys") if args.len() == 2 => {
            let device = Some(args[1].as_str()).filter(|d| *d != "-");
            if let Err(error) = gizlet_system_ui::service::run(device) {
                eprintln!("system ui: {error}");
                std::process::exit(1);
            }
            return;
        }
        // The session's options, checked below.
        Some("--open" | "--stay-home") => {}
        Some(other) => {
            eprintln!("usage: gizlet-launcher [--probe | --version | --ime-notices]\nunknown option {other}");
            std::process::exit(2);
        }
    }
    let builtin = BuiltinArgs::parse(&args).unwrap_or_else(|error| {
        eprintln!("usage: gizlet-launcher [--open PAGE] [--stay-home]\n{error}");
        std::process::exit(2);
    });
    let release = version::launcher_release_tag();
    println!("Gizlet launcher {}", release.as_deref().unwrap_or("development"));
    if KMS && !has_display() {
        println!("Gizlet launcher: no display (no /dev/dri/card* found)");
        std::process::exit(1);
    }
    // At boot the splash still holds the LCD. Connecting before the pid file
    // appears tells it a Launcher that knows the handoff is starting.
    let boot_splash = if KMS { Splash::connect(std::path::Path::new(splash::SOCKET)) } else { None };
    if KMS {
        // Set before spawning any worker threads so raylib silences noisy FONT/TEXTURE
        // UART logs and defers drmModeSetCrtc until Frame 0 swap (skipping the wasted
        // blank modeset frame on both initial boot and app-exit cold starts).
        std::env::set_var("GIZLET_QUIET_LOGS", "1");
        if std::env::var_os("GIZLET_DEFER_CRTC").as_deref() != Some(std::ffi::OsStr::new("0")) {
            std::env::set_var("GIZLET_DEFER_CRTC", "1");
        }
    }
    // The profile's own launcher gets the screen before the display opens, so the built-in home
    // never flashes; while a system update is on trial, only once it is confirmed healthy; and
    // while a computer's changes to it wait to be made (`gizlet inbox apply`, beside this
    // Launcher at boot), only once they are: while it runs, they would wait for another boot.
    let auto = if KMS { handoff::auto_launcher(&paths::prefix(), &handoff::Paths::system(), builtin.stay_home, builtin.open.is_some()) } else { None };
    // SELECT held as the handheld starts keeps the system home (see `gizlet_session::hold_select`).
    let auto = auto.filter(|id| {
        let held = gizlet_session::hold_select::held();
        if held {
            println!("Gizlet launcher: SELECT is held, so the system home stays instead of {id}");
            handoff::Paths::system().stay_home(true);
        }
        !held
    });
    let on_trial = KMS && std::fs::symlink_metadata("/run/gizlet-ota-trial").is_ok();
    let inbox_holds = auto.as_deref().is_some_and(|id| gizlet_packages::inbox::holds(&paths::prefix(), id));
    let mut boot_splash = boot_splash;
    if let (Some(id), false, false) = (&auto, on_trial, inbox_holds) {
        #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
        gizlet_device::device_levels::restore_all_once(&paths::prefix());
        if let Some(splash) = boot_splash.take() {
            if !splash.finish(splash::FINISH_WAIT) {
                println!("Gizlet launcher: the boot splash did not finish in time");
            }
        }
        match handoff::Paths::system().request(Target::Launcher { id: id.clone(), mode: LauncherMode::Launcher }, None) {
            Ok(()) => {
                println!("Gizlet launcher: handing the screen to the profile's launcher {id}");
                return;
            }
            Err(error) => println!("Gizlet launcher: cannot hand the screen to {id}: {error}"),
        }
    }
    let pid_file = KMS.then(|| std::fs::write(apps::LAUNCHER_PID, format!("{}\n", std::process::id())).is_ok());
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    gizlet_device::device_levels::restore_all_once(&paths::prefix());
    if inbox_holds {
        println!("Gizlet launcher: the profile's launcher waits for the changes a computer left for it");
    }
    run(release, boot_splash, builtin, auto.clone().filter(|_| on_trial), auto.filter(|_| inbox_holds && !on_trial));
    if pid_file == Some(true) {
        let _ = std::fs::remove_file(apps::LAUNCHER_PID);
    }
    println!("Leaving the launcher.");
}

/// rayui gives a portrait window 720 units across. The Launcher's pages are
/// laid out for at least 960, as on its landscape screens, so in a portrait
/// window it draws smaller to keep that width: `zoom` adjusted so rayui's
/// scale is (height / 720).min(width / 960) × `zoom` in every window.
fn landscape_zoom_for(w: f32, h: f32, zoom: f32) -> f32 {
    let (short, long) = (w.min(h), w.max(h));
    let landscape = (h / SHORT_SIDE).min(w / MIN_LONG_SIDE);
    let rayui = (short / SHORT_SIDE).min(long / MIN_LONG_SIDE);
    zoom * landscape / rayui
}

fn landscape_zoom(zoom: f32) -> f32 {
    let (w, h) = unsafe { (ffi::GetScreenWidth().max(1) as f32, ffi::GetScreenHeight().max(1) as f32) };
    landscape_zoom_for(w, h, zoom)
}

fn zoom_for_page(page: app::Page) -> f32 {
    if matches!(
        page,
        app::Page::ButtonTest | app::Page::AppButtonMap | app::Page::DisplayTest | app::Page::UsbGamepad
    ) {
        1.0
    } else {
        ZOOM
    }
}

fn has_display() -> bool {
    !gizlet_device::drm::discover_cards(std::path::Path::new("/dev/dri")).is_empty()
}

/// Prints one line per device, for tests and for looking at a device over ssh.
fn probe() {
    let s = system::probe(paths::prefix());
    let show = |name: &str, v: String| println!("{name}: {v}");
    show("battery", format!("{:?}", s.battery));
    show("brightness", format!("{:?}", s.brightness));
    show("volume", format!("{:?}", s.volume));
    show("wifi", format!("{:?}", s.wifi));
    show("bluetooth", format!("{:?}", s.bluetooth));
    show("ssh", format!("{:?}", s.ssh));
    show("clock", format!("{:?}", s.clock));
    show("power", format!("{:?}", s.power));
    show("hostname", format!("{:?}", s.hostname));
    show("network", format!("{:?}", s.network));
    show("usb", format!("{:?}", s.usb));
    show("model", format!("{:?}", s.info.model));
}

fn window_size() -> (i32, i32) {
    if KMS {
        return (0, 0);
    }
    std::env::var("GIZLET_WINDOW")
        .ok()
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
        })
        .unwrap_or((1280, 720))
}

/// Phosphor icon codepoints used on Home and Settings when Gizlet Sans is active.
const PHOSPHOR_SEED: &str = "\u{e0c2}\u{e0da}\u{e19a}\u{e26e}\u{e272}\u{e288}\u{e29e}\u{e2d8}\u{e2fa}\u{e30c}\u{e3da}\u{e3dc}\u{e416}\u{e44a}\u{e464}\u{e470}\u{e472}\u{e4c2}\u{e4c4}\u{e4ea}\u{e4ec}\u{e4ee}\u{e4f0}\u{e610}\u{e956}\u{ea08}\u{ea5e}\u{eae8}\u{edde}";

/// Every interface string in the current language (including timezone names so
/// scrolling past `Category::Time` never triggers an unseeded 74-char glyph storm
/// or bucket 28 atlas growth), so the first frames need no atlas rebuild.
fn seed(app: &app::App) -> Vec<String> {
    let mut seed: Vec<String> = if app.page() == app::Page::Welcome {
        let mut out = Vec::new();
        for &lang in settings::Language::CONCRETE {
            let m = lang.meta();
            out.extend([
                m.script_glyph,
                m.native_name,
                m.badge,
                m.os_name,
                m.choose_prompt,
                m.welcome_line,
                m.tagline,
                m.confirm_hint,
                m.switch_hint,
                m.skip_hint,
            ].into_iter().map(str::to_string));
            out.extend(i18n::T::ALL.iter().map(|t| t.get(lang).to_string()));
            out.extend(zones::ZONES.iter().map(|z| z.label(lang)));
            let code = lang.app_code();
            out.extend(app.apps.iter().map(|a| a.manifest.name_for(code).to_string()));
        }
        out
    } else {
        let mut out: Vec<String> = i18n::T::ALL.iter().map(|t| t.get(app.lang()).to_string()).collect();
        out.extend(zones::ZONES.iter().map(|z| z.label(app.lang())));
        let lang = app.lang_code();
        out.extend(app.apps.iter().map(|a| a.manifest.name_for(lang).to_string()));
        out
    };
    seed.push("0123456789:%+-·°×←→↑↓•[]()/.|,：一二三四五六日月星期简体中文abcdefABCDEFxXHzdBmVmAWmsIRQ".into());
    seed
}

/// Loads an `rlgl` render batch with `vertexNormal` (location 2) bound on every
/// VAO, matching raylib's own `rlglInit()` workaround for `RLGL.defaultBatch`.
///
/// Upstream raylib resets `defaultShaderLocs[RL_SHADER_LOC_VERTEX_NORMAL]` to
/// `-1` right after creating `RLGL.defaultBatch`; calling `rlLoadRenderBatch`
/// directly while the default shader is active leaves attribute 2 unbound so
/// `rayui`'s analytical SDF shader reads `(0, 0, 0)` and discards every shape.
unsafe fn load_render_batch(num_buffers: i32, buffer_elements: i32) -> ffi::rlRenderBatch {
    let locs = ffi::rlGetShaderLocsDefault();
    let saved = if !locs.is_null() {
        let slot = locs.add(ffi::rlShaderLocationIndex::RL_SHADER_LOC_VERTEX_NORMAL as usize);
        let prev = *slot;
        if prev < 0 {
            *slot = ffi::RL_DEFAULT_SHADER_ATTRIB_LOCATION_NORMAL as i32;
        }
        Some((slot, prev))
    } else {
        None
    };
    let batch = ffi::rlLoadRenderBatch(num_buffers, buffer_elements);
    if let Some((slot, prev)) = saved {
        *slot = prev;
    }
    batch
}

/// Pure-CPU startup work prepared in parallel while `InitWindow()` initializes
/// DRM/GBM/EGL/Mesa on the main thread.
struct StartupPrep {
    app: app::App,
    restored_scroll: Option<ui::ReturnScroll>,
    seed_strings: Vec<String>,
    prepared_shapes: rayui::paint::PreparedShapeAtlas,
    prepared_fonts: Vec<rayui::platform::fonts::PreparedAtlas>,
    predecoded_icons: Vec<ui::PredecodedIcon>,
}

fn prepare_startup_cpu(
    release: Option<String>,
    builtin: BuiltinArgs,
    after_inbox: Option<String>,
    kms_mode_size: Option<(u32, u32)>,
) -> StartupPrep {
    let mut app = app::App::new(release);
    let mut restored_scroll = None;
    if KMS {
        if let Some(reason) = handoff::Paths::system().take_desktop_notice() {
            use handoff::DesktopNotice as N;
            use i18n::T;
            let message = match reason {
                N::Unavailable => T::DesktopUnavailable,
                N::Busy => T::DesktopBusy,
                N::Limits => T::DesktopLimits,
                N::LowMemory => T::DesktopLowMemory,
                N::Pressure => T::DesktopPressure,
                N::Critical => T::DesktopCritical,
                N::Forced => T::DesktopForced,
                N::Cleanup => T::DesktopCleanup,
                N::Failed => T::DesktopFailed,
                N::Closed => T::DesktopClosed,
            };
            app.toast(message.get(app.lang()));
        }
        if builtin.open.is_none() {
            let saved = std::fs::read(apps::LAUNCH_RETURN);
            let _ = std::fs::remove_file(apps::LAUNCH_RETURN);
            if let Some(saved) = saved.ok().and_then(|data| serde_json::from_slice::<ReturnState>(&data).ok()) {
                if let Some(id) = saved.page.launched.as_deref() {
                    if let Err(error) = gizlet_diagnostics::compatibility::mark_handoff_return(&paths::prefix(), id) {
                        eprintln!("gizlet compatibility test: handoff return record failed: {error}");
                    }
                }
                if app.restore_page(saved.page) {
                    restored_scroll = Some(saved.scroll);
                }
            }
        }
    }
    // A page the profile's launcher asked for, which hands the screen back to it once left.
    if let Some(page) = &builtin.open {
        let return_to = if KMS { handoff::Paths::system().read_state().return_to } else { None };
        app.open_for_launcher(page, return_to);
    }
    if let Some(id) = after_inbox {
        app.await_launcher(id);
    }
    app.prewarm();

    let seed_strings = seed(&app);
    let prepared_shapes = rayui::paint::prepare_shape_atlas_cpu();

    let mut prepared_fonts = Vec::new();
    if let Some((pw, ph)) = kms_mode_size {
        use rayui::platform::fonts::{bucket_px, Weight};
        let eff_zoom = landscape_zoom_for(pw as f32, ph as f32, zoom_for_page(app.page()));
        let (scale, _, _) = rayui::paint::zoomed_logical_size(pw as f32, ph as f32, eff_zoom);
        let font_cache_dir = paths::prefix().join("device/cache/launcher/fonts-v1");
        let mut tmp_fonts = Fonts::new(seed_strings.iter().map(String::as_str));
        if tmp_fonts.has_phosphor() {
            tmp_fonts.ensure(PHOSPHOR_SEED);
            tmp_fonts.ensure(&ui::glyphs::phosphor_seed());
        }
        tmp_fonts.sync_body_bucket_for_scale(scale, 1.0);
        let mut seen = Vec::new();
        for size in [ui::glyphs::SMALL, ui::glyphs::CAPTION] {
            let px = bucket_px((size * scale).round().max(1.0) as u32);
            for weight in [Weight::Regular, Weight::Bold] {
                if !seen.contains(&(weight, px)) {
                    seen.push((weight, px));
                    prepared_fonts.push(tmp_fonts.load_or_prepare_bucket_cpu(&font_cache_dir, weight, px, &[]));
                }
            }
        }
    }

    let icon_refs: Vec<(std::path::PathBuf, Option<apps::FileId>)> = match app.page() {
        app::Page::Kids => app
            .kids_apps()
            .into_iter()
            .filter_map(|p| p.icon_ref().map(|(path, stamp)| (path.to_path_buf(), stamp)))
            .collect(),
        app::Page::Library => app
            .apps
            .iter()
            .filter_map(|p| p.icon_ref().map(|(path, stamp)| (path.to_path_buf(), stamp)))
            .collect(),
        _ => app
            .home_shelf_items()
            .into_iter()
            .filter_map(|item| match item {
                app::HomeItem::Installed(p) => p.icon_ref().map(|(path, stamp)| (path.to_path_buf(), stamp)),
                _ => None,
            })
            .collect(),
    };
    let art_cache_dir = paths::prefix().join("device/cache/launcher/art-v1");
    let predecoded_icons = ui::predecode_local_icons(&icon_refs, Some(&art_cache_dir));

    StartupPrep {
        app,
        restored_scroll,
        seed_strings,
        prepared_shapes,
        prepared_fonts,
        predecoded_icons,
    }
}

/// `builtin`: what the session asked for. `after_confirm`: the profile's launcher, which gets the
/// screen once the system update on trial is confirmed. `after_inbox`: the profile's launcher,
/// which gets it once a computer's changes to it are made. Either way, once the person is home.
fn run(release: Option<String>, boot_splash: Option<Splash>, builtin: BuiltinArgs, mut after_confirm: Option<String>, after_inbox: Option<String>) {
    let mut frame_log = frame_log::FrameLog::from_env();
    // Set raylib's trace log level before spawning the CPU startup worker so
    // off-thread stb_image / font rasterization never races on logTypeLevel.
    let log_level = if KMS { ffi::TraceLogLevel::LOG_INFO } else { ffi::TraceLogLevel::LOG_ERROR };
    unsafe { ffi::SetTraceLogLevel(log_level as i32) };

    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    let kms_mode_size = gizlet_device::drm::active_crtc_mode_size(std::path::Path::new("/dev/dri"));
    #[cfg(not(all(target_os = "linux", feature = "gizlet-os")))]
    let kms_mode_size: Option<(u32, u32)> = None;

    // Run CPU startup (library scan, return-page restore, SDF ShapeAtlas, `.r8`
    // font bucket loads, and visible icon decodes) in parallel with `InitWindow()`
    // (DRM/GBM/EGL/Mesa init on the main thread).
    let prep_builtin = builtin.clone();
    let prep_handle = std::thread::Builder::new()
        .name("startup-prep".into())
        .spawn(move || prepare_startup_cpu(release, prep_builtin, after_inbox, kms_mode_size))
        .expect("spawn startup-prep thread");

    let (w, h) = window_size();
    let mut flags = F::FLAG_VSYNC_HINT as u32;
    if !KMS {
        flags |= F::FLAG_MSAA_4X_HINT as u32 | F::FLAG_WINDOW_RESIZABLE as u32 | F::FLAG_WINDOW_HIGHDPI as u32;
    }
    // Scripted screenshots on a computer someone is using: no window on
    // screen, and on macOS never the active app.
    if !KMS && std::env::var_os("GIZLET_HIDDEN").is_some_and(|v| v == "1") {
        flags |= F::FLAG_WINDOW_HIDDEN as u32;
        #[cfg(target_os = "macos")]
        unsafe {
            extern "C" {
                fn glfwInitHint(hint: std::ffi::c_int, value: std::ffi::c_int);
            }
            // GLFW_COCOA_MENUBAR off: GLFW leaves the activation policy alone.
            glfwInitHint(0x0005_1002, 0);
        }
    }
    let mut g31_confirmed = !KMS
        || gizlet_device::gpu_driver::detect_active() != gizlet_device::gpu_driver::GpuDriver::G31
        || gizlet_device::gpu_driver::is_regular_file(std::path::Path::new(
            gizlet_device::gpu_driver::GPU_DRIVER_HEALTHY_PATH,
        ));
    let g31_kmsg_seq = if !g31_confirmed {
        gizlet_device::gpu_driver::kmsg_latest_seq()
    } else {
        None
    };
    let mut ota_confirmed = false;
    unsafe {
        // On the card raylib's DISPLAY/DRM/EGL/ERROR logs go to the boot logs
        // (routine FONT/TEXTURE chatter is filtered by GIZLET_QUIET_LOGS=1); on
        // a computer only errors, as fonts warn about glyph sizes.
        ffi::SetConfigFlags(flags);
        ffi::InitWindow(w, h, c"Gizlet".as_ptr());
        if !ffi::IsWindowReady() {
            println!("Gizlet launcher: the display could not be opened");
            std::process::exit(1);
        }
        ffi::SetExitKey(0);
        ffi::SetTargetFPS(ACTIVE_FPS);
        if !KMS {
            ffi::SetWindowMinSize(480, 360);
            if std::env::var("GIZLET_FULLSCREEN").is_ok_and(|v| v == "1") {
                ffi::ToggleBorderlessWindowed();
            }
        }
    }
    // Multi-buffer render batch prevents Panfrost mid-frame VBO sync stalls
    // whenever shader, FBO, or scissor switches flush a batch mid-frame.
    // Temporarily expose RL_SHADER_LOC_VERTEX_NORMAL on the default shader
    // (mirroring raylib's own rlglInit() setup) so custom VAOs bind attribute
    // location 2 (`vertexNormal`) even on unpatched raylib builds.
    let use_custom_batch = KMS || std::env::var("GIZLET_CUSTOM_BATCH").is_ok_and(|v| v == "1");
    let mut device_batch = use_custom_batch.then(|| Box::new(unsafe { load_render_batch(48, 2048) }));
    if let Some(batch) = &mut device_batch {
        unsafe { ffi::rlSetRenderBatchActive(batch.as_mut()) };
    }
    if let Some(log) = frame_log.as_mut() {
        log.mark_init_win();
    }

    let prep = prep_handle.join().expect("startup-prep panicked");
    let mut app = prep.app;
    let mut ui = ui::Ui::default();
    if let Some(scroll) = prep.restored_scroll {
        ui.restore_scroll(&app, scroll);
    }
    if let Some(log) = frame_log.as_mut() {
        log.mark_app_new();
    }

    let mut fonts = Fonts::new(prep.seed_strings.iter().map(String::as_str));
    fonts.set_cache_dir(paths::prefix().join("device/cache/launcher/fonts-v1"));
    if fonts.has_phosphor() {
        fonts.ensure(PHOSPHOR_SEED);
        fonts.ensure(&ui::glyphs::phosphor_seed());
    }
    for prepared in prep.prepared_fonts {
        fonts.install_prepared(prepared);
    }
    let mut painter = Painter::with_shape_atlas(
        fonts,
        Theme::with_colors(theme::colors(app.settings.theme, app.kids)),
        prep.prepared_shapes,
    );
    ui.install_predecoded_icons(prep.predecoded_icons, 0.0);
    if let Some(log) = frame_log.as_mut() {
        log.mark_fonts();
    }
    let mut boot_splash = boot_splash;
    let splash_finishing = boot_splash.as_mut().is_some_and(Splash::begin_finish);
    let zoom = zoom_for_page(app.page());
    painter.zoom = landscape_zoom(zoom);
    painter.resize();
    if boot_splash.is_some() {
        // Overlap GPU icon/FBO prewarm + input/audio init with gizlet-splash's
        // 260 ms Beat 3 fade-to-black (CRTC stays deferred until Frame 0).
        ui.prewarm_for_boot(&mut painter, &mut app);
    } else {
        ui.prewarm_startup(&mut painter);
    }
    let mut controls = input::Controls::default();
    app.sync_resolved_swap_ab(controls.swap_ab_hints(app.settings.swap_ab));
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    let volume_feedback = gizlet_device::volume_keys::feedback_socket().ok();
    // Discover custom BGM/SFX off the UI thread so boot never stalls scanning
    // `/media/tf1/shared/launcher/` or reading up to 11 MiB of custom SFX bytes.
    let (custom_audio_tx, custom_audio_rx) = std::sync::mpsc::channel();
    let audio_prefix = paths::prefix();
    let _ = std::thread::Builder::new().name("custom-audio".into()).spawn(move || {
        let _ = custom_audio_tx.send(crate::custom_audio::CustomAudio::discover_for_prefix(&audio_prefix));
    });
    let mut custom_audio_rx = Some(custom_audio_rx);
    let mut custom_audio = crate::custom_audio::CustomAudio::default();
    let mut player = sound::Player::default();
    let mut sfx_applied = true;
    let mut bgm_playing = false;
    let mut bgm_fade: f32 = 0.0;
    let mut bgm_last_gain: f32 = -1.0;
    let mut speech = Speech::default();
    let mut welcome_audio = welcome_audio::WelcomeAudio::default();
    let mut audio_reset_rx: Option<std::sync::mpsc::Receiver<()>> = None;
    if let Some(boot_splash) = boot_splash {
        if splash_finishing && !boot_splash.wait_finish(splash::FINISH_WAIT) {
            println!("Gizlet launcher: the boot splash did not finish in time");
        }
    }
    if let Some(log) = frame_log.as_mut() {
        log.mark_splash_wait();
    }
    // After an update selects this Launcher, boot may have run an older CLI
    // that did not start the AI gateway or Remote Connection.
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    std::thread::spawn(|| {
        if let Err(error) = gizlet_packages::storage_v2::sync_tf1_apps_readme_for_prefix(&paths::prefix()) {
            eprintln!("Gizlet launcher: cannot sync apps/README.md: {error}");
        }
        if let Err(error) = gizlet_packages::storage_v2::ensure_tf1_roms_dir_once_for_prefix(&paths::prefix()) {
            eprintln!("Gizlet launcher: cannot seed TF1 roms/: {error}");
        }
        if let Err(error) = crate::custom_audio::sync_launcher_readme_for_prefix(&paths::prefix()) {
            eprintln!("Gizlet launcher: cannot sync shared/launcher/README.md: {error}");
        }
        if let Err(error) = gizlet_ai::ensure_running(&paths::prefix()) {
            eprintln!("Gizlet launcher: cannot start the AI gateway: {error}");
        }
        if let Err(error) = gizlet_remote::ensure_running(&paths::prefix()) {
            eprintln!("Gizlet launcher: cannot start Remote Connection: {error}");
        }
        if gizlet_device::bluetooth::has_adapter() {
            if let Err(error) = gizlet_controllers::bt_remote::ensure_running(&paths::prefix()) {
                eprintln!("Gizlet launcher: cannot start Bluetooth remote service: {error}");
            }
        }
    });
    let mut script = script::Script::from_env();
    let mut compatibility = compat_test::Runner::load(paths::prefix());
    compatibility.recover_with_app(&mut app);
    app.set_scripted(script.running());
    // Smooth 120 ms fade-in from black on KMS (both after boot splash and after
    // fast sub-second app-exit cold starts), bypassed during scripted/compat runs.
    let mut boot_fade = KMS && !compatibility.active() && !script.running();
    let mut boot_fade_started = None;
    let mut drawn_frames: u64 = 0;
    let mut last_lang = app.lang();
    let mut frame: u64 = 0;
    let mut last = unsafe { ffi::GetTime() };
    let mut last_boot = gizlet_base::network::BootInstant::now();
    let mut last_suspend_epoch = gizlet_base::network::suspend_epoch();
    let mut last_present: Option<std::time::Instant> = None;
    let mut compatibility_was_active = false;
    let mut active_at = 0.0;
    let mut drawn: Option<(f64, u64, Option<i64>, (u32, u32))> = None;
    let mut settling = false;
    // Whether the last iteration skipped drawing because the screen stood still.
    let mut idle = false;
    let mut home_released = !KMS;
    let mut launched_from_ui = false;
    let mut ota_confirm_rx: Option<std::sync::mpsc::Receiver<bool>> = None;
    let mut was_in_button_test = app.page() == app::Page::ButtonTest;
    if was_in_button_test {
        app.button_test.enter(controls.capabilities());
    }
    let mut hid_gamepad: Option<gizlet_usb_link::usb_gamepad::HidWriter> = None;
    let mut was_usb_cable_connected = app.active_usb_gamepad_cable_connected();

    while !app.can_leave() || !unsafe { ffi::WindowShouldClose() } {
        if let Some(rx) = &ota_confirm_rx {
            match rx.try_recv() {
                Ok(true) => {
                    ota_confirm_rx = None;
                    app.refresh_installed_ota();
                    // The update is healthy: now the profile's launcher may have the screen,
                    // once a computer's changes to it are made too.
                    if let Some(id) = after_confirm.take() {
                        app.await_launcher(id);
                    }
                }
                Ok(false) => {
                    app.flush_writes();
                    std::process::exit(1);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => ota_confirm_rx = None,
            }
        }
        let mut timer = (frame_log.is_some() || compatibility.active()).then(frame_log::FrameTimer::start);
        // Measured here rather than by raylib, which counts drawn frames only.
        let now = unsafe { ffi::GetTime() };
        let raw_dt = (now - last).max(0.0);
        let dt = (raw_dt as f32).min(0.1);
        last = now;
        let now_boot = gizlet_base::network::BootInstant::now();
        let cur_suspend_epoch = gizlet_base::network::suspend_epoch();
        if cur_suspend_epoch != last_suspend_epoch {
            let slept_secs = (now_boot.saturating_duration_since(last_boot).as_secs_f64() - raw_dt).max(0.0);
            last_suspend_epoch = cur_suspend_epoch;
            app.on_suspend_resume(slept_secs);
        }
        last_boot = now_boot;
        // Button, button-map, display, and USB gamepad screens render without logical UI zoom.
        let zoom = if matches!(
            app.page(),
            app::Page::ButtonTest | app::Page::AppButtonMap | app::Page::DisplayTest | app::Page::UsbGamepad
        ) {
            1.0
        } else {
            ZOOM
        };
        painter.zoom = landscape_zoom(zoom);
        painter.resize();
        // When `gizlet-inputd` is active on Gizlet OS, it already applies Profile
        // default remapping at the virtual gamepad layer; skip local `swap_ab` to
        // avoid swapping A/B a second time.
        let local_swap_ab = if gizlet_controllers::inputd::is_active() {
            false
        } else {
            app.settings.swap_ab
        };
        let (mut input, mut pad) = controls.read(dt, app.time, local_swap_ab);
        home_released |= !pad.down(input::Button::Home);
        if !home_released {
            input.pressed.retain(|action| *action != input::Action::Home);
        }
        if let Some(t) = timer.as_mut() {
            t.mark_input();
        }
        let mut gamepads_changed = false;
        if frame % 30 == 0 {
            let gamepads = controls.gamepads();
            if gamepads != app.gamepads {
                app.gamepads = gamepads;
                app.revision += 1;
                gamepads_changed = true;
            }
            // On Linux, `FsWatcher` uses inotify with zero idle wakeups; on non-Linux,
            // trigger a check on the single resident watcher thread (0 thread spawns).
            #[cfg(not(target_os = "linux"))]
            app.refresh_apps_async();
            // `gizlet start` asks over ssh: the start script runs the app next.
            if KMS && app.can_leave() && app.page() != app::Page::Welcome && std::path::Path::new(apps::LAUNCH_REQUEST).exists() {
                break;
            }
        }
        let current_frame = frame;
        frame += 1;
        if current_frame % 6 == 0 {
            app.poll_usb_gamepad_request();
        }
        if let Some(t) = timer.as_mut() {
            t.mark_refresh();
        }

        let mut shot = None;
        match script.step(&mut input, &mut pad) {
            Some(script::Step::Quit) if app.can_leave() => break,
            Some(script::Step::Quit) => {}
            Some(script::Step::Shot(path)) => shot = Some(path),
            None => {}
        }
        compatibility.before_frame(&mut input, &mut pad, &mut app, dt);
        let compatibility_active = compatibility.active();
        if compatibility_active && !compatibility_was_active {
            last_present = None;
        }
        compatibility_was_active = compatibility_active;
        if timer.is_none() && compatibility_active {
            timer = Some(frame_log::FrameTimer::start());
        }
        let was_launching = app.is_launching();
        let keep = app.update(&input, dt);
        if !keep {
            launched_from_ui = was_launching;
            compatibility.after_frame(&mut app);
            break;
        }
        let in_button_test = app.page() == app::Page::ButtonTest;
        if in_button_test && !was_in_button_test {
            app.button_test.enter(controls.capabilities());
        } else if !in_button_test && was_in_button_test {
            controls.stop_rumble();
            controls.clear_leds();
            app.button_test.leave();
            app.restore_rgb_leds();
        }
        if in_button_test {
            if current_frame.is_multiple_of(30) || gamepads_changed {
                app.button_test.set_capabilities(controls.capabilities());
            }
            let l2_pull = pad.axes[4].max(if pad.down(input::Button::L2) { 1.0 } else { 0.0 }).clamp(0.0, 1.0);
            let r2_pull = pad.axes[5].max(if pad.down(input::Button::R2) { 1.0 } else { 0.0 }).clamp(0.0, 1.0);
            let cmd = app.step_button_test_feedback(l2_pull, r2_pull, input.held(input::Action::A), dt);
            cmd.apply(&mut controls);
        }
        was_in_button_test = in_button_test;

        if app.page() == app::Page::AppButtonMap {
            app.step_app_button_map(&pad);
        } else if app.app_button_map.is_animating() {
            app.app_button_map.leave();
        }

        let in_usb_gamepad = app.page() == app::Page::UsbGamepad;
        if in_usb_gamepad {
            if hid_gamepad.is_none() {
                match gizlet_usb_link::usb_gamepad::HidWriter::open() {
                    Ok(writer) => hid_gamepad = Some(writer),
                    Err(err) => {
                        eprintln!("Gizlet launcher: failed to open USB HID gamepad: {err}");
                        #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
                        app.exit_usb_gamepad();
                    }
                }
            }
            if let Some(writer) = hid_gamepad.as_mut() {
                let cable_connected = app.active_usb_gamepad_cable_connected();
                if cable_connected && !was_usb_cable_connected {
                    writer.invalidate_cache();
                }
                was_usb_cable_connected = cable_connected;
                let report = usb_gamepad_report(&pad, app.swap_ab_hints);
                if writer.send(&report) == gizlet_usb_link::usb_gamepad::WriteOutcome::Disconnected
                    && !gizlet_usb_link::usb_gamepad::hid_available()
                {
                    hid_gamepad = None;
                    app.exit_usb_gamepad();
                }
            }
        } else if hid_gamepad.is_some() {
            hid_gamepad = None;
            was_usb_cable_connected = app.active_usb_gamepad_cable_connected();
        } else {
            was_usb_cable_connected = app.active_usb_gamepad_cable_connected();
        }

        if let Some(rx) = &custom_audio_rx {
            match rx.try_recv() {
                Ok(discovered) => {
                    let has_custom_bgm = !discovered.bgm_tracks().is_empty();
                    custom_audio = discovered;
                    custom_audio_rx = None;
                    sfx_applied = false;
                    if bgm_playing && has_custom_bgm {
                        player.stop_music();
                        bgm_playing = false;
                        bgm_last_gain = -1.0;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => custom_audio_rx = None,
            }
        }
        if app.page() == app::Page::AudioTest {
            if bgm_playing {
                player.stop_music();
                bgm_playing = false;
                bgm_fade = 0.0;
                bgm_last_gain = -1.0;
            }
            speech.stop();
            welcome_audio.stop();
        }
        // Poll before any device hand-off. Keep pending requests in App while the old
        // player closes, so the launcher can keep drawing and processing input.
        let audio_ready = audio_reset_complete(&mut audio_reset_rx);
        if audio_ready && app.sync_audio_diag(&mut player) == Some(true) {
            sfx_applied = false;
        }
        app.sync_resolved_swap_ab(controls.swap_ab_hints(app.settings.swap_ab));
        #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
        if let Some(step) = volume_feedback.as_ref().and_then(gizlet_device::volume_keys::latest_step) {
            app.hardware_volume(step);
        }
        if app.take_welcome_rumble() {
            controls.rumble(0.28, 0.45, 70);
        }
        let can_play = audio_ready && !app.audio_diag_player_paused();
        let welcome_cues = if can_play || app.page() != app::Page::Welcome {
            app.take_welcome_cues()
        } else {
            Vec::new()
        };
        if app.page() == app::Page::Welcome && app.settings.ui_sounds && !welcome_cues.is_empty() {
            if bgm_playing {
                player.stop_music();
                bgm_playing = false;
                bgm_fade = 0.0;
                bgm_last_gain = -1.0;
            }
            speech.stop();
            let gain = app.sound_gain();
            for cue in welcome_cues {
                if welcome_audio.play(&mut player, cue, gain) {
                    sfx_applied = false;
                }
            }
        }
        if app.page() != app::Page::Welcome && welcome_audio.active() {
            welcome_audio.stop();
        }
        welcome_audio.tick();
        let sounds = app.take_sounds();
        if can_play && app.page() != app::Page::AudioTest {
            if let Some(clip) = app.take_clip() {
                if bgm_playing {
                    player.stop_music();
                    bgm_playing = false;
                    bgm_fade = 0.0;
                    bgm_last_gain = -1.0;
                }
                welcome_audio.stop();
                speech.play(&mut player, clip);
                sfx_applied = false;
            }
        }
        if speech.tick() == Some(false) {
            app.speaker_busy();
        }
        let bgm_blocked = !app.settings.bgm_on
            || app.snapshot.is_none()
            || app.is_muted()
            || app.sound_gain() <= 0.001
            || app.now_playing_is_playing()
            || matches!(app.page(), app::Page::AudioTest | app::Page::Welcome | app::Page::UsbGamepad)
            || speech.active()
            || welcome_audio.active()
            || app.audio_diag_player_paused()
            || app.is_launching()
            || app.desktop_child_running()
            || !audio_ready
            || script.running();
        let mut bgm_fading = false;
        // While speech, welcome audio, diagnostics, or an async player reset holds
        // the audio device, skip interface sounds so the background audio worker does
        // not touch raylib's audio state.
        if can_play && !speech.active() && !welcome_audio.active() {
            if KMS && app.take_audio_reset() {
                let old = std::mem::take(&mut player);
                let (tx, rx) = std::sync::mpsc::channel();
                audio_reset_rx = Some(rx);
                let _ = std::thread::Builder::new()
                    .name("audio-reset".into())
                    .spawn(move || {
                        drop(old);
                        let _ = tx.send(());
                    });
                sfx_applied = false;
                bgm_playing = false;
                bgm_fade = 0.0;
                bgm_last_gain = -1.0;
            } else {
                if !sfx_applied {
                    custom_audio.apply_sfx(&mut player);
                    sfx_applied = true;
                }
                for (sfx, pan) in sounds {
                    player.play_at(sfx, app.sound_gain(), pan, app.time);
                }
                let target = if bgm_blocked { 0.0 } else { 1.0 };
                let step = dt / BGM_FADE_SECS;
                let prev_fade = bgm_fade;
                if bgm_fade < target {
                    bgm_fade = (bgm_fade + step).min(target);
                } else if bgm_fade > target {
                    bgm_fade = (bgm_fade - step).max(target);
                }
                bgm_fading = (bgm_fade - prev_fade).abs() > 0.0001;
                if bgm_fade > 0.001 {
                    let gain = (BGM_GAIN * app.sound_gain() * bgm_fade).clamp(0.0, 0.25);
                    if !bgm_playing {
                        player.play_music_playlist(
                            custom_audio.bgm_tracks(),
                            Some(sound::MusicTrack::memory(".mp3", assets::BGM_TECH_PULSE)),
                            gain,
                            app.time,
                        );
                        bgm_playing = true;
                        bgm_last_gain = gain;
                    } else if (gain - bgm_last_gain).abs() > 0.002 {
                        player.set_music_volume(gain);
                        bgm_last_gain = gain;
                    }
                } else if bgm_playing {
                    player.stop_music();
                    bgm_playing = false;
                    bgm_last_gain = -1.0;
                }
                player.tick(app.time);
            }
        } else if bgm_playing {
            player.stop_music();
            bgm_playing = false;
            bgm_fade = 0.0;
            bgm_last_gain = -1.0;
        }
        if let Some(t) = timer.as_mut() {
            t.mark_update();
        }
        let zoom = if matches!(app.page(), app::Page::ButtonTest | app::Page::AppButtonMap | app::Page::DisplayTest | app::Page::UsbGamepad) {
            1.0
        } else {
            ZOOM
        };
        painter.zoom = landscape_zoom(zoom);
        painter.resize();
        if app.lang() != last_lang {
            last_lang = app.lang();
            if app.page() != app::Page::Welcome {
                painter.fonts.reset_seed(seed(&app).iter().map(String::as_str));
                if painter.fonts.has_phosphor() {
                    painter.fonts.ensure(PHOSPHOR_SEED);
                    painter.fonts.ensure(&ui::glyphs::phosphor_seed());
                }
            }
        }
        // Every frame is drawn while the user acts and transitions run. Then
        // the focus pulse settles and the screen stands still: it is drawn
        // again only for a device report, a resize, the 2 Hz keyboard caret,
        // or the clock, and controls are polled in between without touching the GPU.
        let ui_busy = ui.has_pending() || painter.fonts.has_pending();
        if !input.pressed.is_empty() || !input.held.is_empty() || !input.text.is_empty() || app.animating() || script.running() || boot_fade || ui_busy {
            active_at = app.time;
        }
        // The periodic device snapshot waits while the controls are used or the screen eases.
        // Resting on the First-Boot Setup Wizard keeps aurora animating but must not defer Wi-Fi/USB snapshots.
        if !input.pressed.is_empty()
            || !input.held.is_empty()
            || !input.text.is_empty()
            || (app.animating() && !app.welcome_in_setup())
            || (settling && !app.welcome_in_setup())
        {
            system::note_ui_busy();
        }
        let quiet = (app.time - active_at - PULSE_FOR_SECONDS) as f32;
        painter.pulse = 1.0 - (quiet / PULSE_FADE_SECONDS).clamp(0.0, 1.0);
        let caret_phase = app.keyboard.is_some().then(|| (app.time * 2.0) as i64);
        let still = painter.pulse == 0.0
            && !settling
            && !bgm_fading
            && shot.is_none()
            && !ui_busy
            && g31_confirmed
            && !compatibility.active()
            && !unsafe { ffi::IsWindowResized() };
        let wall_hm = {
            let c = clock::now();
            (c.hour, c.minute)
        };
        if let Some((at, revision, drawn_caret, drawn_hm)) = drawn {
            if still
                && revision == app.revision
                && caret_phase == drawn_caret
                && wall_hm == drawn_hm
                && app.time - at < STILL_REDRAW_SECONDS
            {
                unsafe { ffi::PollInputEvents() };
                std::thread::sleep(std::time::Duration::from_secs_f64(1.0 / ACTIVE_FPS as f64));
                idle = true;
                continue;
            }
        }
        // Easing advances by the time since the last drawn frame. On a still
        // screen nothing eases, and that time may be a second: the first frame
        // after it (the press that wakes the screen) advances by one frame, or
        // springs would jump half a card at once.
        let first_draw = drawn.is_none();
        let draw_dt = if std::mem::take(&mut idle) {
            dt.min(1.0 / 30.0)
        } else {
            drawn.map_or(dt, |(at, _, _, _)| ((app.time - at) as f32).min(0.1))
        };
        drawn = Some((app.time, app.revision, caret_phase, wall_hm));

        if let Some(t) = timer.as_mut() {
            t.set_page(app.page().name());
        }
        painter.time = app.time;
        ui.prepare_frame(&mut painter, &mut app, draw_dt, timer.as_mut());
        unsafe {
            ffi::BeginDrawing();
            ffi::ClearBackground(painter.theme.colors.background_bottom);
        }
        settling = painter.draw_pass(|p| ui.draw(p, &app, &pad, draw_dt));
        if boot_fade {
            let started = *boot_fade_started.get_or_insert(now);
            let left = 1.0 - ((now - started) / BOOT_FADE_SECONDS).clamp(0.0, 1.0);
            let alpha = (left * left * left * 255.0).round() as u8;
            if alpha > 0 {
                let black = ffi::Color { r: 0, g: 0, b: 0, a: alpha };
                unsafe { ffi::DrawRectangle(0, 0, ffi::GetScreenWidth(), ffi::GetScreenHeight(), black) };
            } else {
                boot_fade = false;
            }
        }
        if let Some(t) = timer.as_mut() {
            t.mark_draw();
        }
        let g31_probe_visible = if KMS && !g31_confirmed && !boot_fade {
            unsafe {
                ffi::rlDrawRenderBatchActive();
                let mut image = ffi::LoadImageFromScreen();
                let rgba = ffi::PixelFormat::PIXELFORMAT_UNCOMPRESSED_R8G8B8A8 as i32;
                if ffi::IsImageValid(image) && image.format != rgba {
                    ffi::ImageFormat(&mut image, rgba);
                }
                let ok = if ffi::IsImageValid(image)
                    && image.format == rgba
                    && image.width > 0
                    && image.height > 0
                    && !image.data.is_null()
                {
                    let len = (image.width as usize)
                        .saturating_mul(image.height as usize)
                        .saturating_mul(4);
                    let bytes = std::slice::from_raw_parts(image.data as *const u8, len);
                    gizlet_device::gpu_driver::frame_has_visible_pixels(bytes)
                } else {
                    false
                };
                ffi::UnloadImage(image);
                Some(ok)
            }
        } else {
            None
        };
        unsafe { ffi::EndDrawing() };
        let presented_at = std::time::Instant::now();
        let present_dt_us = last_present
            .replace(presented_at)
            .map_or(0, |previous| presented_at.duration_since(previous).as_micros().min(u64::MAX as u128) as u64);
        app.notice_presented(ui.notice_visible && !boot_fade);
        if let Some(t) = timer.as_mut() {
            t.mark_swap();
        }
        painter.end_targets();
        if let Some(t) = timer.as_mut() {
            t.mark_end_targets();
        }
        if first_draw {
            if let Some(log) = frame_log.as_mut() {
                log.mark_first_frame();
            }
        }
        drawn_frames += 1;
        if drawn_frames == 2 {
            ui.prewarm_backdrop_deferred(&mut painter);
        }
        if let Some(t) = timer {
            let sample = t.finish(current_frame, present_dt_us);
            compatibility.observe_frame(sample);
            if let Some(log) = frame_log.as_mut() {
                log.push(sample);
            }
            compatibility.after_frame(&mut app);
        }
        if let Some(visible) = g31_probe_visible {
            let faulted = gizlet_device::gpu_driver::has_panfrost_fault_after_seq(g31_kmsg_seq);
            if !visible || faulted {
                eprintln!(
                    "Gizlet launcher: G31 initial frame health check failed (visible={visible}, panfrost_fault={faulted}); exiting for Mesa fallback"
                );
                app.flush_writes();
                std::process::exit(1);
            }
            if let Err(err) = gizlet_device::gpu_driver::mark_healthy(std::path::Path::new(
                gizlet_device::gpu_driver::GPU_DRIVER_HEALTHY_PATH,
            )) {
                eprintln!("Gizlet launcher: failed to mark G31 healthy: {err}");
            }
            g31_confirmed = true;
        }
        if KMS && !ota_confirmed && g31_confirmed {
            ota_confirmed = true;
            if std::fs::symlink_metadata("/run/gizlet-ota-trial").is_ok() {
                let (tx, rx) = std::sync::mpsc::channel();
                let confirm = move || {
                    let mut cmd = std::process::Command::new("/usr/lib/gizlet/gizlet-ota-boot");
                    cmd.arg("confirm");
                    let confirmed = gizlet_base::process::isolate_child(&mut cmd)
                        .status()
                        .is_ok_and(|status| status.success());
                    if confirmed {
                        // The system update is installed: desktop Launchers read what runs now.
                        gizlet_packages::inbox::describe_device(&paths::prefix());
                    }
                    confirmed
                };
                match std::thread::Builder::new().name("ota-confirm".into()).spawn(move || {
                    let _ = tx.send(confirm());
                }) {
                    Ok(_) => ota_confirm_rx = Some(rx),
                    Err(_) if !confirm() => {
                        app.flush_writes();
                        std::process::exit(1);
                    }
                    Err(_) => {}
                }
            }
            app.load_update_status();
        }

        if let Some(path) = shot {
            if let Ok(c) = CString::new(path) {
                unsafe {
                    let image = ffi::LoadImageFromScreen();
                    ffi::ExportImage(image, c.as_ptr());
                    ffi::UnloadImage(image);
                }
            }
        }
    }
    if was_in_button_test || app.page() == app::Page::ButtonTest {
        controls.stop_rumble();
        controls.clear_leds();
        app.button_test.leave();
        app.restore_rgb_leds();
    }
    app.audio_test.close_and_restore();
    let _ = app.diagnostics.close_and_restore();
    if bgm_playing {
        player.stop_music();
    }
    player.set_paused(false);
    if let Some(rx) = ota_confirm_rx {
        if rx.recv() == Ok(false) {
            std::process::exit(1);
        }
    }
    let handoff = app.take_handoff();
    if handoff.is_none() && !std::path::Path::new(apps::LAUNCH_REQUEST).is_file() {
        compatibility.interrupt_and_restore(&mut app, "Launcher 退出或窗口关闭");
    } else {
        compatibility.flush_boot_log();
    }
    app.flush_writes();
    if KMS && builtin.open.is_none() && (handoff.is_some() || std::path::Path::new(apps::LAUNCH_REQUEST).is_file()) {
        let mut page = app.return_page();
        // From Home or from `gizlet start`: if it plays in the background
        // when the Launcher is back, the focus goes to Now Playing.
        page.launched = std::fs::read_to_string(apps::LAUNCH_REQUEST).ok().map(|id| id.trim().to_string()).filter(|id| !id.is_empty());
        let saved = ReturnState { page, scroll: ui.return_scroll() };
        let path = std::path::Path::new(apps::LAUNCH_RETURN);
        let temporary = path.with_extension("new");
        if let Err(error) = serde_json::to_vec(&saved)
            .map_err(std::io::Error::other)
            .and_then(|data| std::fs::write(&temporary, data))
            .and_then(|()| std::fs::rename(&temporary, path))
        {
            eprintln!("Gizlet launcher: could not save the return page: {error}");
        }
    }
    // The session starts what this Launcher handed the screen to once it has quit.
    // The profile's own home launcher (`LauncherMode::Launcher`) is Home itself and
    // never shows an app-launch loading screen; Preview and ordinary apps do.
    let launch_splash_id = match handoff.as_ref() {
        Some(handoff::Target::App { id, .. } | handoff::Target::Launcher { id, mode: LauncherMode::Preview }) => Some(id.clone()),
        Some(handoff::Target::Launcher { mode: LauncherMode::Launcher, .. } | handoff::Target::System { .. }) => None,
        None => std::fs::read_to_string(apps::LAUNCH_REQUEST)
            .ok()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty()),
    };
    if let Some(target) = handoff {
        if let Err(error) = handoff::Paths::system().request(target, None) {
            eprintln!("Gizlet launcher: could not hand the screen over: {error}");
        }
    }
    // Raise the hardware loading overlay BEFORE CloseWindow() drops DRM so the
    // LCD never flashes the black text console between Launcher exit and app start.
    #[cfg(unix)]
    if KMS
        && !compatibility.active()
        && std::env::var_os("GIZLET_NO_LAUNCH_SPLASH").as_deref() != Some(std::ffi::OsStr::new("1"))
    {
        if let Some(id) = launch_splash_id {
            let origin = if launched_from_ui {
                let (phys_w, phys_h) = unsafe { (ffi::GetScreenWidth(), ffi::GetScreenHeight()) };
                ui.launch_origin_px(&painter, &app, phys_w, phys_h)
            } else {
                None
            };
            let _ = gizlet_session::system_ui::client::request(
                &gizlet_session::system_ui::proto::ControlLine::LaunchStart { id, origin },
                std::time::Duration::from_millis(250),
            );
        }
    }
    player.shutdown_fast();
    drop(ui);
    drop(painter);
    drop(welcome_audio);
    drop(speech);
    drop(player);
    unsafe {
        if let Some(batch) = device_batch {
            ffi::rlSetRenderBatchActive(std::ptr::null_mut());
            ffi::rlUnloadRenderBatch(*batch);
        }
        ffi::CloseWindow();
    }
}

/// A new owner may open the device only once the previous player is gone.
fn audio_reset_complete(rx: &mut Option<std::sync::mpsc::Receiver<()>>) -> bool {
    if matches!(rx.as_ref().map(|r| r.try_recv()), Some(Err(std::sync::mpsc::TryRecvError::Empty))) {
        return false;
    }
    *rx = None;
    true
}

#[cfg(test)]
mod audio_reset_tests {
    use super::audio_reset_complete;

    #[test]
    fn playback_started_during_pending_reset_defers_without_blocking_a_frame() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut pending = Some(rx);
        assert!(!audio_reset_complete(&mut pending));
        assert!(!audio_reset_complete(&mut pending));
        tx.send(()).unwrap();
        assert!(audio_reset_complete(&mut pending));
        assert!(pending.is_none());
        assert!(audio_reset_complete(&mut pending));
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ReturnState {
    page: app::ReturnPage,
    scroll: ui::ReturnScroll,
}

/// The AI test's speech, played on a background audio thread so `InitAudioDevice`
/// (85 ms) and `CloseAudioDevice` never stall the UI thread. Ownership of the
/// previous [`sound::Player`] is handed to the worker so it shuts down cleanly
/// before raylib's audio device is touched.
#[derive(Default)]
struct Speech {
    done: Option<std::sync::mpsc::Receiver<bool>>,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Speech {
    /// Starts playing `clip` off the UI thread.
    fn play(&mut self, player: &mut sound::Player, clip: gizlet_ai::check::Clip) {
        self.stop();
        // Hand the UI sound worker to the speech thread so its shutdown and
        // `InitAudioDevice()` never block the UI loop.
        let prev_player = std::mem::take(player);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancel = std::sync::Arc::clone(&cancel);
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("ai-speech".into())
            .spawn(move || {
                drop(prev_player);
                let already_ready = unsafe { ffi::IsAudioDeviceReady() };
                if !already_ready {
                    unsafe { ffi::InitAudioDevice() };
                }
                if !unsafe { ffi::IsAudioDeviceReady() } {
                    let _ = tx.send(false);
                    return;
                }
                let owned_device = !already_ready;
                let mut samples = clip.samples;
                let wave = ffi::Wave {
                    frameCount: (samples.len() / usize::from(clip.channels.max(1))) as u32,
                    sampleRate: clip.rate,
                    sampleSize: 16,
                    channels: u32::from(clip.channels),
                    data: samples.as_mut_ptr().cast(),
                };
                // raylib copies the samples into its own buffer.
                let sound = unsafe { ffi::LoadSoundFromWave(wave) };
                unsafe { ffi::PlaySound(sound) };
                while !worker_cancel.load(std::sync::atomic::Ordering::Acquire)
                    && unsafe { ffi::IsSoundPlaying(sound) }
                {
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                unsafe {
                    ffi::StopSound(sound);
                    ffi::UnloadSound(sound);
                }
                if owned_device {
                    unsafe { ffi::CloseAudioDevice() };
                }
                let _ = tx.send(true);
            });
        match handle {
            Ok(worker) => {
                self.done = Some(rx);
                self.cancel = Some(cancel);
                self.worker = Some(worker);
            }
            Err(_) => {
                let (tx, rx) = std::sync::mpsc::channel();
                let _ = tx.send(false);
                self.done = Some(rx);
            }
        }
    }

    fn active(&self) -> bool {
        self.done.is_some()
    }

    /// Polls the background speech worker. Returns `Some(true)` on normal finish,
    /// `Some(false)` if the audio device could not be opened, or `None` while active/idle.
    fn tick(&mut self) -> Option<bool> {
        let rx = self.done.as_ref()?;
        match rx.try_recv() {
            Ok(ok) => {
                self.done = None;
                self.cancel = None;
                if let Some(worker) = self.worker.take() {
                    let _ = worker.join();
                }
                Some(ok)
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.done = None;
                self.cancel = None;
                if let Some(worker) = self.worker.take() {
                    let _ = worker.join();
                }
                Some(false)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
        }
    }

    fn stop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.done = None;
    }
}

impl Drop for Speech {
    fn drop(&mut self) {
        self.stop();
    }
}

fn usb_gamepad_report(pad: &input::RawPad, swapped_ab: bool) -> gizlet_usb_link::usb_gamepad::GamepadReport {
    use gizlet_usb_link::usb_gamepad::{GamepadInput, GamepadReport};
    use input::Button;
    // Physical face positions stay invariant regardless of the launcher's menu
    // A/B swap setting: South = b0, East = b1, North = b2, West = b3.
    let (south, east) = if swapped_ab {
        (pad.down(Button::A), pad.down(Button::B))
    } else {
        (pad.down(Button::B), pad.down(Button::A))
    };
    GamepadReport::encode(&GamepadInput {
        south,
        east,
        west: pad.down(Button::Y),
        north: pad.down(Button::X),
        l1: pad.down(Button::L1),
        r1: pad.down(Button::R1),
        l2_button: pad.down(Button::L2),
        r2_button: pad.down(Button::R2),
        select: pad.down(Button::Select),
        start: pad.down(Button::Start),
        l3: pad.down(Button::L3),
        r3: pad.down(Button::R3),
        home: pad.down(Button::Home),
        up: pad.down(Button::Up),
        down: pad.down(Button::Down),
        left: pad.down(Button::Left),
        right: pad.down(Button::Right),
        lx: pad.axes[0],
        ly: pad.axes[1],
        rx: pad.axes[2],
        ry: pad.axes[3],
        l2_axis: pad.axes[4],
        r2_axis: pad.axes[5],
    })
}
