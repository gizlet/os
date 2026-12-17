//! The Launcher's and `gizlet run`'s side of `system-ui.sock`.
//!
//! [`Watch`] keeps the Now Playing state the Launcher shows: the sessions
//! that play or are paused, the current one first, and the app in the
//! background. It never blocks: [`Watch::poll`] reads what arrived and
//! reconnects once a second while the service is away. Commands go out with
//! [`Watch::send`] and are dropped while there is no connection.
//!
//! [`request`] is a short exchange for one question, as `gizlet run` asks
//! whether the app it is about to start is in the background.

use super::proto::{Command, ControlLine, Lines, SESSIONS_LINE_MAX};
use serde::Deserialize;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

/// A list an app reported, as the Now Playing page shows it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct List {
    pub heading: String,
    /// Title and subtitle of each item.
    pub items: Vec<(String, String)>,
}

/// One session as the Launcher shows it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Session {
    /// The app or service's package ID.
    pub id: String,
    /// `app` or `service`.
    pub source: String,
    /// It plays in the background (always true for a service).
    pub background: bool,
    /// `playing` or `paused`.
    pub state: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Absolute path of the cover, or empty.
    pub art: String,
    /// Seconds; 0 for a live stream; none when unknown.
    pub duration: Option<f64>,
    /// Seconds, as of when the line arrived.
    pub position: Option<f64>,
    /// The commands the app accepts: `play pause next previous seek skipto stop`.
    pub commands: Vec<String>,
    pub list: Option<List>,
    /// The list item that plays now.
    pub current: Option<usize>,
    /// The music volume the player set for it, 0–100.
    pub volume: u8,
}

impl Session {
    pub fn playing(&self) -> bool {
        self.state == "playing"
    }

    pub fn is_service(&self) -> bool {
        self.source == "service"
    }

    pub fn live(&self) -> bool {
        self.duration == Some(0.0)
    }

    pub fn accepts(&self, command: &str) -> bool {
        self.commands.iter().any(|c| c == command)
    }

    /// The command ⏯ sends now.
    pub fn toggle(&self) -> Command {
        if self.playing() { Command::Pause } else { Command::Play }
    }
}

/// What the service reports: every session shown, the current one first.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct NowPlaying {
    /// The app in the background, if any.
    pub background: Option<String>,
    pub sessions: Vec<Session>,
}

impl NowPlaying {
    /// The current session: the one the dock button and the FN menu show.
    pub fn current(&self) -> Option<&Session> {
        self.sessions.first()
    }

    pub fn session(&self, id: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    /// Reads a `sessions` line's JSON.
    pub fn parse(json: &str) -> Option<Self> {
        serde_json::from_str(json).ok()
    }
}

/// The Launcher's subscription to Now Playing.
pub struct Watch {
    stream: Option<UnixStream>,
    lines: Lines,
    retry_at: Instant,
    /// The latest state, and when it changed.
    pub now: NowPlaying,
    /// When `now` arrived, for advancing positions.
    pub received: Instant,
    /// The service has sent its state since connecting: until then, nothing playing may only
    /// mean not heard yet.
    heard: bool,
    kids: Option<bool>,
    /// The service's socket, if not the usual one (`control_socket`).
    socket: Option<std::path::PathBuf>,
    /// A fake watch: what it is sent changes `now` here, as the service would.
    fake: bool,
    /// A fake watch's state from its next poll on, as the service would send it.
    next: Option<NowPlaying>,
    /// The latest lines a fake watch was sent, oldest first.
    sent: Vec<ControlLine>,
}

impl Default for Watch {
    fn default() -> Self {
        Self::new()
    }
}

impl Watch {
    /// How many lines a fake watch remembers.
    const SENT_MAX: usize = 64;

    pub fn new() -> Self {
        Self {
            stream: None,
            lines: Lines::with_max(SESSIONS_LINE_MAX),
            retry_at: Instant::now(),
            now: NowPlaying::default(),
            received: Instant::now(),
            heard: false,
            kids: None,
            socket: None,
            fake: false,
            next: None,
            sent: Vec::new(),
        }
    }

    /// A watch on the service listening at `socket`.
    #[cfg(test)]
    pub fn at(socket: std::path::PathBuf) -> Self {
        Self { socket: Some(socket), ..Self::new() }
    }

    /// A watch that shows NOW and never connects, for working on the pages on
    /// a computer. Commands, volumes and closing change NOW as the service would.
    pub fn fake(now: NowPlaying) -> Self {
        Self { retry_at: Instant::now() + Duration::from_secs(3600 * 24 * 365), now, heard: true, fake: true, ..Self::new() }
    }

    /// Whether the service has said what plays since this watch connected.
    pub fn heard(&self) -> bool {
        self.heard
    }

    /// Polls until the service has said what plays, for up to `timeout`: a new watch connects
    /// on its first poll and hears the answer a moment later. A service that is not there is
    /// not waited for.
    pub fn wait_heard(&mut self, timeout: Duration) {
        let started = Instant::now();
        self.poll();
        while self.connected() && !self.heard && started.elapsed() < timeout {
            std::thread::sleep(Duration::from_millis(5));
            self.poll();
        }
    }

    /// The latest lines a fake watch was sent, oldest first; always empty for a real one.
    pub fn sent(&self) -> &[ControlLine] {
        &self.sent
    }

    /// For a fake watch, what the service sends next: the next poll shows NOW.
    pub fn report(&mut self, now: NowPlaying) {
        if self.fake {
            self.next = Some(now);
        }
    }

    pub fn connected(&self) -> bool {
        self.stream.is_some()
    }

    /// Tells the service whether the current profile is a child's: kids mode
    /// has no background audio. Sent again after reconnecting.
    pub fn set_kids(&mut self, kids: bool) {
        if self.kids != Some(kids) {
            self.kids = Some(kids);
            self.send(&ControlLine::Kids(kids));
        }
    }

    /// Reads what arrived; true when Now Playing changed.
    pub fn poll(&mut self) -> bool {
        if self.fake {
            let Some(next) = self.next.take() else { return false };
            let changed = next != self.now;
            self.now = next;
            self.received = Instant::now();
            return changed;
        }
        let now = Instant::now();
        if self.stream.is_none() && now >= self.retry_at {
            self.retry_at = now + Duration::from_secs(1);
            if let Ok(stream) = UnixStream::connect(self.socket.clone().unwrap_or_else(super::control_socket)) {
                if stream.set_nonblocking(true).is_ok() {
                    self.stream = Some(stream);
                    self.lines = Lines::with_max(SESSIONS_LINE_MAX);
                    self.send(&ControlLine::Watch);
                    if let Some(kids) = self.kids {
                        self.send(&ControlLine::Kids(kids));
                    }
                }
            }
        }
        let mut changed = false;
        let mut buf = [0u8; 8192];
        loop {
            let Some(stream) = self.stream.as_mut() else { break };
            match stream.read(&mut buf) {
                Ok(0) => {
                    self.disconnect();
                    changed |= self.clear();
                    break;
                }
                Ok(n) => {
                    for line in self.lines.push(&buf[..n]) {
                        if let Some(json) = line.strip_prefix("sessions ") {
                            if let Some(state) = NowPlaying::parse(json) {
                                changed |= state != self.now;
                                self.now = state;
                                self.received = Instant::now();
                                self.heard = true;
                            }
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.disconnect();
                    changed |= self.clear();
                    break;
                }
            }
        }
        changed
    }

    /// Sends LINE to the service; nothing happens while it is away.
    pub fn send(&mut self, line: &ControlLine) {
        if self.fake {
            if self.sent.len() == Self::SENT_MAX {
                self.sent.remove(0);
            }
            self.sent.push(line.clone());
            self.apply(line);
            return;
        }
        let text = format!("{}\n", line.to_line());
        if let Some(stream) = self.stream.as_mut() {
            // A full socket means the service stopped reading: drop it and reconnect.
            if stream.write_all(text.as_bytes()).is_err() {
                self.disconnect();
            }
        }
    }

    /// A media command for the session of ID.
    pub fn command(&mut self, id: &str, command: Command) {
        self.send(&ControlLine::Command(id.to_string(), command));
    }

    /// The position of SESSION now, advanced while it plays.
    pub fn position(&self, session: &Session) -> Option<f64> {
        let at = session.position?;
        let mut position = at;
        if session.playing() {
            position += self.received.elapsed().as_secs_f64();
        }
        Some(match session.duration.filter(|d| *d > 0.0) {
            Some(duration) => position.min(duration),
            None => position,
        })
    }

    /// A fake watch does what the service and the app would with LINE; the
    /// next poll shows it, as when the service reports it.
    fn apply(&mut self, line: &ControlLine) {
        let pending = self.next.is_some();
        let mut next = self.next.take().unwrap_or_else(|| {
            // Positions as of now, so the change starts from where they got to.
            let mut now = self.now.clone();
            for session in &mut now.sessions {
                session.position = self.position(session);
            }
            now
        });
        let before = next.clone();
        Self::change(&mut next, line);
        if pending || next != before {
            self.next = Some(next);
        }
    }

    fn change(now: &mut NowPlaying, line: &ControlLine) {
        fn end(now: &mut NowPlaying, id: &str) {
            now.sessions.retain(|s| s.id != id);
            if now.background.as_deref() == Some(id) {
                now.background = None;
            }
        }
        fn go(session: &mut Session, index: usize) {
            if let Some((title, artist)) = session.list.as_ref().and_then(|l| l.items.get(index)).cloned() {
                session.current = Some(index);
                session.title = title;
                session.artist = artist;
                if session.duration.is_some_and(|d| d > 0.0) {
                    session.position = Some(0.0);
                }
            }
        }
        match line {
            ControlLine::Volume(id, volume) => {
                if let Some(session) = now.sessions.iter_mut().find(|s| s.id == *id) {
                    session.volume = (*volume).min(100);
                }
            }
            ControlLine::Close(id) => end(now, id),
            ControlLine::StopBackground => {
                if let Some(id) = now.background.clone() {
                    end(now, &id);
                }
            }
            ControlLine::MakeRoom(heavy) => {
                if let Some(id) = now.background.clone().filter(|id| id != heavy) {
                    end(now, &id);
                }
            }
            ControlLine::Command(id, command) => {
                let Some(i) = now.sessions.iter().position(|s| s.id == *id && s.accepts(command.word())) else { return };
                let session = &mut now.sessions[i];
                let mut play = false;
                match *command {
                    Command::Play => play = true,
                    Command::Pause => session.state = "paused".into(),
                    Command::Next | Command::Previous => {
                        let count = session.list.as_ref().map_or(0, |l| l.items.len());
                        if count > 0 {
                            let step = if *command == Command::Next { 1 } else { count - 1 };
                            let index = (session.current.unwrap_or(0) + step) % count;
                            go(session, index);
                        }
                    }
                    Command::SkipTo(index) => {
                        go(session, index);
                        play = true;
                    }
                    Command::Seek(seconds) => {
                        let last = session.duration.filter(|d| *d > 0.0).unwrap_or(f64::MAX);
                        session.position = Some(seconds.clamp(0.0, last));
                    }
                    // A background app ends; a service stops, and a stopped session is not shown.
                    Command::Stop => end(now, id),
                }
                if play {
                    // Starting to play pauses the others, and makes this the current session.
                    now.sessions[i].state = "playing".into();
                    for other in now.sessions.iter_mut().filter(|s| s.id != *id) {
                        if other.playing() {
                            other.state = "paused".into();
                        }
                    }
                    let session = now.sessions.remove(i);
                    now.sessions.insert(0, session);
                }
            }
            _ => {}
        }
    }

    fn disconnect(&mut self) {
        self.stream = None;
        self.heard = false;
        self.retry_at = Instant::now() + Duration::from_secs(1);
    }

    fn clear(&mut self) -> bool {
        let changed = self.now != NowPlaying::default();
        self.now = NowPlaying::default();
        changed
    }
}

/// Sends LINE and waits up to TIMEOUT for the first line of the answer.
/// `None` when the service is not running or does not answer in time.
pub fn request(line: &ControlLine, timeout: Duration) -> Option<String> {
    let mut stream = UnixStream::connect(super::control_socket()).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    stream.write_all(format!("{}\n", line.to_line()).as_bytes()).ok()?;
    let mut lines = Lines::default();
    let mut buf = [0u8; 1024];
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        if let Some(first) = lines.push(&buf[..n]).into_iter().next() {
            return Some(first);
        }
    }
    None
}

/// Two sessions for working on the pages with `GIZLET_FAKE_DEVICES=1`: Live
/// in the background with its channels, and a DLNA receiver service.
pub fn fake_now_playing() -> NowPlaying {
    let channels = [
        ("城市夜跑电台", "Lofi · 24 小时"),
        ("海边慢摇", "Chill · 厦门"),
        ("雨夜钢琴", "Piano · 东京"),
        ("深夜新闻", "News · 上海"),
        ("晨间古典", "Classical · 维也纳"),
        ("爵士咖啡馆", "Jazz · 纽约"),
        ("山间民谣", "Folk · 大理"),
        ("电子夜航", "Electronic · 柏林"),
    ];
    let queue = [("晴天的公交站", "林小满"), ("海盐汽水", "白鲸乐队"), ("午后三点半", "周末计划"), ("旧唱片店", "阿岚")];
    let list = |heading: &str, items: &[(&str, &str)]| List {
        heading: heading.into(),
        items: items.iter().map(|(t, s)| (t.to_string(), s.to_string())).collect(),
    };
    let words = |w: &str| w.split(' ').map(String::from).collect::<Vec<_>>();
    NowPlaying {
        background: Some("io.gizlet.live".into()),
        sessions: vec![
            Session {
                id: "io.gizlet.live".into(),
                source: "app".into(),
                background: true,
                state: "playing".into(),
                title: channels[0].0.into(),
                artist: channels[0].1.into(),
                duration: Some(0.0),
                commands: words("play pause next previous skipto stop"),
                list: Some(list("频道", &channels)),
                current: Some(0),
                volume: 80,
                ..Session::default()
            },
            Session {
                id: "io.gizlet.dlna".into(),
                source: "service".into(),
                background: true,
                state: "paused".into(),
                title: queue[1].0.into(),
                artist: queue[1].1.into(),
                duration: Some(225.0),
                position: Some(83.0),
                commands: words("play pause next previous seek skipto stop"),
                list: Some(list("播放队列", &queue)),
                current: Some(1),
                volume: 100,
                ..Session::default()
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system_ui::sessions::{Sessions, Source};
    use crate::system_ui::proto::AppLine;

    #[test]
    fn reads_what_the_service_sends() {
        let mut sessions = Sessions::default();
        let now = Instant::now();
        sessions.connect(1, "io.gizlet.live", Source::App, 10);
        for line in ["commands play pause skipto", "title 城市夜跑电台", "list-begin 频道", "list-item a\tb", "list-end", "current 0", "state playing"] {
            sessions.apply(1, AppLine::parse(line).unwrap(), now);
        }
        let json = sessions.to_json(Some("io.gizlet.live"), |_| 80, now).to_string();
        let parsed = NowPlaying::parse(&json).unwrap();
        assert_eq!(parsed.background.as_deref(), Some("io.gizlet.live"));
        let current = parsed.current().unwrap();
        assert_eq!(current.title, "城市夜跑电台");
        assert!(current.playing() && current.accepts("skipto") && !current.accepts("seek"));
        assert_eq!(current.list.as_ref().unwrap().items, [("a".to_string(), "b".to_string())]);
        assert_eq!(current.volume, 80);
        assert_eq!(current.toggle(), Command::Pause);
    }

    #[test]
    fn the_fake_state_has_two_sources() {
        let fake = fake_now_playing();
        assert_eq!(fake.sessions.len(), 2);
        assert!(fake.current().unwrap().live());
        assert!(fake.session("io.gizlet.dlna").unwrap().is_service());
    }

    #[test]
    fn a_fake_watch_does_what_the_service_would() {
        let mut watch = Watch::fake(fake_now_playing());
        assert!(!watch.poll(), "nothing new yet");
        watch.command("io.gizlet.dlna", Command::Seek(93.0));
        assert!(watch.poll());
        assert_eq!(watch.now.session("io.gizlet.dlna").unwrap().position, Some(93.0));
        watch.command("io.gizlet.dlna", Command::Play);
        assert!(watch.poll());
        assert_eq!(watch.now.current().unwrap().id, "io.gizlet.dlna", "the latest to start playing");
        assert!(!watch.now.session("io.gizlet.live").unwrap().playing(), "interrupted");
        watch.command("io.gizlet.live", Command::Seek(5.0));
        assert!(!watch.poll(), "Live does not accept seek");
        watch.command("io.gizlet.live", Command::SkipTo(2));
        watch.poll();
        let live = watch.now.current().unwrap();
        assert_eq!((live.id.as_str(), live.current, live.title.as_str()), ("io.gizlet.live", Some(2), "雨夜钢琴"));
        watch.send(&ControlLine::Volume("io.gizlet.live".into(), 35));
        watch.poll();
        assert_eq!(watch.now.session("io.gizlet.live").unwrap().volume, 35);
        watch.send(&ControlLine::Close("io.gizlet.live".into()));
        watch.poll();
        assert!(watch.now.session("io.gizlet.live").is_none() && watch.now.background.is_none());
        watch.command("io.gizlet.dlna", Command::Stop);
        watch.poll();
        assert!(watch.now.current().is_none());
        assert_eq!(watch.sent().len(), 7);
        assert_eq!(watch.sent()[0], ControlLine::Command("io.gizlet.dlna".into(), Command::Seek(93.0)));
        watch.report(fake_now_playing());
        assert!(watch.poll() && !watch.poll());
        assert_eq!(watch.now.sessions.len(), 2);
    }

    #[test]
    fn a_watch_without_the_service_shows_nothing_and_sends_nothing() {
        std::env::set_var("GIZLET_SYSTEM_UI_SOCKET", "/nonexistent/gizlet-system-ui.sock");
        let mut watch = Watch::new();
        assert!(!watch.poll());
        assert!(!watch.connected() && watch.now.current().is_none());
        watch.command("io.gizlet.live", Command::Play);
    }
}
