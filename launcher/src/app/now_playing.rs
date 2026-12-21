//! Background audio in the Launcher: the Now Playing state the system UI
//! service reports, the dock's Now Playing button and the Now Playing page.
//! `ui::now_playing` draws them; on platforms without Unix sockets
//! `no_now_playing.rs` stands in and nothing plays in the background.

use super::{App, HomeButton, HomeRow, Page};
use crate::i18n::T;
use crate::input::{Action, Input};
use gizlet_launcher::system_ui::client::{self, NowPlaying, Session, Watch};
use gizlet_launcher::system_ui::proto::{Command, ControlLine};
use rayui::platform::sound::Sfx;
use std::time::Instant;

/// How long after the Launcher starts its first Now Playing state may still
/// say that the app it launched went to the background.
const RETURN_WAIT_SECONDS: f64 = 3.0;
/// Steps per second of the equalizers while something plays: the Launcher
/// draws a frame for each, not 60 a second.
pub const BEAT_HZ: f64 = 8.0;
/// How far Left and Right seek on the progress bar, in seconds.
const SEEK_SECONDS: f64 = 10.0;
/// How much Left and Right change the music volume.
const VOLUME_STEP: i32 = 5;

/// A row of the Now Playing page, top to bottom; `List` is the right column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Sources,
    Progress,
    Controls,
    Volume,
    Actions,
    List,
}

/// A playback button, shown only when the session accepts what it sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Previous,
    PlayPause,
    Next,
    Stop,
}

impl Control {
    const ALL: [Control; 4] = [Control::Previous, Control::PlayPause, Control::Next, Control::Stop];

    fn accepted(self, session: &Session) -> bool {
        match self {
            Control::Previous => session.accepts("previous"),
            Control::PlayPause => session.accepts("play") || session.accepts("pause"),
            Control::Next => session.accepts("next"),
            Control::Stop => session.accepts("stop"),
        }
    }

    fn command(self, session: &Session) -> Command {
        match self {
            Control::Previous => Command::Previous,
            Control::PlayPause => session.toggle(),
            Control::Next => Command::Next,
            Control::Stop => Command::Stop,
        }
    }
}

/// The playback buttons SESSION shows, left to right.
pub fn controls(session: &Session) -> Vec<Control> {
    Control::ALL.into_iter().filter(|control| control.accepted(session)).collect()
}

/// Left and Right seek on the progress bar: the session has a length and accepts `seek`.
pub fn seekable(session: &Session) -> bool {
    session.duration.is_some_and(|d| d > 0.0) && session.accepts("seek")
}

/// The items of the list, when the app reported one.
pub fn list_items(session: &Session) -> &[(String, String)] {
    session.list.as_ref().map_or(&[], |list| list.items.as_slice())
}

/// The list's items can be chosen: there is a list and the session accepts `skipto`.
pub fn list_selectable(session: &Session) -> bool {
    !list_items(session).is_empty() && session.accepts("skipto")
}

/// An app in the background has Open and Close; a service has neither.
pub fn has_actions(session: &Session) -> bool {
    session.background && !session.is_service()
}

/// What the Launcher keeps for background audio.
pub struct NowPlayingUi {
    pub watch: Watch,
    /// Session IDs in the order they first showed, which the source chips
    /// keep whichever plays.
    order: Vec<String>,
    /// The session the page shows: the current one when it opened, or a chip chosen since.
    pub shown: String,
    pub row: Row,
    /// The focused chip, button or action in `row`.
    pub index: usize,
    /// The focused list item.
    pub item: usize,
    /// Where Left goes back to from the list.
    back: (Row, usize),
    /// The app the Launcher handed the screen to before it last quit, until
    /// the first state shows whether it went to the background.
    returning: Option<String>,
    /// The equalizers' step, advanced [`BEAT_HZ`] times a second while something plays.
    pub beat: u64,
    /// Monotonic counter bumped whenever the shown source changes, so `ui::now_playing`
    /// resets the queue scroll position (`np_list_y = 0.0`).
    pub source_seq: u64,
}

impl NowPlayingUi {
    /// The system UI service's state on Gizlet OS; two made-up sessions with
    /// `GIZLET_FAKE_DEVICES=1` or on a computer; none in tests.
    pub fn start() -> Self {
        let fake = !cfg!(feature = "gizlet-os") || std::env::var("GIZLET_FAKE_DEVICES").is_ok_and(|v| v == "1");
        let watch = if cfg!(test) {
            Watch::fake(NowPlaying::default())
        } else if fake {
            let mode = std::env::var("GIZLET_FAKE_NOW_PLAYING").unwrap_or_default();
            let state = match mode.as_str() {
                "none" => NowPlaying::default(),
                "single_live" => {
                    let mut st = client::fake_now_playing();
                    st.sessions.retain(Session::live);
                    st.background = st.sessions.first().map(|s| s.id.clone());
                    st
                }
                "single_track" => {
                    let mut st = client::fake_now_playing();
                    if let Some(mut tr) = st.sessions.into_iter().find(|s| !s.live()) {
                        tr.id = "io.gizlet.audiofilus".into();
                        tr.source = "app".into();
                        tr.background = true;
                        tr.state = "playing".into();
                        tr.volume = 70;
                        st.sessions = vec![tr];
                        st.background = Some("io.gizlet.audiofilus".into());
                    } else {
                        st.sessions = Vec::new();
                        st.background = None;
                    }
                    st
                }
                _ => client::fake_now_playing(),
            };
            Watch::fake(state)
        } else {
            Watch::new()
        };
        Self::with(watch)
    }

    pub fn with(watch: Watch) -> Self {
        let order = watch.now.sessions.iter().map(|s| s.id.clone()).collect();
        NowPlayingUi {
            watch,
            order,
            shown: String::new(),
            row: Row::Controls,
            index: 0,
            item: 0,
            back: (Row::Controls, 0),
            returning: None,
            beat: 0,
            source_seq: 0,
        }
    }

    /// Keeps the order sessions first showed in: the service sends the current one first.
    fn track_order(&mut self) {
        let sessions = &self.watch.now.sessions;
        self.order.retain(|id| sessions.iter().any(|s| s.id == *id));
        for session in sessions {
            if !self.order.contains(&session.id) {
                self.order.push(session.id.clone());
            }
        }
    }

    /// Shows a change the Launcher asked for at once, before the service reports it.
    fn change(&mut self, id: &str, change: impl FnOnce(&mut Session)) {
        // Positions as of now, as `received` moves on.
        let positions: Vec<Option<f64>> = self.watch.now.sessions.iter().map(|s| self.watch.position(s)).collect();
        for (session, position) in self.watch.now.sessions.iter_mut().zip(positions) {
            session.position = position;
        }
        self.watch.received = Instant::now();
        if let Some(session) = self.watch.now.sessions.iter_mut().find(|s| s.id == id) {
            change(session);
        }
    }
}

impl App {
    /// The current session, which the dock's Now Playing button shows; none in kids mode.
    pub fn now_playing_current(&self) -> Option<&Session> {
        if self.kids {
            return None;
        }
        self.now_playing.watch.now.current()
    }

    pub fn now_playing_shown(&self) -> bool {
        self.now_playing_current().is_some()
    }

    pub fn now_playing_is_playing(&self) -> bool {
        !self.kids && self.now_playing.watch.now.sessions.iter().any(Session::playing)
    }

    pub fn now_playing_in_list(&self) -> bool {
        self.now_playing.row == Row::List
    }

    pub fn now_playing_volume(&self) -> f32 {
        self.now_playing_current().map_or(1.0, |s| f32::from(s.volume) / 100.0)
    }

    pub fn adjust_now_playing_volume(&mut self, delta: i32) {
        let Some(session) = self.now_playing_current().cloned() else { return };
        let volume = (i32::from(session.volume) + delta).clamp(0, 100) as u8;
        if volume != session.volume {
            self.now_playing.watch.send(&ControlLine::Volume(session.id.clone(), volume));
            self.now_playing.change(&session.id, |s| s.volume = volume);
            self.revision += 1;
            self.ui_sound_at(Sfx::Volume, -0.5);
        }
    }

    pub fn switch_now_playing_source(&mut self, delta: i32) {
        let ids: Vec<String> = self.now_playing_sources().iter().map(|s| s.id.clone()).collect();
        if ids.len() < 2 {
            return;
        }
        let at = ids.iter().position(|id| *id == self.now_playing.shown).unwrap_or(0) as i32;
        let next = (at + delta).rem_euclid(ids.len() as i32) as usize;
        self.now_playing.shown = ids[next].clone();
        self.now_playing.source_seq = self.now_playing.source_seq.wrapping_add(1);
        if self.now_playing.row == Row::Sources {
            self.now_playing.index = next;
        }
        self.now_playing.item = self.now_playing_session().and_then(|s| s.current).unwrap_or(0);
        self.refocus_now_playing();
        self.revision += 1;
        self.ui_sound_at(Sfx::Tab, delta.signum() as f32 * 0.45);
    }

    /// Whether the system UI service has said what plays: until then, nothing playing may only
    /// mean not heard yet.
    pub(super) fn now_playing_heard(&self) -> bool {
        self.now_playing.watch.heard()
    }

    /// Every session that plays or is paused, in the order they first showed: the source chips.
    pub fn now_playing_sources(&self) -> Vec<&Session> {
        let now = &self.now_playing.watch.now;
        self.now_playing.order.iter().filter_map(|id| now.session(id)).collect()
    }

    /// The session the page shows.
    pub fn now_playing_session(&self) -> Option<&Session> {
        self.now_playing.watch.now.session(&self.now_playing.shown)
    }

    /// The position of SESSION now, advanced while it plays.
    pub fn now_playing_position(&self, session: &Session) -> Option<f64> {
        self.now_playing.watch.position(session)
    }

    /// The page's left rows that take the focus, top to bottom.
    pub fn now_playing_rows(&self) -> Vec<Row> {
        let Some(session) = self.now_playing_session() else { return Vec::new() };
        let mut rows = Vec::new();
        if self.now_playing_sources().len() > 1 {
            rows.push(Row::Sources);
        }
        if seekable(session) {
            rows.push(Row::Progress);
        }
        if !controls(session).is_empty() {
            rows.push(Row::Controls);
        }
        if has_actions(session) {
            rows.push(Row::Actions);
        }
        rows
    }

    /// The name of app or service ID as shown; its ID when it is not installed.
    pub fn package_name(&self, id: &str) -> String {
        self.installed_package(id)
            .map_or_else(|| id.to_string(), |package| package.manifest.name_for(self.lang_code()).to_string())
    }

    /// Reads what the service sent, keeping the dock's and the page's focus
    /// on what it was on. Once a frame, before the input.
    pub(super) fn update_now_playing(&mut self, input: &Input) {
        self.now_playing.watch.set_kids(self.kids);
        if !input.pressed.is_empty() {
            // The player moved on before the state came.
            self.now_playing.returning = None;
        }
        let focused = self.dock_button();
        if self.now_playing.watch.poll() {
            self.revision += 1;
            self.now_playing.track_order();
            if !self.kids {
                self.focus_dock(focused);
            }
            // Back from the FN menu's "回主页，继续播放": the app the Launcher
            // launched last plays in the background.
            if let Some(id) = self.now_playing.returning.take() {
                let back = self.now_playing.watch.now.background.as_deref() == Some(id.as_str());
                if back && self.now_playing_shown() && self.pages.first() == Some(&Page::Home) {
                    self.pages.truncate(1);
                    self.home_row = HomeRow::Buttons;
                    self.focus_dock(HomeButton::NowPlaying);
                }
            }
            if self.page() == Page::NowPlaying {
                self.refocus_now_playing();
            }
        } else if self.time > RETURN_WAIT_SECONDS {
            self.now_playing.returning = None;
        }
        let playing = if matches!(self.redesign.drawer, super::Drawer::Nav | super::Drawer::Quick) {
            self.now_playing_is_playing()
        } else {
            match self.page() {
                Page::Home => self.now_playing_current().is_some_and(Session::playing),
                Page::NowPlaying => self.now_playing.watch.now.sessions.iter().any(Session::playing),
                _ => false,
            }
        };
        if playing {
            let beat = (self.time * BEAT_HZ) as u64;
            if beat != self.now_playing.beat {
                self.now_playing.beat = beat;
                self.revision += 1;
            }
        }
    }

    /// Remembers the app launched before the Launcher last quit, from its saved return page.
    pub(super) fn expect_return(&mut self, launched: Option<String>) {
        self.now_playing.returning = launched.filter(|_| !self.kids);
    }

    /// The dock's Now Playing button: the page shows the current session, the focus on ⏯.
    pub(super) fn open_now_playing(&mut self) {
        let Some(id) = self.now_playing_current().map(|session| session.id.clone()) else { return };
        self.show_session(id);
        self.pages.truncate(1);
        self.push(Page::NowPlaying);
    }

    /// Back to Home, on the dock's Now Playing button while there is one.
    fn close_now_playing(&mut self) {
        if self.page() == Page::NowPlaying {
            self.pages.pop();
        }
        self.home_row = HomeRow::Buttons;
        self.focus_dock(HomeButton::NowPlaying);
    }

    /// Shows the session of ID with the focus on its ⏯.
    fn show_session(&mut self, id: String) {
        if self.now_playing.shown != id {
            self.now_playing.source_seq = self.now_playing.source_seq.wrapping_add(1);
        }
        self.now_playing.shown = id;
        self.now_playing.item = self.now_playing_session().and_then(|session| session.current).unwrap_or(0);
        (self.now_playing.row, self.now_playing.index) = self.now_playing_start();
    }

    /// Where the focus starts: ⏯, else the first playback button, else the first available row.
    fn now_playing_start(&self) -> (Row, usize) {
        let buttons = self.now_playing_session().map(controls).unwrap_or_default();
        if !buttons.is_empty() {
            return (Row::Controls, buttons.iter().position(|b| *b == Control::PlayPause).unwrap_or(0));
        }
        if let Some(first) = self.now_playing_rows().into_iter().next() {
            (first, 0)
        } else {
            (Row::Controls, 0)
        }
    }

    /// How many places Left and Right move between in ROW.
    fn now_playing_count(&self, row: Row) -> usize {
        match row {
            Row::Sources => self.now_playing_sources().len(),
            Row::Controls => self.now_playing_session().map_or(0, |session| controls(session).len()),
            Row::Actions => 2,
            Row::Progress | Row::Volume | Row::List => 1,
        }
    }

    /// Where the focus lands in ROW from above or below.
    fn now_playing_entry(&self, row: Row) -> usize {
        match row {
            Row::Sources => self.now_playing_sources().iter().position(|s| s.id == self.now_playing.shown).unwrap_or(0),
            Row::Controls => self.now_playing_start().1,
            _ => 0,
        }
    }

    /// After the sessions changed: the session shown, else the current one,
    /// else Home; and the focus somewhere that is still there.
    fn refocus_now_playing(&mut self) {
        if self.now_playing_session().is_none() {
            match self.now_playing_current().map(|session| session.id.clone()) {
                Some(id) => self.show_session(id),
                None => {
                    self.close_now_playing();
                    return;
                }
            }
        }
        let Some(session) = self.now_playing_session() else { return };
        let items = list_items(session).len();
        let selectable = list_selectable(session);
        let rows = self.now_playing_rows();
        let mut place = (self.now_playing.row, self.now_playing.index);
        if place.0 == Row::List && !selectable {
            place = self.now_playing.back;
        }
        if place.0 != Row::List && !rows.contains(&place.0) {
            place = self.now_playing_start();
        }
        place.1 = match place.0 {
            Row::Sources => self.now_playing_entry(Row::Sources),
            row => place.1.min(self.now_playing_count(row).saturating_sub(1)),
        };
        (self.now_playing.row, self.now_playing.index) = place;
        self.now_playing.item = self.now_playing.item.min(items.saturating_sub(1));
    }

    pub(super) fn now_playing_input(&mut self, input: &Input) {
        for &action in &input.pressed {
            if action == Action::B {
                if self.now_playing.row == Row::List {
                    (self.now_playing.row, self.now_playing.index) = self.now_playing.back;
                    self.revision += 1;
                    self.ui_sound_at(Sfx::Move, -0.4);
                    continue;
                }
                self.close_now_playing();
                return;
            }
            if matches!(action, Action::L2 | Action::R2) {
                self.switch_now_playing_source(if action == Action::L2 { -1 } else { 1 });
                continue;
            }
            let Some(session) = self.now_playing_session().cloned() else { return };
            let (row, index) = (self.now_playing.row, self.now_playing.index);
            let items = list_items(&session).len();
            match (row, action) {
                (Row::List, Action::Up) => {
                    if self.now_playing.item == 0 && !self.kids {
                        self.enter_top_nav_focus();
                        return;
                    }
                    self.now_playing.item = self.now_playing.item.saturating_sub(1);
                }
                (Row::List, Action::Down) => self.now_playing.item = (self.now_playing.item + 1).min(items.saturating_sub(1)),
                (Row::List, Action::Left) => (self.now_playing.row, self.now_playing.index) = self.now_playing.back,
                (Row::List, Action::A) => self.now_playing_command(&session.id, Command::SkipTo(self.now_playing.item)),
                (Row::List, _) => {}
                (_, Action::Up | Action::Down) => {
                    let rows = self.now_playing_rows();
                    if rows.is_empty() {
                        if action == Action::Up && !self.kids {
                            self.enter_top_nav_focus();
                            return;
                        }
                        continue;
                    }
                    let at = rows.iter().position(|r| *r == row).unwrap_or(0);
                    if action == Action::Up && at == 0 && !self.kids {
                        self.enter_top_nav_focus();
                        return;
                    }
                    let next = if action == Action::Up { at.saturating_sub(1) } else { (at + 1).min(rows.len() - 1) };
                    if rows[next] != row {
                        self.now_playing.row = rows[next];
                        self.now_playing.index = self.now_playing_entry(rows[next]);
                    }
                }
                (Row::Sources, Action::Left | Action::Right) => {
                    let ids: Vec<String> = self.now_playing_sources().iter().map(|s| s.id.clone()).collect();
                    let at = ids.iter().position(|id| *id == session.id).unwrap_or(0);
                    if action == Action::Right && at + 1 >= ids.len() && list_selectable(&session) {
                        // Right past the last source chip enters the queue/channel list.
                        self.now_playing.back = (row, index);
                        self.now_playing.row = Row::List;
                        self.now_playing.item = session.current.unwrap_or(0).min(items.saturating_sub(1));
                        self.revision += 1;
                        self.ui_sound_at(Sfx::Move, 0.4);
                    } else {
                        let next = if action == Action::Left { at.saturating_sub(1) } else { (at + 1).min(ids.len() - 1) };
                        if next != at {
                            // Another chip changes only what the page shows; the current session stays.
                            self.now_playing.shown = ids[next].clone();
                            self.now_playing.source_seq = self.now_playing.source_seq.wrapping_add(1);
                            self.now_playing.index = next;
                            self.now_playing.item = self.now_playing_session().and_then(|s| s.current).unwrap_or(0);
                            self.refocus_now_playing();
                            self.revision += 1;
                            self.ui_sound_at(Sfx::Move, if action == Action::Left { -0.35 } else { 0.35 });
                        }
                    }
                }
                (Row::Progress, Action::Left | Action::Right) => {
                    let position = self.now_playing_position(&session).unwrap_or(0.0);
                    let duration = session.duration.unwrap_or(0.0);
                    if action == Action::Right
                        && list_selectable(&session)
                        && (position >= (duration - 0.05).max(0.0)
                            || (controls(&session).is_empty() && !has_actions(&session)))
                    {
                        self.now_playing.back = (row, index);
                        self.now_playing.row = Row::List;
                        self.now_playing.item = session.current.unwrap_or(0).min(items.saturating_sub(1));
                        self.revision += 1;
                        self.ui_sound_at(Sfx::Move, 0.4);
                    } else {
                        let step = if action == Action::Left { -SEEK_SECONDS } else { SEEK_SECONDS };
                        let target = (position + step).clamp(0.0, duration);
                        self.now_playing.watch.command(&session.id, Command::Seek(target));
                        self.now_playing.change(&session.id, |s| s.position = Some(target));
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    }
                }
                (Row::Volume, Action::Left | Action::Right) => {
                    let step = if action == Action::Left { -VOLUME_STEP } else { VOLUME_STEP };
                    let volume = (i32::from(session.volume) + step).clamp(0, 100) as u8;
                    if volume != session.volume {
                        self.now_playing.watch.send(&ControlLine::Volume(session.id.clone(), volume));
                        self.now_playing.change(&session.id, |s| s.volume = volume);
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    }
                }
                (Row::Controls | Row::Actions, Action::Left) => self.now_playing.index = index.saturating_sub(1),
                (Row::Controls | Row::Actions, Action::Right) => {
                    if index + 1 < self.now_playing_count(row) {
                        self.now_playing.index = index + 1;
                    } else if list_selectable(&session) {
                        // Right of the last button: into the list, on what plays.
                        self.now_playing.back = (row, index);
                        self.now_playing.row = Row::List;
                        self.now_playing.item = session.current.unwrap_or(0).min(items.saturating_sub(1));
                    }
                }
                (Row::Controls, Action::A) => {
                    if let Some(control) = controls(&session).get(index) {
                        let command = control.command(&session);
                        if session.accepts(command.word()) {
                            self.now_playing_command(&session.id, command);
                        }
                    }
                }
                (Row::Actions, Action::A) if index == 0 => self.launch(&session.id),
                (Row::Actions, Action::A) => {
                    self.now_playing.watch.send(&ControlLine::Close(session.id.clone()));
                    self.ui_sound(Sfx::Confirm);
                    if self.now_playing_sources().len() <= 1 {
                        self.now_playing.watch.now.sessions.retain(|s| s.id != session.id);
                        self.now_playing.track_order();
                        self.close_now_playing();
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    fn now_playing_command(&mut self, id: &str, command: Command) {
        self.now_playing.watch.command(id, command);
        self.ui_sound(Sfx::Confirm);
    }

    /// The page's focus, to hear it move.
    pub(super) fn now_playing_place(&self) -> Option<(usize, usize, usize)> {
        (self.page() == Page::NowPlaying).then_some((self.now_playing.row as usize, self.now_playing.index, self.now_playing.item))
    }

    /// Before a heavy app starts the supervisor ends the app in the background: say so.
    pub(super) fn heavy_launch(&mut self, id: &str) {
        let Some(background) = self.now_playing.watch.now.background.clone().filter(|bg| bg != id) else { return };
        let name = self.package_name(&background);
        self.toast(T::BackgroundStopped.fmt(self.lang(), &[&name]));
    }

    /// Before switching profiles: the app in the background ends with the profile's services.
    pub(super) fn stop_background(&mut self) {
        self.now_playing.watch.send(&ControlLine::StopBackground);
    }

    /// Tells the system UI service to apply a new joystick RGB LED setting at once.
    pub(super) fn notify_rgb_leds(&mut self, cfg: gizlet_launcher::rgb_leds::RgbLedConfig) {
        self.now_playing.watch.send(&ControlLine::RgbLeds(cfg));
    }

    pub(super) fn notify_audio_tuning(&mut self, cfg: gizlet_launcher::audio_tuning::AudioTuning) {
        self.now_playing.watch.send(&ControlLine::AudioTuning(cfg));
    }
}
