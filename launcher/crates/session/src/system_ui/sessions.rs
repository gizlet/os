//! Media sessions: what each app or service reported on `app.sock`, which
//! one is current, and who gets interrupted.

use super::proto::{AppLine, Command, Commands, State, LIST_MAX};
use serde_json::{json, Value};
use std::time::Instant;

/// A connection on `app.sock`.
pub type Conn = u64;

/// Who owns a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// An app, in the foreground or the background.
    App,
    /// A Store service, always in the background.
    Service,
}

/// A list an app reported, shown beside the controls on the Now Playing page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct List {
    pub heading: String,
    pub items: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct Session {
    pub conn: Conn,
    pub id: String,
    pub source: Source,
    pub pid: u32,
    /// Set by the first `state` line: before it there is no session to show.
    pub open: bool,
    pub commands: Commands,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art: String,
    pub duration: Option<f64>,
    pub state: State,
    /// The position and when it was reported; it advances while playing.
    pub position: Option<(f64, Instant)>,
    pub list: Option<List>,
    pending: Option<List>,
    pub current: Option<usize>,
    /// When the session was made, last changed, and last started playing, as
    /// increasing numbers.
    made: u64,
    changed: u64,
    played: u64,
}

impl Session {
    /// Shown on the Now Playing page and in the FN menu: playing or paused.
    pub fn shown(&self) -> bool {
        self.open && self.state != State::Stopped
    }

    pub fn playing(&self) -> bool {
        self.open && self.state == State::Playing
    }

    pub fn position_now(&self, now: Instant) -> Option<f64> {
        let (at, when) = self.position?;
        let mut position = at;
        if self.state == State::Playing {
            position += now.saturating_duration_since(when).as_secs_f64();
        }
        if let Some(duration) = self.duration.filter(|d| *d > 0.0) {
            position = position.min(duration);
        }
        Some(position)
    }

    pub fn accepts(&self, command: Command) -> bool {
        self.commands.has(command.word())
    }

    /// The command a play/pause toggle sends now.
    pub fn toggle(&self) -> Command {
        if self.state == State::Playing { Command::Pause } else { Command::Play }
    }

    /// The live stream mark: a duration of 0.
    pub fn live(&self) -> bool {
        self.duration == Some(0.0)
    }
}

/// What changing the sessions asks the service to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Send this line to the app on this connection.
    Send(Conn, String),
}

#[derive(Default)]
pub struct Sessions {
    list: Vec<Session>,
    seq: u64,
}

impl Sessions {
    /// Remembers a new connection from ID; its session opens with its first `state`.
    pub fn connect(&mut self, conn: Conn, id: &str, source: Source, pid: u32) {
        self.seq += 1;
        self.list.push(Session {
            conn,
            id: id.to_string(),
            source,
            pid,
            open: false,
            commands: Commands::default(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            art: String::new(),
            duration: None,
            state: State::Stopped,
            position: None,
            list: None,
            pending: None,
            current: None,
            made: self.seq,
            changed: self.seq,
            played: 0,
        });
    }

    pub fn disconnect(&mut self, conn: Conn) -> Option<Session> {
        let i = self.list.iter().position(|s| s.conn == conn)?;
        Some(self.list.remove(i))
    }

    pub fn get(&self, conn: Conn) -> Option<&Session> {
        self.list.iter().find(|s| s.conn == conn)
    }

    /// The session of app or service ID, preferring an open one.
    pub fn by_id(&self, id: &str) -> Option<&Session> {
        self.list.iter().filter(|s| s.id == id).max_by_key(|s| (s.open, s.changed))
    }

    /// Every connection, open session or not.
    pub fn all(&self) -> impl Iterator<Item = &Session> {
        self.list.iter()
    }

    /// The sessions the Now Playing page shows, in the order they were made.
    pub fn shown(&self) -> Vec<&Session> {
        let mut shown: Vec<&Session> = self.list.iter().filter(|s| s.shown()).collect();
        shown.sort_by_key(|s| s.made);
        shown
    }

    /// The current session: the one that most recently started playing among
    /// those playing, or else the one that changed last among those shown.
    pub fn current(&self) -> Option<&Session> {
        let playing = self.list.iter().filter(|s| s.playing()).max_by_key(|s| s.played);
        playing.or_else(|| self.list.iter().filter(|s| s.shown()).max_by_key(|s| s.changed))
    }

    pub fn any_playing(&self) -> bool {
        self.list.iter().any(Session::playing)
    }

    /// Whether anyone but ID plays: the `other-audio` an app hears.
    pub fn other_playing(&self, conn: Conn) -> bool {
        self.list.iter().any(|s| s.conn != conn && s.playing())
    }

    /// Applies a line from CONN. Starting to play pauses every other session
    /// that plays, as iOS interrupts one player with another.
    pub fn apply(&mut self, conn: Conn, line: AppLine, now: Instant) -> Vec<Effect> {
        let mut effects = Vec::new();
        self.seq += 1;
        let seq = self.seq;
        let Some(session) = self.list.iter_mut().find(|s| s.conn == conn) else { return effects };
        let mut started = false;
        match line {
            AppLine::Commands(c) => session.commands = c,
            AppLine::Title(t) => session.title = t,
            AppLine::Artist(t) => session.artist = t,
            AppLine::Album(t) => session.album = t,
            AppLine::Art(p) => session.art = p,
            AppLine::Duration(d) => session.duration = d,
            AppLine::ListBegin(heading) => session.pending = Some(List { heading, items: Vec::new() }),
            AppLine::ListItem(title, subtitle) => {
                if let Some(list) = session.pending.as_mut().filter(|l| l.items.len() < LIST_MAX) {
                    list.items.push((title, subtitle));
                }
            }
            AppLine::ListEnd => {
                if let Some(list) = session.pending.take() {
                    session.list = (!list.items.is_empty()).then_some(list);
                }
            }
            AppLine::Current(index) => session.current = index,
            AppLine::State(state, position) => {
                started = state == State::Playing && !session.playing();
                // Without a new position, the old one where it got to by now.
                let advanced = session.position_now(now);
                session.open = true;
                session.state = state;
                session.position = position.or(advanced).map(|p| (p, now));
                if started {
                    session.played = seq;
                }
            }
            AppLine::End => {
                session.open = false;
                session.state = State::Stopped;
            }
            AppLine::BackgroundOk | AppLine::ForegroundOk => return effects,
        }
        session.changed = seq;
        if started {
            for other in self.list.iter().filter(|s| s.conn != conn && s.playing()) {
                effects.push(Effect::Send(other.conn, Command::Pause.line()));
            }
        }
        effects
    }

    /// The `sessions` line for the Launcher: every shown session, the current
    /// one first, with BACKGROUND the app now in the background.
    pub fn to_json(&self, background: Option<&str>, volume: impl Fn(&str) -> u8, now: Instant) -> Value {
        let current = self.current().map(|s| s.conn);
        let mut shown = self.shown();
        shown.sort_by_key(|s| (Some(s.conn) != current, s.made));
        let sessions: Vec<Value> = shown
            .iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "source": match s.source { Source::App => "app", Source::Service => "service" },
                    "background": s.source == Source::Service || background == Some(s.id.as_str()),
                    "state": s.state.word(),
                    "title": s.title,
                    "artist": s.artist,
                    "album": s.album,
                    "art": s.art,
                    "duration": s.duration,
                    "position": s.position_now(now),
                    "commands": s.commands.words(),
                    "list": s.list.as_ref().map(|l| json!({
                        "heading": l.heading,
                        "items": l.items.iter().map(|(t, st)| json!([t, st])).collect::<Vec<_>>(),
                    })),
                    "current": s.current,
                    "volume": volume(&s.id),
                })
            })
            .collect();
        json!({ "background": background, "sessions": sessions })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> AppLine {
        AppLine::parse(text).unwrap_or_else(|| panic!("{text}"))
    }

    #[test]
    fn a_session_opens_with_its_first_state() {
        let mut s = Sessions::default();
        let now = Instant::now();
        s.connect(1, "io.gizlet.live", Source::App, 10);
        s.apply(1, line("title 城市夜跑电台"), now);
        assert!(s.current().is_none(), "no state yet");
        s.apply(1, line("state playing"), now);
        assert_eq!(s.current().unwrap().title, "城市夜跑电台");
        s.apply(1, line("state stopped"), now);
        assert!(s.current().is_none(), "stopped sessions are not shown");
    }

    #[test]
    fn starting_to_play_pauses_the_other_player() {
        let mut s = Sessions::default();
        let now = Instant::now();
        s.connect(1, "io.gizlet.live", Source::App, 10);
        s.connect(2, "io.gizlet.dlna", Source::Service, 20);
        s.apply(1, line("state playing"), now);
        let effects = s.apply(2, line("state playing"), now);
        assert_eq!(effects, [Effect::Send(1, "pause".into())]);
        assert_eq!(s.current().unwrap().id, "io.gizlet.dlna", "the latest to start playing");
        assert!(s.other_playing(2));
        s.apply(1, line("state paused"), now);
        assert!(!s.other_playing(2));
        s.apply(2, line("state paused"), now);
        assert_eq!(s.current().unwrap().id, "io.gizlet.dlna", "with none playing, the latest change");
        s.apply(1, line("title x"), now);
        assert_eq!(s.current().unwrap().id, "io.gizlet.live");
        assert_eq!(s.shown().iter().map(|x| x.conn).collect::<Vec<_>>(), [1, 2], "in the order they were made");
    }

    #[test]
    fn the_position_keeps_where_it_got_to_when_paused() {
        let mut s = Sessions::default();
        let start = Instant::now();
        s.connect(1, "io.gizlet.dlna", Source::Service, 10);
        s.apply(1, line("state playing 10"), start);
        let later = start + std::time::Duration::from_secs(5);
        s.apply(1, line("state paused"), later);
        let after = later + std::time::Duration::from_secs(60);
        assert_eq!(s.current().unwrap().position_now(after), Some(15.0));
    }

    #[test]
    fn a_list_replaces_the_old_one_only_when_it_ends() {
        let mut s = Sessions::default();
        let now = Instant::now();
        s.connect(1, "io.gizlet.live", Source::App, 10);
        for l in ["list-begin 频道", "list-item 城市夜跑电台\tLofi", "list-item 海边慢摇", "list-end", "current 1", "state playing"] {
            s.apply(1, line(l), now);
        }
        let list = s.current().unwrap().list.clone().unwrap();
        assert_eq!(list.heading, "频道");
        assert_eq!(list.items[1], ("海边慢摇".to_string(), String::new()));
        s.apply(1, line("list-begin 频道"), now);
        s.apply(1, line("list-item a"), now);
        assert_eq!(s.current().unwrap().list.as_ref().unwrap().items.len(), 2, "still the old list");
        s.apply(1, line("list-begin x"), now);
        s.apply(1, line("list-end"), now);
        assert!(s.current().unwrap().list.is_none(), "begin then end clears it");
    }

    #[test]
    fn the_json_puts_the_current_session_first() {
        let mut s = Sessions::default();
        let now = Instant::now();
        s.connect(1, "io.gizlet.live", Source::App, 10);
        s.connect(2, "io.gizlet.dlna", Source::Service, 20);
        s.apply(1, line("state paused"), now);
        s.apply(2, line("duration 225"), now);
        s.apply(2, line("state playing 83"), now);
        assert_eq!(s.by_id("io.gizlet.dlna").unwrap().duration, Some(225.0));
        // The next track's length is not known: the old one goes.
        s.apply(2, line("duration "), now);
        assert_eq!(s.by_id("io.gizlet.dlna").unwrap().duration, None);
        s.apply(2, line("duration 225"), now);
        let json = s.to_json(Some("io.gizlet.live"), |_| 80, now);
        assert_eq!(json["background"], "io.gizlet.live");
        assert_eq!(json["sessions"][0]["id"], "io.gizlet.dlna");
        assert_eq!(json["sessions"][0]["position"], 83.0);
        assert_eq!(json["sessions"][1]["background"], true);
        assert_eq!(json["sessions"][1]["volume"], 80);
    }
}
