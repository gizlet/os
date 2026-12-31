//! The two line protocols the system UI service speaks.
//!
//! `/run/gizlet/app.sock` is for apps and Store services (through their
//! framework: Runtime 1's raylib, flutter-pi, or by hand): their media
//! session, and the focus, background and media commands the system sends
//! back. `/run/gizlet/system-ui.sock` is for the system's own programs: each
//! `gizlet run` that supervises an app, the Launcher, and the `gizlet` CLI.
//!
//! Both are lines of UTF-8 text ending in `\n`, at most [`LINE_MAX`] bytes
//! with the newline. A longer line is dropped whole, and either side ignores
//! a line it does not know, so either can learn new lines later.

/// The longest line either side sends or accepts, with its newline.
pub const LINE_MAX: usize = 1024;
/// The longest text in `title`, `artist`, `album` and list items, in bytes.
pub const TEXT_MAX: usize = 200;
/// The most items a list keeps.
pub const LIST_MAX: usize = 200;

/// A media command, sent to the app that owns a session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Play,
    Pause,
    Next,
    Previous,
    Stop,
    Seek(f64),
    SkipTo(usize),
}

impl Command {
    /// The word an app declares in `commands` to accept this command.
    pub fn word(self) -> &'static str {
        match self {
            Self::Play => "play",
            Self::Pause => "pause",
            Self::Next => "next",
            Self::Previous => "previous",
            Self::Stop => "stop",
            Self::Seek(_) => "seek",
            Self::SkipTo(_) => "skipto",
        }
    }

    /// The line that carries it to the app.
    pub fn line(self) -> String {
        match self {
            Self::Seek(seconds) => format!("seek {}", seconds_text(seconds)),
            Self::SkipTo(index) => format!("skipto {index}"),
            other => other.word().to_string(),
        }
    }

    /// Reads `WORD [ARG]`, as the Launcher sends it after `command ID`.
    pub fn parse(text: &str) -> Option<Self> {
        let (word, arg) = split_word(text);
        Some(match word {
            "play" => Self::Play,
            "pause" => Self::Pause,
            "next" => Self::Next,
            "previous" => Self::Previous,
            "stop" => Self::Stop,
            "seek" => Self::Seek(parse_seconds(arg)?),
            "skipto" => Self::SkipTo(arg.parse().ok()?),
            _ => return None,
        })
    }
}

/// The commands an app accepts, as a bit set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Commands(pub u8);

impl Commands {
    const WORDS: [&'static str; 7] = ["play", "pause", "next", "previous", "seek", "skipto", "stop"];

    pub fn parse(text: &str) -> Self {
        let mut bits = 0;
        for word in text.split_whitespace() {
            if let Some(i) = Self::WORDS.iter().position(|w| *w == word) {
                bits |= 1 << i;
            }
        }
        Self(bits)
    }

    pub fn has(self, word: &str) -> bool {
        Self::WORDS.iter().position(|w| *w == word).is_some_and(|i| self.0 & (1 << i) != 0)
    }

    pub fn words(self) -> Vec<&'static str> {
        Self::WORDS.iter().enumerate().filter(|(i, _)| self.0 & (1 << i) != 0).map(|(_, w)| *w).collect()
    }
}

/// Playback state as an app reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Stopped,
    Playing,
    Paused,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Playing => "playing",
            Self::Paused => "paused",
        }
    }
}

/// A line an app sends on `app.sock`.
#[derive(Clone, Debug, PartialEq)]
pub enum AppLine {
    Commands(Commands),
    Title(String),
    Artist(String),
    Album(String),
    Art(String),
    /// Seconds, 0 for a live stream; none when unknown (`duration` alone).
    Duration(Option<f64>),
    ListBegin(String),
    ListItem(String, String),
    ListEnd,
    Current(Option<usize>),
    State(State, Option<f64>),
    BackgroundOk,
    ForegroundOk,
    End,
}

impl AppLine {
    /// Reads one line without its newline; `None` for lines this service does not know.
    pub fn parse(line: &str) -> Option<Self> {
        let (word, rest) = split_word(line);
        Some(match word {
            "commands" => Self::Commands(Commands::parse(rest)),
            "title" => Self::Title(clip(rest, TEXT_MAX)),
            "artist" => Self::Artist(clip(rest, TEXT_MAX)),
            "album" => Self::Album(clip(rest, TEXT_MAX)),
            "art" => {
                if !rest.is_empty() && !rest.starts_with('/') {
                    return None;
                }
                Self::Art(rest.to_string())
            }
            "duration" if rest.trim().is_empty() => Self::Duration(None),
            "duration" => Self::Duration(Some(parse_seconds(rest)?)),
            "list-begin" => Self::ListBegin(clip(rest, TEXT_MAX)),
            "list-item" => {
                let (title, subtitle) = rest.split_once('\t').unwrap_or((rest, ""));
                Self::ListItem(clip(title, TEXT_MAX), clip(subtitle, TEXT_MAX))
            }
            "list-end" => Self::ListEnd,
            "current" => {
                let n: i64 = rest.trim().parse().ok()?;
                Self::Current(usize::try_from(n).ok())
            }
            "state" => {
                let (state, position) = split_word(rest);
                let state = match state {
                    "playing" => State::Playing,
                    "paused" => State::Paused,
                    "stopped" => State::Stopped,
                    _ => return None,
                };
                let position = if position.is_empty() { None } else { Some(parse_seconds(position)?) };
                Self::State(state, position)
            }
            "background" if rest == "ok" => Self::BackgroundOk,
            "foreground" if rest == "ok" => Self::ForegroundOk,
            "end" => Self::End,
            _ => return None,
        })
    }
}

/// A line one of the system's programs sends on `system-ui.sock`.
#[derive(Clone, Debug, PartialEq)]
pub enum ControlLine {
    /// A supervisor started this app, whose process (and process group) is PID.
    Run { id: String, pid: u32 },
    /// As `Run`, for the profile's launcher in place of the built-in home: the menu offers to open
    /// what plays in the background over it and never sends it to the background, and a download
    /// opens through it rather than by ending it.
    Launcher { id: String, pid: u32 },
    /// As `Run` or `Launcher`, for a guarded Linux desktop session: the service shows the Desktop
    /// badge (when not a launcher), watches `/run/gizlet/desktop-pressure` for low-memory warnings,
    /// and never sends the session to the background.
    Desktop { id: String, pid: u32, launcher: bool },
    /// The app the supervisor ran has ended.
    Done,
    /// A supervisor about to start this app asks whether it is in the
    /// background; if so the service brings it forward and answers `resumed PID`.
    Resume(String),
    /// End the background app (switching profiles).
    StopBackground,
    /// Before starting this heavy app: end the background app, unless it is
    /// this one, which comes forward instead. Answered `stopped ID` or `ok`.
    MakeRoom(String),
    /// Send the app in front to the background, as the system menu's
    /// 「回主页，继续播放」 does (for `gizlet` over ssh, and tests). Answered `ok` or `no`.
    Home,
    /// The Launcher wants `sessions` lines from now on.
    Watch,
    /// The Launcher's current profile is a child's.
    Kids(bool),
    /// End this background app.
    Close(String),
    /// A media command for the session of this app or service.
    Command(String, Command),
    /// The music volume of this app or service, 0–100.
    Volume(String, u8),
    /// Mute the output sound goes to now, or unmute it, as the Mute key does: an app's
    /// `device.set_muted`, through the host proxy. Answered `muted 1` or `muted 0`, what it is
    /// now, or `no` without a volume control.
    Mute(bool),
    /// Apply a new joystick RGB LED configuration immediately on H700 RGB boards.
    RgbLeds(gizlet_device::rgb_leds::RgbLedConfig),
    /// Synchronize updated speaker audio tuning into the resident service's volume mixer.
    AudioTuning(gizlet_device::audio_tuning::AudioTuning),
    /// Show the app-launch loading animation on `/dev/gizlet-osd` before the foreground launcher
    /// releases DRM; `origin` is the optional `(cx, cy, size)` icon rect in physical screen pixels.
    /// Answered `ok` once the first frame has latched, or `no` when full-screen OSD is unavailable.
    LaunchStart { id: String, origin: Option<(i32, i32, u32)> },
    /// Dismiss any active app-launch loading animation (for example, on early launch failure).
    LaunchStop,
}

impl ControlLine {
    /// The line without its newline.
    pub fn to_line(&self) -> String {
        match self {
            Self::Run { id, pid } => format!("run {id} {pid}"),
            Self::Launcher { id, pid } => format!("launcher {id} {pid}"),
            Self::Desktop { id, pid, launcher: false } => format!("desktop {id} {pid}"),
            Self::Desktop { id, pid, launcher: true } => format!("desktop-launcher {id} {pid}"),
            Self::Done => "done".into(),
            Self::Resume(id) => format!("resume {id}"),
            Self::StopBackground => "stop-background".into(),
            Self::MakeRoom(id) => format!("make-room {id}"),
            Self::Home => "home".into(),
            Self::Watch => "watch".into(),
            Self::Kids(kids) => format!("kids {}", if *kids { 1 } else { 0 }),
            Self::Close(id) => format!("close {id}"),
            Self::Command(id, command) => format!("command {id} {}", command.line()),
            Self::Volume(id, volume) => format!("volume {id} {volume}"),
            Self::Mute(muted) => format!("mute {}", if *muted { 1 } else { 0 }),
            Self::RgbLeds(cfg) => format!("rgb-leds {}", cfg.to_control_args()),
            Self::AudioTuning(cfg) => format!("audio-tuning {}", cfg.to_control_args()),
            Self::LaunchStart { id, origin: Some((cx, cy, size)) } => format!("launch-start {id} {cx} {cy} {size}"),
            Self::LaunchStart { id, origin: None } => format!("launch-start {id}"),
            Self::LaunchStop => "launch-stop".into(),
        }
    }

    pub fn parse(line: &str) -> Option<Self> {
        let (word, rest) = split_word(line);
        Some(match word {
            "run" => {
                let (id, pid) = split_word(rest);
                Self::Run { id: valid_id(id)?.to_string(), pid: pid.trim().parse().ok()? }
            }
            "launcher" => {
                let (id, pid) = split_word(rest);
                Self::Launcher { id: valid_id(id)?.to_string(), pid: pid.trim().parse().ok()? }
            }
            "desktop" => {
                let (id, pid) = split_word(rest);
                Self::Desktop { id: valid_id(id)?.to_string(), pid: pid.trim().parse().ok()?, launcher: false }
            }
            "desktop-launcher" => {
                let (id, pid) = split_word(rest);
                Self::Desktop { id: valid_id(id)?.to_string(), pid: pid.trim().parse().ok()?, launcher: true }
            }
            "done" => Self::Done,
            "resume" => Self::Resume(valid_id(rest)?.to_string()),
            "stop-background" => Self::StopBackground,
            "make-room" => Self::MakeRoom(valid_id(rest)?.to_string()),
            "home" => Self::Home,
            "watch" => Self::Watch,
            "kids" => Self::Kids(rest == "1" || rest == "on"),
            "close" => Self::Close(valid_id(rest)?.to_string()),
            "command" => {
                let (id, command) = split_word(rest);
                Self::Command(valid_id(id)?.to_string(), Command::parse(command)?)
            }
            "volume" => {
                let (id, value) = split_word(rest);
                let value: u8 = value.trim().parse().ok()?;
                Self::Volume(valid_id(id)?.to_string(), value.min(100))
            }
            "mute" => Self::Mute(match rest.trim() {
                "1" | "on" => true,
                "0" | "off" => false,
                _ => return None,
            }),
            "rgb-leds" => Self::RgbLeds(gizlet_device::rgb_leds::RgbLedConfig::parse_control_args(rest)?),
            "audio-tuning" => Self::AudioTuning(gizlet_device::audio_tuning::AudioTuning::parse_control_args(rest)?),
            "launch-start" => {
                let mut parts = rest.split_whitespace();
                let id = valid_id(parts.next()?)?.to_string();
                let origin = match (parts.next(), parts.next(), parts.next(), parts.next()) {
                    (None, None, None, None) => None,
                    (Some(cx), Some(cy), Some(size), None) => {
                        let cx: i32 = cx.parse().ok()?;
                        let cy: i32 = cy.parse().ok()?;
                        let size: u32 = size.parse().ok()?;
                        if !(-4096..=8192).contains(&cx) || !(-4096..=8192).contains(&cy) || size == 0 || size > 2048 {
                            return None;
                        }
                        Some((cx, cy, size))
                    }
                    _ => return None,
                };
                Self::LaunchStart { id, origin }
            }
            "launch-stop" if rest.trim().is_empty() => Self::LaunchStop,
            _ => return None,
        })
    }
}

/// An app or service ID as packages use them: reverse-DNS, lower case.
pub fn valid_id(id: &str) -> Option<&str> {
    let ok = !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-' || b == b'_')
        && !id.starts_with('.')
        && !id.contains("..");
    ok.then_some(id)
}

/// Splits off the first word; the rest runs to the end of the line.
pub fn split_word(line: &str) -> (&str, &str) {
    match line.split_once(' ') {
        Some((word, rest)) => (word, rest),
        None => (line, ""),
    }
}

/// Seconds as apps write them: a non-negative decimal.
pub fn parse_seconds(text: &str) -> Option<f64> {
    let value: f64 = text.trim().parse().ok()?;
    (value.is_finite() && value >= 0.0).then_some(value)
}

/// Seconds with at most three decimals, without trailing zeros.
pub fn seconds_text(seconds: f64) -> String {
    let text = format!("{:.3}", seconds.max(0.0));
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text.is_empty() { "0".into() } else { text.to_string() }
}

/// TEXT without control characters, cut to at most MAX bytes on a character boundary.
pub fn clip(text: &str, max: usize) -> String {
    let mut out = String::new();
    for c in text.chars() {
        let c = if c.is_control() { ' ' } else { c };
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

/// The longest `sessions` line the Launcher accepts: every session with its list.
pub const SESSIONS_LINE_MAX: usize = 1024 * 1024;

/// Splits a byte stream into lines, dropping any line longer than its limit
/// ([`LINE_MAX`] unless made with [`Lines::with_max`]).
pub struct Lines {
    buf: Vec<u8>,
    /// Bytes of an over-long line are being skipped until its newline.
    skipping: bool,
    max: usize,
}

impl Default for Lines {
    fn default() -> Self {
        Self::with_max(LINE_MAX)
    }
}

impl Lines {
    /// Lines of up to MAX bytes with the newline.
    pub fn with_max(max: usize) -> Self {
        Self { buf: Vec::new(), skipping: false, max }
    }

    /// Adds bytes and returns the complete lines they finish, without newlines.
    /// Lines that are not UTF-8 are dropped.
    pub fn push(&mut self, mut bytes: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        while !bytes.is_empty() {
            match bytes.iter().position(|b| *b == b'\n') {
                Some(i) => {
                    if !self.skipping && self.buf.len() + i < self.max {
                        self.buf.extend_from_slice(&bytes[..i]);
                        if self.buf.last() == Some(&b'\r') {
                            self.buf.pop();
                        }
                        if let Ok(line) = std::str::from_utf8(&self.buf) {
                            lines.push(line.to_string());
                        }
                    }
                    self.buf.clear();
                    self.skipping = false;
                    bytes = &bytes[i + 1..];
                }
                None => {
                    if !self.skipping {
                        if self.buf.len() + bytes.len() >= self.max {
                            self.buf.clear();
                            self.skipping = true;
                        } else {
                            self.buf.extend_from_slice(bytes);
                        }
                    }
                    bytes = &[];
                }
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_session_lines_an_app_sends() {
        assert_eq!(AppLine::parse("title 城市夜跑电台"), Some(AppLine::Title("城市夜跑电台".into())));
        assert_eq!(AppLine::parse("title"), Some(AppLine::Title(String::new())));
        assert_eq!(AppLine::parse("state playing"), Some(AppLine::State(State::Playing, None)));
        assert_eq!(AppLine::parse("state paused 742.5"), Some(AppLine::State(State::Paused, Some(742.5))));
        assert_eq!(AppLine::parse("state flying"), None);
        assert_eq!(AppLine::parse("duration 0"), Some(AppLine::Duration(Some(0.0))));
        assert_eq!(AppLine::parse("duration "), Some(AppLine::Duration(None)), "the next track's length is unknown");
        assert_eq!(AppLine::parse("duration soon"), None);
        assert_eq!(AppLine::parse("duration -1"), None);
        assert_eq!(AppLine::parse("current -1"), Some(AppLine::Current(None)));
        assert_eq!(AppLine::parse("current 3"), Some(AppLine::Current(Some(3))));
        assert_eq!(
            AppLine::parse("list-item 海边慢摇\tChill · 厦门"),
            Some(AppLine::ListItem("海边慢摇".into(), "Chill · 厦门".into()))
        );
        assert_eq!(AppLine::parse("list-item 深夜新闻"), Some(AppLine::ListItem("深夜新闻".into(), String::new())));
        assert_eq!(AppLine::parse("art relative.png"), None);
        assert_eq!(AppLine::parse("background ok"), Some(AppLine::BackgroundOk));
        assert_eq!(AppLine::parse("background"), None);
        assert_eq!(AppLine::parse("hello there"), None);
        let AppLine::Commands(c) = AppLine::parse("commands play pause skipto bogus").unwrap() else { panic!() };
        assert!(c.has("play") && c.has("skipto") && !c.has("seek"));
        assert_eq!(c.words(), ["play", "pause", "skipto"]);
    }

    #[test]
    fn clips_long_text_on_a_character_boundary() {
        let long = "频".repeat(100);
        let clipped = clip(&long, TEXT_MAX);
        assert!(clipped.len() <= TEXT_MAX);
        assert_eq!(clipped.chars().count(), 66);
        assert_eq!(clip("a\tb", 10), "a b");
    }

    #[test]
    fn reads_what_the_system_programs_send() {
        assert_eq!(
            ControlLine::parse("run io.gizlet.live 412"),
            Some(ControlLine::Run { id: "io.gizlet.live".into(), pid: 412 })
        );
        assert_eq!(ControlLine::parse("run ../etc 1"), None);
        assert_eq!(
            ControlLine::parse("launcher io.gizlet.arcade-hall 77"),
            Some(ControlLine::Launcher { id: "io.gizlet.arcade-hall".into(), pid: 77 })
        );
        assert_eq!(ControlLine::parse("launcher ../etc 1"), None);
        assert_eq!(ControlLine::parse("launcher io.gizlet.arcade-hall"), None);
        assert_eq!(ControlLine::parse("resume io.gizlet.live"), Some(ControlLine::Resume("io.gizlet.live".into())));
        assert_eq!(
            ControlLine::parse("command io.gizlet.live skipto 3"),
            Some(ControlLine::Command("io.gizlet.live".into(), Command::SkipTo(3)))
        );
        assert_eq!(
            ControlLine::parse("command io.gizlet.dlna seek 83.5"),
            Some(ControlLine::Command("io.gizlet.dlna".into(), Command::Seek(83.5)))
        );
        assert_eq!(ControlLine::parse("volume io.gizlet.live 250"), Some(ControlLine::Volume("io.gizlet.live".into(), 100)));
        assert_eq!(ControlLine::parse("kids 1"), Some(ControlLine::Kids(true)));
        assert_eq!(ControlLine::parse("mute on"), Some(ControlLine::Mute(true)));
        assert_eq!(ControlLine::parse("mute maybe"), None, "muted or not, never a guess");
        for line in [
            ControlLine::Run { id: "io.gizlet.live".into(), pid: 412 },
            ControlLine::Launcher { id: "io.gizlet.arcade-hall".into(), pid: 77 },
            ControlLine::Desktop { id: "dev.example.desktop".into(), pid: 88, launcher: false },
            ControlLine::Desktop { id: "dev.example.home".into(), pid: 89, launcher: true },
            ControlLine::Done,
            ControlLine::Resume("io.gizlet.live".into()),
            ControlLine::StopBackground,
            ControlLine::MakeRoom("org.ppsspp.ppsspp".into()),
            ControlLine::Home,
            ControlLine::Watch,
            ControlLine::Kids(false),
            ControlLine::Close("io.gizlet.live".into()),
            ControlLine::Command("io.gizlet.live".into(), Command::Seek(83.5)),
            ControlLine::Volume("io.gizlet.live".into(), 40),
            ControlLine::Mute(true),
            ControlLine::Mute(false),
            ControlLine::RgbLeds(gizlet_device::rgb_leds::RgbLedConfig::default()),
            ControlLine::RgbLeds(gizlet_device::rgb_leds::RgbLedConfig {
                mode: gizlet_device::rgb_leds::RgbLedMode::Solid,
                color: gizlet_device::rgb_leds::RgbLedColor::Purple,
                brightness: 80,
            }),
            ControlLine::LaunchStart { id: "io.gizlet.overeaten".into(), origin: None },
            ControlLine::LaunchStart { id: "io.gizlet.overeaten".into(), origin: Some((320, 210, 112)) },
            ControlLine::LaunchStop,
        ] {
            assert_eq!(ControlLine::parse(&line.to_line()), Some(line.clone()), "{line:?} round trips");
        }
        assert_eq!(ControlLine::parse("launch-start ../etc"), None);
        assert_eq!(ControlLine::parse("launch-start io.gizlet.live 10 20"), None);
        assert_eq!(ControlLine::parse("launch-start io.gizlet.live 10 20 0"), None);
        assert_eq!(ControlLine::parse("launch-start io.gizlet.live 10 20 9999"), None);
        assert_eq!(ControlLine::parse("launch-stop extra"), None);
        assert_eq!(Command::Seek(83.5).line(), "seek 83.5");
        assert_eq!(Command::Seek(10.0).line(), "seek 10");
        assert_eq!(Command::SkipTo(2).line(), "skipto 2");
    }

    #[test]
    fn splits_lines_and_drops_the_ones_that_are_too_long() {
        let mut lines = Lines::default();
        assert!(lines.push(b"title a").is_empty());
        assert_eq!(lines.push(b"bc\r\nstate playing\n"), ["title abc", "state playing"]);
        let long = vec![b'x'; LINE_MAX + 10];
        assert!(lines.push(&long).is_empty());
        assert_eq!(lines.push(b"yy\nend\n"), ["end"]);
        let mut exact = vec![b'x'; LINE_MAX - 1];
        exact.push(b'\n');
        assert_eq!(lines.push(&exact).len(), 1, "LINE_MAX bytes with the newline is the longest line");
        let mut over = vec![b'x'; LINE_MAX];
        over.push(b'\n');
        assert!(lines.push(&over).is_empty(), "one byte more is dropped");
    }
}
