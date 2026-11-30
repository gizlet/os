//! Gizlet AI's settings on Gizlet OS: the package's settings program, which
//! the launcher's Services page opens full screen. It shows what
//! `gizlet-ai settings show` reports and changes it with `set ID VALUE` and
//! `press ID`: pairing a phone through a QR code, and the OpenAI key and models.
//!
//! The same program as gizlet/tailscale's settings (`settings/`, BSD-3-Clause,
//! by gizlet), with this service's title, helper and fonts folder below.
//!
//! Environment (Gizlet OS sets the first ones as for the service itself):
//! - `GIZLET_SERVICE_DIR`: the package, with the helper and the fonts.
//! - `GIZLET_STATE_DIR`: the service's state, which the helper reads and writes.
//! - `GIZLET_LANG`: `zh-CN` for Chinese, English otherwise.
//! - `GIZLET_SWAP_AB=1`: A and B swapped, as the launcher's setting says.
//! - `GIZLET_RAYLIB`: the raylib library to load outside Gizlet OS.
//! - `GIZLET_WINDOW=WIDTHxHEIGHT`: the window size outside Gizlet OS (640x480).
//! - `TAILSCALE_SETTINGS_SCRIPT`: scripted input for screenshots, commands
//!   separated by `;`: `wait N` frames, `press BUTTON`, `shot FILE.png`, `quit`.

mod app;
mod draw;
#[cfg(target_os = "linux")]
mod evdev;
mod helper;
mod input;
mod keyboard;
mod page;
mod rl;

use input::Button;

/// The page's title.
pub const TITLE: &str = "Gizlet AI";
/// The helper in the package that reads and changes the settings: `HELPER settings show|set|press`.
pub const HELPER: &str = "bin/gizlet-ai";
/// The folder in the package holding the fonts.
pub const RESOURCES: &str = "share/gizlet-ai-settings";
use std::collections::VecDeque;
use std::path::PathBuf;

enum Step {
    Wait(u32),
    Press(Button),
    Shot(String),
    Quit,
}

fn script() -> Result<VecDeque<Step>, String> {
    let Ok(text) = std::env::var("TAILSCALE_SETTINGS_SCRIPT") else { return Ok(VecDeque::new()) };
    let mut steps = VecDeque::new();
    for part in text.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let words: Vec<&str> = part.split_whitespace().collect();
        steps.push_back(match words.as_slice() {
            ["wait", n] => Step::Wait(n.parse().map_err(|_| format!("bad number {n}"))?),
            ["press", b] => Step::Press(match *b {
                "up" => Button::Up,
                "down" => Button::Down,
                "left" => Button::Left,
                "right" => Button::Right,
                "a" => Button::A,
                "b" => Button::B,
                "x" => Button::X,
                "y" => Button::Y,
                "start" => Button::Start,
                other => return Err(format!("unknown button {other}")),
            }),
            ["shot", path] => Step::Shot(path.to_string()),
            ["quit"] => Step::Quit,
            _ => return Err(format!("bad command {part}")),
        });
    }
    Ok(steps)
}

fn resources() -> PathBuf {
    match std::env::var_os("GIZLET_SERVICE_DIR").filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir).join(RESOURCES),
        None => PathBuf::from(RESOURCES),
    }
}

fn window_size() -> (i32, i32) {
    std::env::var("GIZLET_WINDOW")
        .ok()
        .and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))))
        .unwrap_or((640, 480))
}

fn fail(message: String) -> ! {
    eprintln!("tailscale-settings: {message}");
    std::process::exit(1);
}

fn main() {
    let rl = rl::Raylib::load(&rl::library_path()).unwrap_or_else(|e| fail(e));
    let mut steps = script().unwrap_or_else(|e| fail(format!("TAILSCALE_SETTINGS_SCRIPT: {e}")));
    let mut fonts = draw::Fonts::read(&resources()).unwrap_or_else(|e| fail(e));
    // On Gizlet OS raylib draws to the whole display; elsewhere it opens a window.
    let kms = cfg!(target_os = "linux") && std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none();
    unsafe {
        (rl.SetTraceLogLevel)(rl::LOG_WARNING);
        let mut flags = rl::FLAG_VSYNC_HINT;
        if !kms {
            flags |= rl::FLAG_MSAA_4X_HINT;
        }
        if !steps.is_empty() {
            flags |= rl::FLAG_WINDOW_HIDDEN;
        }
        (rl.SetConfigFlags)(flags);
        let (w, h) = if kms { (0, 0) } else { window_size() };
        let title = std::ffi::CString::new(TITLE).unwrap_or_default();
        (rl.InitWindow)(w, h, title.as_ptr());
        if !(rl.IsWindowReady)() {
            fail("the display could not be opened".into());
        }
        (rl.SetExitKey)(0);
        (rl.SetTargetFPS)(30);
    }
    let mut app = app::App::new(helper::helper_path());
    let mut controls = input::Controls::new();
    let mut wait = 0;
    while !unsafe { (rl.WindowShouldClose)() } && !app.quit {
        let (now, dt) = unsafe { ((rl.GetTime)(), (rl.GetFrameTime)()) };
        fonts.refresh(&rl);
        controls.update(&rl, now, dt, app.typing());
        let mut shot = None;
        while wait == 0 {
            match steps.pop_front() {
                Some(Step::Wait(n)) => wait = n,
                Some(Step::Press(b)) => controls.script(b),
                Some(Step::Shot(path)) => {
                    shot = Some(path);
                    break;
                }
                Some(Step::Quit) => app.quit = true,
                None => break,
            }
        }
        wait = wait.saturating_sub(1);
        app.update(now);
        app.input(&controls, now);
        controls.end_frame();
        unsafe { (rl.BeginDrawing)() };
        let mut painter = draw::Painter::new(&rl, &mut fonts, now);
        app.draw(&mut painter, controls.swapped());
        unsafe { (rl.EndDrawing)() };
        if let Some(path) = shot {
            painter_shot(&rl, &path);
        }
    }
    unsafe { (rl.CloseWindow)() };
}

fn painter_shot(rl: &rl::Raylib, path: &str) {
    let s = std::ffi::CString::new(path).unwrap_or_default();
    unsafe { (rl.TakeScreenshot)(s.as_ptr()) };
}
