//! Bluetooth headphones' and car stereos' play, pause and skip buttons, and
//! the track they show (AVRCP).
//!
//! The system UI service registers one MPRIS player with BlueZ on every
//! adapter (`org.bluez.Media1.RegisterPlayer`). BlueZ then calls the player's
//! `Play`, `Pause`, `PlayPause`, `Next`, `Previous` and `Stop` when a
//! connected device sends those buttons, and reads what plays from the
//! player's properties, which follow the current media session. Every call
//! is sent without waiting for its answer, so a busy `bluetoothd` never holds
//! up the service, and none starts `bluetoothd` (`NO_AUTO_START`): the player
//! registers once Bluetooth runs.

use crate::system_ui::proto::{Command, Commands, State};
use gizlet_base::dbus::{Connection, Message, MsgType, Value, NO_AUTO_START};
use std::collections::{HashMap, HashSet};
use std::io;
use std::os::fd::RawFd;
use std::time::{Duration, Instant};

/// Where the player lives on the system bus.
pub const PLAYER_PATH: &str = "/io/gizlet/system_ui/player";
const PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
const MEDIA_IFACE: &str = "org.bluez.Media1";
const OBJECT_MANAGER_IFACE: &str = "org.freedesktop.DBus.ObjectManager";
const BLUEZ: &str = "org.bluez";
/// How often adapters are looked for again while none has the player.
const RESCAN_EVERY: Duration = Duration::from_secs(30);
/// How long the bus may take to answer while connecting.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// What the player shows: the current media session, or nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Seconds; none or 0 for a live stream.
    pub duration: Option<f64>,
    /// Seconds into the track when this was made.
    pub position: f64,
    pub state: State,
    /// The commands the session accepts.
    pub commands: Commands,
}

/// A button a Bluetooth device sent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Request {
    /// Play if paused, pause if playing.
    Toggle,
    Command(Command),
}

impl Request {
    fn from_method(member: &str) -> Option<Request> {
        Some(match member {
            "PlayPause" => Request::Toggle,
            "Play" => Request::Command(Command::Play),
            "Pause" => Request::Command(Command::Pause),
            "Next" => Request::Command(Command::Next),
            "Previous" => Request::Command(Command::Previous),
            "Stop" => Request::Command(Command::Stop),
            _ => return None,
        })
    }
}

enum Pending {
    Scan,
    Register(String),
}

/// The player on the system bus.
pub struct Player {
    conn: Connection,
    /// Adapters with the player registered.
    adapters: HashSet<String>,
    /// Calls sent and not answered yet, by serial.
    pending: HashMap<u32, Pending>,
    track: Track,
    rescan_at: Instant,
}

impl Player {
    /// Connects to the system bus and looks for adapters.
    pub fn connect() -> io::Result<Player> {
        let stream = std::os::unix::net::UnixStream::connect(gizlet_base::dbus::system_bus_socket_path())?;
        stream.set_read_timeout(Some(CONNECT_TIMEOUT))?;
        stream.set_write_timeout(Some(CONNECT_TIMEOUT))?;
        Player::with_connection(Connection::from_stream(stream, false)?)
    }

    /// The player on CONN, which is connected to a bus.
    pub fn with_connection(mut conn: Connection) -> io::Result<Player> {
        conn.add_match(&format!("type='signal',sender='{BLUEZ}',interface='{OBJECT_MANAGER_IFACE}'"))?;
        conn.add_match(&format!(
            "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{BLUEZ}'"
        ))?;
        let mut player = Player {
            conn,
            adapters: HashSet::new(),
            pending: HashMap::new(),
            track: Track::default(),
            rescan_at: Instant::now() + RESCAN_EVERY,
        };
        player.scan()?;
        Ok(player)
    }

    /// The bus socket, to poll for [`Player::read`].
    pub fn fd(&self) -> RawFd {
        self.conn.raw_fd()
    }

    /// The adapters the player is registered on.
    pub fn adapters(&self) -> impl Iterator<Item = &str> {
        self.adapters.iter().map(String::as_str)
    }

    /// Handles what arrived on the bus; returns the buttons devices sent.
    pub fn read(&mut self) -> io::Result<Vec<Request>> {
        let mut requests = Vec::new();
        while let Some(message) = self.conn.try_next_message(0)? {
            match message.msg_type {
                MsgType::MethodCall => requests.extend(self.call(&message)?),
                MsgType::MethodReturn | MsgType::Error => self.answer(message)?,
                MsgType::Signal => self.signal(&message)?,
            }
        }
        Ok(requests)
    }

    /// Looks for adapters again now and then while none has the player.
    pub fn tick(&mut self, now: Instant) -> io::Result<()> {
        if now >= self.rescan_at {
            self.rescan_at = now + RESCAN_EVERY;
            if self.adapters.is_empty() && !self.pending.values().any(|p| matches!(p, Pending::Scan)) {
                self.scan()?;
            }
        }
        Ok(())
    }

    /// Shows TRACK; devices hear of it when it differs from what they have.
    pub fn show(&mut self, track: Track) -> io::Result<()> {
        if same_except_position(&track, &self.track) {
            return Ok(());
        }
        self.track = track;
        if self.adapters.is_empty() {
            return Ok(());
        }
        let changed = Value::Array("{sv}".into(), properties(&self.track).into_iter().map(entry).collect());
        self.conn.send_signal(
            PLAYER_PATH,
            PROPERTIES_IFACE,
            "PropertiesChanged",
            vec![Value::String(PLAYER_IFACE.into()), changed, Value::Array("s".into(), Vec::new())],
        )
    }

    fn scan(&mut self) -> io::Result<()> {
        let serial = self.conn.send_call_with_flags(NO_AUTO_START, BLUEZ, "/", OBJECT_MANAGER_IFACE, "GetManagedObjects", Vec::new())?;
        self.pending.insert(serial, Pending::Scan);
        Ok(())
    }

    fn register(&mut self, adapter: &str) -> io::Result<()> {
        if self.adapters.contains(adapter) || self.pending.values().any(|p| matches!(p, Pending::Register(a) if a == adapter)) {
            return Ok(());
        }
        let props = Value::Array("{sv}".into(), properties(&self.track).into_iter().map(entry).collect());
        let args = vec![Value::ObjectPath(PLAYER_PATH.into()), props];
        let serial = self.conn.send_call_with_flags(NO_AUTO_START, BLUEZ, adapter, MEDIA_IFACE, "RegisterPlayer", args)?;
        self.pending.insert(serial, Pending::Register(adapter.to_owned()));
        Ok(())
    }

    fn answer(&mut self, message: Message) -> io::Result<()> {
        let Some(pending) = message.reply_serial.and_then(|serial| self.pending.remove(&serial)) else { return Ok(()) };
        let failed = message.msg_type == MsgType::Error;
        match pending {
            Pending::Scan if !failed => {
                for adapter in media_adapters(message.body.first()) {
                    self.register(&adapter)?;
                }
            }
            Pending::Scan => {}
            Pending::Register(adapter) => {
                // A player left registered by an earlier run counts as registered.
                let exists = message.error_name.as_deref() == Some("org.bluez.Error.AlreadyExists");
                if failed && !exists {
                    let error = message.body.first().and_then(Value::as_str).unwrap_or_default();
                    eprintln!("system ui: AVRCP player on {adapter}: {error}");
                } else {
                    println!("system ui: AVRCP player on {adapter}");
                    self.adapters.insert(adapter);
                }
            }
        }
        Ok(())
    }

    fn signal(&mut self, message: &Message) -> io::Result<()> {
        match (message.interface.as_deref(), message.member.as_deref()) {
            (Some(OBJECT_MANAGER_IFACE), Some("InterfacesAdded")) => {
                let path = message.body.first().and_then(Value::as_str);
                let media = message.body.get(1).and_then(Value::as_dict_entries).is_some_and(|ifaces| {
                    ifaces.iter().any(|(name, _)| name.as_str() == Some(MEDIA_IFACE))
                });
                if let (Some(path), true) = (path, media) {
                    let path = path.to_owned();
                    self.register(&path)?;
                }
            }
            (Some(OBJECT_MANAGER_IFACE), Some("InterfacesRemoved")) => {
                let path = message.body.first().and_then(Value::as_str);
                let media = match message.body.get(1).map(Value::unwrap_variant) {
                    Some(Value::Array(_, names)) => names.iter().any(|n| n.as_str() == Some(MEDIA_IFACE)),
                    _ => false,
                };
                if let (Some(path), true) = (path, media) {
                    self.adapters.remove(path);
                }
            }
            (Some("org.freedesktop.DBus"), Some("NameOwnerChanged")) => {
                // bluetoothd stopped or started again: its players are gone.
                self.adapters.clear();
                let owner = message.body.get(2).and_then(Value::as_str).unwrap_or_default();
                if !owner.is_empty() {
                    self.scan()?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Answers a method call to the player.
    fn call(&mut self, message: &Message) -> io::Result<Option<Request>> {
        let reply = message.flags & 1 == 0;
        let sender = message.sender.clone();
        let sender = sender.as_deref();
        if message.path.as_deref() != Some(PLAYER_PATH) {
            if reply {
                self.conn.reply_error(message.serial, sender, "org.freedesktop.DBus.Error.UnknownObject", "no such object")?;
            }
            return Ok(None);
        }
        let member = message.member.as_deref().unwrap_or_default();
        match message.interface.as_deref() {
            Some(PLAYER_IFACE) | None if Request::from_method(member).is_some() => {
                if reply {
                    self.conn.reply_method_return(message.serial, sender, Vec::new())?;
                }
                Ok(Request::from_method(member))
            }
            Some(PLAYER_IFACE) if matches!(member, "Seek" | "SetPosition" | "OpenUri") => {
                if reply {
                    self.conn.reply_error(message.serial, sender, "org.freedesktop.DBus.Error.NotSupported", "not supported")?;
                }
                Ok(None)
            }
            Some(PROPERTIES_IFACE) if member == "GetAll" => {
                if reply {
                    let all = Value::Array("{sv}".into(), properties(&self.track).into_iter().map(entry).collect());
                    self.conn.reply_method_return(message.serial, sender, vec![all])?;
                }
                Ok(None)
            }
            Some(PROPERTIES_IFACE) if member == "Get" => {
                let name = message.body.get(1).and_then(Value::as_str).unwrap_or_default();
                let value = properties(&self.track).into_iter().find(|(key, _)| *key == name).map(|(_, value)| value);
                if reply {
                    match value {
                        Some(value) => self.conn.reply_method_return(message.serial, sender, vec![Value::Variant(Box::new(value))])?,
                        None => self.conn.reply_error(
                            message.serial,
                            sender,
                            "org.freedesktop.DBus.Error.UnknownProperty",
                            &format!("no property {name}"),
                        )?,
                    }
                }
                Ok(None)
            }
            _ => {
                if reply {
                    self.conn.reply_error(message.serial, sender, "org.freedesktop.DBus.Error.UnknownMethod", &format!("no method {member}"))?;
                }
                Ok(None)
            }
        }
    }
}

/// The position moves all the time; devices hear of it with other changes.
fn same_except_position(a: &Track, b: &Track) -> bool {
    Track { position: 0.0, ..a.clone() } == Track { position: 0.0, ..b.clone() }
}

fn entry((key, value): (&'static str, Value)) -> Value {
    Value::DictEntry(Box::new(Value::String(key.into())), Box::new(Value::Variant(Box::new(value))))
}

fn micros(seconds: f64) -> i64 {
    (seconds.max(0.0) * 1_000_000.0).round() as i64
}

/// The MPRIS player properties for TRACK.
pub fn properties(track: &Track) -> Vec<(&'static str, Value)> {
    let status = match track.state {
        State::Playing => "Playing",
        State::Paused => "Paused",
        State::Stopped => "Stopped",
    };
    let mut metadata = vec![("mpris:trackid", Value::ObjectPath(format!("{PLAYER_PATH}/track")))];
    if !track.title.is_empty() {
        metadata.push(("xesam:title", Value::String(track.title.clone())));
    }
    if !track.artist.is_empty() {
        metadata.push(("xesam:artist", Value::Array("s".into(), vec![Value::String(track.artist.clone())])));
    }
    if !track.album.is_empty() {
        metadata.push(("xesam:album", Value::String(track.album.clone())));
    }
    if let Some(duration) = track.duration.filter(|d| *d > 0.0) {
        metadata.push(("mpris:length", Value::Int64(micros(duration))));
    }
    let can = |word: &str| Value::Bool(track.commands.has(word));
    vec![
        ("PlaybackStatus", Value::String(status.into())),
        ("LoopStatus", Value::String("None".into())),
        ("Shuffle", Value::Bool(false)),
        ("Rate", Value::Double(1.0)),
        ("Position", Value::Int64(micros(track.position))),
        ("Metadata", Value::Array("{sv}".into(), metadata.into_iter().map(entry).collect())),
        ("Identity", Value::String("Gizlet OS".into())),
        ("CanControl", Value::Bool(track.commands.0 != 0)),
        ("CanPlay", can("play")),
        ("CanPause", can("pause")),
        ("CanGoNext", can("next")),
        ("CanGoPrevious", can("previous")),
        ("CanSeek", Value::Bool(false)),
    ]
}

/// The adapters in a GetManagedObjects answer: the objects with `org.bluez.Media1`.
fn media_adapters(objects: Option<&Value>) -> Vec<String> {
    let Some(objects) = objects.and_then(Value::as_dict_entries) else { return Vec::new() };
    let mut adapters: Vec<String> = objects
        .into_iter()
        .filter(|(_, ifaces)| {
            ifaces.as_dict_entries().is_some_and(|ifaces| ifaces.iter().any(|(name, _)| name.as_str() == Some(MEDIA_IFACE)))
        })
        .filter_map(|(path, _)| path.as_str().map(str::to_owned))
        .collect();
    adapters.sort();
    adapters
}

#[cfg(test)]
mod tests {
    use super::*;
    use gizlet_base::dbus::{decode_message, encode_message, parse_frame_sizes};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    /// The bus's side of one connection.
    struct Bus {
        sock: UnixStream,
        buf: Vec<u8>,
        serial: u32,
    }

    impl Bus {
        fn line(&mut self) -> String {
            let mut chunk = [0u8; 256];
            loop {
                if let Some(pos) = self.buf.windows(2).position(|w| w == b"\r\n") {
                    let line: Vec<u8> = self.buf.drain(..pos + 2).collect();
                    return String::from_utf8_lossy(&line[..pos]).into_owned();
                }
                let n = self.sock.read(&mut chunk).unwrap();
                assert!(n > 0, "the client hung up");
                self.buf.extend_from_slice(&chunk[..n]);
            }
        }

        fn read(&mut self) -> Message {
            let mut chunk = [0u8; 4096];
            loop {
                if let Some((total, _)) = parse_frame_sizes(&self.buf).unwrap() {
                    if self.buf.len() >= total {
                        let frame: Vec<u8> = self.buf.drain(..total).collect();
                        return decode_message(&frame, Vec::new()).unwrap();
                    }
                }
                let n = self.sock.read(&mut chunk).unwrap();
                assert!(n > 0, "the client hung up");
                self.buf.extend_from_slice(&chunk[..n]);
            }
        }

        fn send(&mut self, kind: MsgType, path: Option<&str>, iface: Option<&str>, member: Option<&str>, error: Option<&str>, reply_to: Option<u32>, body: &[Value]) -> u32 {
            self.serial += 1;
            let bytes = encode_message(kind, 0, self.serial, path, iface, member, error, reply_to, Some(":1.7"), body, 0).unwrap();
            self.sock.write_all(&bytes).unwrap();
            self.serial
        }

        fn reply(&mut self, to: &Message, body: &[Value]) {
            self.send(MsgType::MethodReturn, None, None, None, None, Some(to.serial), body);
        }
    }

    fn dict(entries: Vec<(&str, Value)>) -> Value {
        Value::Array(
            "{sa{sv}}".into(),
            entries.into_iter().map(|(k, v)| Value::DictEntry(Box::new(Value::String(k.into())), Box::new(v))).collect(),
        )
    }

    fn objects(paths: &[(&str, &[&str])]) -> Value {
        Value::Array(
            "{oa{sa{sv}}}".into(),
            paths
                .iter()
                .map(|(path, ifaces)| {
                    let ifaces = dict(ifaces.iter().map(|i| (*i, Value::Array("{sv}".into(), Vec::new()))).collect());
                    Value::DictEntry(Box::new(Value::ObjectPath((*path).into())), Box::new(ifaces))
                })
                .collect(),
        )
    }

    fn property<'a>(body: &'a Value, key: &str) -> Option<&'a Value> {
        body.dict_get(key)
    }

    #[test]
    fn registers_on_each_adapter_shows_the_track_and_passes_buttons_on() {
        let (client, server) = UnixStream::pair().unwrap();
        let bus = std::thread::spawn(move || {
            let mut bus = Bus { sock: server, buf: Vec::new(), serial: 100 };
            let mut zero = [0u8; 1];
            bus.sock.read_exact(&mut zero).unwrap();
            assert!(bus.line().starts_with("AUTH EXTERNAL"));
            bus.sock.write_all(b"OK 0123456789abcdef\r\n").unwrap();
            assert_eq!(bus.line(), "BEGIN");
            let hello = bus.read();
            bus.reply(&hello, &[Value::String(":1.9".into())]);
            for _ in 0..2 {
                let add_match = bus.read();
                assert_eq!(add_match.member.as_deref(), Some("AddMatch"));
                bus.reply(&add_match, &[]);
            }
            // Bluetooth is off: the call does not start it.
            let scan = bus.read();
            assert_eq!(scan.member.as_deref(), Some("GetManagedObjects"));
            assert_eq!(scan.flags & NO_AUTO_START, NO_AUTO_START, "asking BlueZ never starts it");
            bus.send(MsgType::Error, None, None, None, Some("org.freedesktop.DBus.Error.ServiceUnknown"), Some(scan.serial), &[Value::String("not running".into())]);

            // Bluetooth starts.
            bus.send(MsgType::Signal, Some("/org/freedesktop/DBus"), Some("org.freedesktop.DBus"), Some("NameOwnerChanged"), None, None,
                &[Value::String(BLUEZ.into()), Value::String(String::new()), Value::String(":1.7".into())]);
            let scan = bus.read();
            assert_eq!(scan.member.as_deref(), Some("GetManagedObjects"));
            bus.reply(&scan, &[objects(&[("/org/bluez", &["org.bluez.AgentManager1"]), ("/org/bluez/hci0", &["org.bluez.Adapter1", MEDIA_IFACE])])]);
            let register = bus.read();
            assert_eq!((register.path.as_deref(), register.member.as_deref()), (Some("/org/bluez/hci0"), Some("RegisterPlayer")));
            assert_eq!(register.body[0], Value::ObjectPath(PLAYER_PATH.into()));
            assert_eq!(register.flags & NO_AUTO_START, NO_AUTO_START);
            assert_eq!(property(&register.body[1], "PlaybackStatus").and_then(Value::as_str), Some("Stopped"));
            bus.reply(&register, &[]);

            // A second adapter comes, whose player an earlier run left.
            let added = dict(vec![(MEDIA_IFACE, Value::Array("{sv}".into(), Vec::new()))]);
            bus.send(MsgType::Signal, Some("/"), Some(OBJECT_MANAGER_IFACE), Some("InterfacesAdded"), None, None, &[Value::ObjectPath("/org/bluez/hci1".into()), added]);
            let register = bus.read();
            assert_eq!(register.path.as_deref(), Some("/org/bluez/hci1"));
            bus.send(MsgType::Error, None, None, None, Some("org.bluez.Error.AlreadyExists"), Some(register.serial), &[Value::String("Already Exists".into())]);

            // BlueZ reading the player, and the headphones' buttons.
            let serial = bus.send(MsgType::MethodCall, Some(PLAYER_PATH), Some(PROPERTIES_IFACE), Some("Get"), None, None, &[Value::String(PLAYER_IFACE.into()), Value::String("CanGoNext".into())]);
            let answer = bus.read();
            assert_eq!(answer.reply_serial, Some(serial));
            assert_eq!(answer.body[0].as_bool(), Some(false), "no session yet");
            for member in ["PlayPause", "Next"] {
                let serial = bus.send(MsgType::MethodCall, Some(PLAYER_PATH), Some(PLAYER_IFACE), Some(member), None, None, &[]);
                let answer = bus.read();
                assert_eq!((answer.msg_type, answer.reply_serial), (MsgType::MethodReturn, Some(serial)));
            }

            // The session changes: one signal for both adapters.
            let changed = bus.read();
            assert_eq!((changed.msg_type, changed.member.as_deref()), (MsgType::Signal, Some("PropertiesChanged")));
            assert_eq!(changed.path.as_deref(), Some(PLAYER_PATH));
            let props = &changed.body[1];
            assert_eq!(property(props, "PlaybackStatus").and_then(Value::as_str), Some("Playing"));
            assert_eq!(property(props, "CanGoNext").and_then(Value::as_bool), Some(true));
            let metadata = property(props, "Metadata").unwrap();
            assert_eq!(metadata.dict_get("xesam:title").and_then(Value::as_str), Some("深夜新闻"));
            assert!(metadata.dict_get("mpris:length").is_none(), "a live stream has no length");

            // bluetoothd restarts: the player is registered again.
            bus.send(MsgType::Signal, Some("/org/freedesktop/DBus"), Some("org.freedesktop.DBus"), Some("NameOwnerChanged"), None, None,
                &[Value::String(BLUEZ.into()), Value::String(":1.7".into()), Value::String(":1.8".into())]);
            let scan = bus.read();
            assert_eq!(scan.member.as_deref(), Some("GetManagedObjects"));
            bus.reply(&scan, &[objects(&[("/org/bluez/hci0", &[MEDIA_IFACE])])]);
            let register = bus.read();
            assert_eq!(register.path.as_deref(), Some("/org/bluez/hci0"));
            assert_eq!(property(&register.body[1], "PlaybackStatus").and_then(Value::as_str), Some("Playing"));
            bus.reply(&register, &[]);
            bus
        });

        let conn = Connection::from_stream(client, false).unwrap();
        let mut player = Player::with_connection(conn).unwrap();
        let mut requests = Vec::new();
        let until = |player: &mut Player, requests: &mut Vec<Request>, done: &dyn Fn(&Player, &[Request]) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done(player, requests) {
                assert!(Instant::now() < deadline, "timed out");
                if player.conn.poll_readable(50).unwrap() {
                    requests.extend(player.read().unwrap());
                }
            }
        };
        until(&mut player, &mut requests, &|p, r| p.adapters.len() == 2 && r.len() == 2 && p.pending.is_empty());
        let mut adapters: Vec<&str> = player.adapters().collect();
        adapters.sort();
        assert_eq!(adapters, ["/org/bluez/hci0", "/org/bluez/hci1"]);
        assert_eq!(requests, [Request::Toggle, Request::Command(Command::Next)]);

        let track = Track {
            title: "深夜新闻".into(),
            artist: "新闻频道".into(),
            duration: Some(0.0),
            state: State::Playing,
            commands: Commands::parse("play pause next previous"),
            ..Track::default()
        };
        player.show(track.clone()).unwrap();
        // Only the position moved: nothing is sent.
        player.show(Track { position: 12.0, ..track }).unwrap();
        until(&mut player, &mut requests, &|p, _| p.adapters.len() == 1 && p.pending.is_empty() && !p.adapters.contains("/org/bluez/hci1") && p.adapters.contains("/org/bluez/hci0"));
        let bus = bus.join().unwrap();
        drop(bus);
    }

    #[test]
    fn a_session_with_a_length_reports_it_in_microseconds() {
        let track = Track { title: "Song".into(), duration: Some(201.5), position: 3.25, state: State::Paused, ..Track::default() };
        let props = properties(&track);
        let get = |key: &str| props.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get("PlaybackStatus"), Value::String("Paused".into()));
        assert_eq!(get("Position"), Value::Int64(3_250_000));
        assert_eq!(get("Metadata").dict_get("mpris:length"), Some(&Value::Int64(201_500_000)));
        assert_eq!(get("CanControl"), Value::Bool(false), "a session without commands cannot be controlled");
    }
}
