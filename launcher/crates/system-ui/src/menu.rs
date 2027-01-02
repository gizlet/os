//! The FN system menu: which rows it has, where the focus is, and what a
//! button press does. Drawing is in [`super::draw`]; the service owns the
//! input and acts on the returned [`Action`].

// Only the Gizlet OS service drives the menu; desktop builds compile it for its tests.
#![cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]

use super::download::{Download, Foreground};
use gizlet_base::machine::BatteryLevel;
use gizlet_session::system_ui::proto::{Command, Commands};
use std::path::PathBuf;

/// The current media session, as the menu shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NowPlaying {
    /// The app or service's package ID.
    pub id: String,
    /// Its name, in the menu's language.
    pub app_name: String,
    pub title: String,
    /// The artist or other subtitle.
    pub subtitle: String,
    /// A cover to show, if the app gave one that exists.
    pub art: Option<PathBuf>,
    /// Peer UID of the app that supplied `art`, for access verification; `None` for trusted callers.
    pub art_uid: Option<u32>,
    /// The package's icon, shown when there is no cover.
    pub icon: Option<PathBuf>,
    pub playing: bool,
    /// The app is in the background (a service always is).
    pub background: bool,
    pub service: bool,
    /// The commands it accepts; only these buttons show.
    pub commands: Commands,
}

/// What the menu shows, gathered by the service each time it changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Context {
    /// The innermost foreground app's name; none on the Launcher.
    pub foreground: Option<String>,
    /// That app is the profile's launcher, which stands in for the built-in Launcher's home.
    pub launcher: bool,
    /// That app is a guarded Linux desktop session (`desktop_session = "guarded" | "container"`).
    pub desktop: bool,
    /// The apps in front, outermost first, without the profile's launcher.
    pub supervisors: Foreground,
    pub download: Option<Download>,
    /// 「回主页，继续播放」 is offered: the outermost foreground app declares
    /// background audio, its session plays, and the profile is not a child's.
    pub can_home: bool,
    /// 「返回主页」 is offered: an ordinary app sits on the active return stack (or nested
    /// supervisors exist), so quitting once returns to the caller rather than home.
    pub can_return_home: bool,
    pub now_playing: Option<NowPlaying>,
    /// The music volume of the now-playing app, 0–100.
    pub music_volume: u8,
    /// The system volume, 0–100; none without a mixer.
    pub volume: Option<u8>,
    pub muted: bool,
    /// The backlight, 0–100; none without one.
    pub brightness: Option<u8>,
    /// Simplified Chinese, or English.
    pub zh: bool,
    /// The time, as the Launcher's status bar shows it.
    pub clock: String,
    pub battery: Option<BatteryLevel>,
    /// The profile is a child's: the menu takes kids mode's colours.
    pub kids: bool,
    /// The Launcher's dark theme (the light one otherwise).
    pub dark: bool,
    /// The confirm button is the right one, as the Launcher's hints say.
    pub swap_ab: bool,
    /// Offer the per-app A/B & X/Y quick swap row (ordinary foreground app, non-kids, inputd live).
    pub can_app_swap: bool,
    /// Effective A/B swap state for the active foreground app.
    pub app_swap_ab: bool,
    /// Effective X/Y swap state for the active foreground app.
    pub app_swap_xy: bool,
    /// Offer the D-Pad <-> Left Stick toggle (on stickless handhelds or when active).
    pub can_dpad_stick: bool,
    /// Effective D-Pad <-> Left Stick emulation state (for active app or profile default).
    pub dpad_as_left_stick: bool,
    /// Offer the 「截屏」 row in the FN system menu (enabled on the handheld service).
    pub can_screenshot: bool,
    /// What the power row offers, left to right; none hides it. A child's
    /// profile is offered Sleep only.
    pub power: Vec<Power>,
    /// A system update that restarting or powering off would touch.
    pub update: Update,
}

/// Which tile is focused inside [`Row::AppSwap`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SwapTile {
    #[default]
    Ab,
    Xy,
}

/// A power action of the menu's bottom row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Power {
    /// Sleep at once, through gizlet-power, as the Launcher's Sleep does.
    Sleep,
    /// Restart, after asking and after the apps in front end.
    Restart,
    /// Power off, after asking and after the apps in front end.
    PowerOff,
}

/// The state of a system update, for the warnings before restarting or powering off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Update {
    #[default]
    None,
    /// Being written now (`/run/gizlet-ota.lock` is held): cutting power can break it.
    Installing,
    /// Staged (`device/ota/pending`): the next start installs it.
    Pending,
}

/// A row of the menu. They show in this order, each only when [`Context::rows`] says so.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Row {
    /// 继续: close the menu. With a foreground app.
    Continue,
    /// 截屏: capture a clean screenshot (using the 0 ms frozen frame when available).
    Screenshot,
    /// 回主页，继续播放. When [`Context::can_home`].
    Home,
    /// 退出〈app〉: end the innermost foreground app. With a foreground app.
    Exit,
    /// 返回主页: unwind every app return layer and go straight back to home. When [`Context::can_return_home`].
    ReturnHome,
    /// 按应用快捷互换 A/B 与 X/Y（双段开关）. When [`Context::can_app_swap`].
    AppSwap,
    /// 十字键模拟左摇杆: toggle D-pad -> Left Stick emulation on stickless handhelds.
    DpadStick,
    /// 正在播放: the session's cover, title and [`Button`]s. With a session.
    NowPlaying,
    /// 后台下载: the current download or the first visible queued job.
    Download,
    /// 整体音量. Always; disabled without a mixer.
    #[default]
    Volume,
    /// 屏幕亮度. Always; disabled without a backlight.
    Brightness,
    /// 音乐音量: the session app's own volume. With a session.
    MusicVolume,
    /// 休眠 · 重启 · 关机, kept at the bottom. When [`Context::power`] has any.
    Power,
}

/// A button of the now-playing row, in the order they show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    /// ⏮, when the app accepts `previous`.
    Previous,
    /// ⏯, when it accepts `play` or `pause`.
    PlayPause,
    /// ⏭, when it accepts `next`.
    Next,
    /// ⏹, when it accepts `stop`.
    Stop,
    /// 打开: on the Launcher, for an app (not a service) in the background.
    Open,
}

impl Context {
    /// The rows the menu has now, top to bottom.
    ///
    /// A profile's default home launcher (`self.launcher`) stands in for Home at
    /// the bottom of the session stack, so like the built-in Launcher it has no
    /// `Continue` or `Exit` row (unified for adult and kids profiles).
    pub fn rows(&self) -> Vec<Row> {
        let app = self.foreground.is_some() && !self.launcher;
        let session = self.now_playing.is_some();
        [
            (Row::Continue, app),
            (Row::Screenshot, self.can_screenshot),
            (Row::Home, self.can_home),
            (Row::Exit, app),
            (Row::ReturnHome, app && self.can_return_home),
            (Row::AppSwap, app && self.can_app_swap && !self.kids),
            (Row::DpadStick, self.can_dpad_stick),
            (Row::NowPlaying, session),
            (Row::Download, self.download.is_some()),
            (Row::Volume, true),
            (Row::Brightness, true),
            (Row::MusicVolume, session),
            (Row::Power, !self.power.is_empty()),
        ]
        .into_iter()
        .filter_map(|(row, shown)| shown.then_some(row))
        .collect()
    }

    /// The now-playing row's buttons, left to right; none without a session.
    pub fn buttons(&self) -> Vec<Button> {
        let Some(np) = &self.now_playing else { return Vec::new() };
        let has = |word| np.commands.has(word);
        [
            (Button::Previous, has("previous")),
            (Button::PlayPause, has("play") || has("pause")),
            (Button::Next, has("next")),
            (Button::Stop, has("stop")),
            (Button::Open, (self.foreground.is_none() || self.launcher) && np.background && !np.service),
        ]
        .into_iter()
        .filter_map(|(button, shown)| shown.then_some(button))
        .collect()
    }

    /// Start on Continue over an ordinary app, otherwise the first active row.
    fn first_row(&self) -> Row {
        if self.foreground.is_some() && !self.launcher {
            Row::Continue
        } else if self.now_playing.is_some() {
            Row::NowPlaying
        } else if self.download.is_some() {
            Row::Download
        } else {
            Row::Volume
        }
    }
}

/// A button, after the player's mapping (A/B swap and remaps applied).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Up,
    Down,
    Left,
    Right,
    A,
    B,
    X,
}

/// What a press asks the service to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Nothing changed.
    None,
    /// Only the menu's own state changed: draw it again.
    Redraw,
    /// Close the menu.
    Close,
    /// Save a screenshot (preferring the 0 ms pre-captured frame) and close the menu.
    Screenshot,
    /// Send the foreground app to the background and go home.
    Home,
    /// End the innermost foreground app.
    Exit,
    /// Unwind every foreground app return layer and return directly to home.
    ReturnHome,
    /// A media command for the now-playing session.
    Command(Command),
    /// Bring the now-playing app forward (on the Launcher, for an app in the background).
    Open,
    OpenDownload(String),
    CancelDownload(String),
    /// The now-playing app's music volume, 0–100.
    MusicVolume(u8),
    /// Change the system volume by this many 5 % steps.
    Volume(i8),
    /// Set the backlight, 0–100.
    Brightness(u8),
    /// Toggle per-app A/B swap for the foreground app in `gizlet-inputd`.
    ToggleAppSwapAb,
    /// Toggle per-app X/Y swap for the foreground app in `gizlet-inputd`.
    ToggleAppSwapXy,
    /// Toggle D-Pad as Left Stick mode in `gizlet-inputd`.
    ToggleDpadStick,
    /// Sleep now, or restart or power off once the person said yes.
    Power(Power),
}

/// How far one press moves the music volume, in percent.
const MUSIC_STEP: i16 = 5;
/// How far one press moves the backlight, in percent, and the lowest it goes.
const BRIGHTNESS_STEP: i16 = 10;
const BRIGHTNESS_MIN: i16 = 10;

/// The open menu.
#[derive(Clone, Debug, Default)]
pub struct Menu {
    focus: usize,
    /// The focused row, followed when rows come and go.
    row: Row,
    /// The rows as of the last open, press or refresh.
    rows: Vec<Row>,
    /// The focused button of the now-playing row, an index into `buttons`.
    button: usize,
    buttons: Vec<Button>,
    /// The session the buttons belong to: another one starts again on ⏯.
    session: Option<String>,
    /// Switching out of a game needs a second A. Consent is only for the
    /// displayed download and foreground stack, never their replacements.
    confirm: Option<(String, Foreground)>,
    /// The focused power action, an index into `powers`.
    power: usize,
    powers: Vec<Power>,
    /// The focused quick-swap tile inside [`Row::AppSwap`].
    swap_tile: SwapTile,
    /// Restart or power off waiting for the person's answer, and whether the
    /// focus is on doing it (it starts on Cancel).
    ask: Option<(Power, bool)>,
    /// Restarting or powering off has started: the menu says so and takes no presses.
    busy: Option<Power>,
}

impl Menu {
    /// Opens the menu, with the focus where `issue` section 03 says.
    pub fn open(ctx: &Context) -> Menu {
        let mut menu = Menu::default();
        menu.reset(ctx);
        menu
    }

    /// Follows a change of the context (a row appears or goes), keeping the focus on the same row.
    pub fn refresh(&mut self, ctx: &Context) {
        if let Some((id, supervisors)) = &self.confirm {
            if ctx.download.as_ref().is_none_or(|d| d.id != *id || !d.installed) || ctx.supervisors != *supervisors {
                self.confirm = None;
            }
        }
        let rows = ctx.rows();
        if rows != self.rows {
            // The focused row, or else the first one after it (then before it) that is still there.
            let old = self.rows.iter().position(|&r| r == self.row).unwrap_or(0);
            let after = self.rows.iter().skip(old);
            let before = self.rows.iter().take(old).rev();
            match after.chain(before).find_map(|r| rows.iter().position(|n| n == r)) {
                Some(i) => self.focus = i,
                None => self.focus = rows.iter().position(|&r| r == ctx.first_row()).unwrap_or(0),
            }
            self.row = rows[self.focus];
            self.rows = rows;
        }

        if ctx.power != self.powers {
            let kept = self.powers.get(self.power).and_then(|p| ctx.power.iter().position(|n| n == p));
            self.power = kept.unwrap_or(0);
            self.powers = ctx.power.clone();
        }
        if self.ask.is_some_and(|(p, _)| !ctx.power.contains(&p)) {
            self.ask = None;
        }

        let session = ctx.now_playing.as_ref().map(|np| np.id.clone());
        let buttons = ctx.buttons();
        if session != self.session {
            self.session = session;
            self.button = first_button(&buttons);
        } else if buttons != self.buttons {
            let kept = self.buttons.get(self.button).and_then(|b| buttons.iter().position(|n| n == b));
            self.button = kept.unwrap_or(self.button.min(buttons.len().saturating_sub(1)));
        }
        self.buttons = buttons;
    }

    /// Handles a press.
    pub fn input(&mut self, ctx: &Context, input: Input) -> Action {
        self.refresh(ctx);
        if self.busy.is_some() {
            return Action::None;
        }
        if let Some((power, go)) = self.ask {
            return match input {
                Input::Left | Input::Right => {
                    self.ask = Some((power, !go));
                    Action::Redraw
                }
                Input::A if go => {
                    self.ask = None;
                    Action::Power(power)
                }
                Input::A | Input::B => {
                    self.ask = None;
                    Action::Redraw
                }
                Input::Up | Input::Down | Input::X => Action::None,
            };
        }
        if self.confirm.is_some() && input != Input::A {
            self.confirm = None;
            return Action::Redraw;
        }
        let n = self.rows.len();
        match input {
            Input::Up => self.move_to((self.focus + n - 1) % n),
            Input::Down => self.move_to((self.focus + 1) % n),
            Input::Left => self.adjust(ctx, -1),
            Input::Right => self.adjust(ctx, 1),
            Input::A => self.activate(ctx),
            Input::B => Action::Close,
            Input::X if self.row == Row::Download => ctx.download.as_ref().filter(|d| !d.cancelling)
                .map_or(Action::None, |d| Action::CancelDownload(d.id.clone())),
            Input::X => Action::None,
        }
    }

    pub fn confirming_switch(&self) -> bool {
        self.confirm.is_some()
    }

    /// The power action the focus is on in the power row.
    pub fn power(&self) -> Option<Power> {
        self.powers.get(self.power).copied()
    }

    /// Restart or power off asked about, and whether the focus is on doing it.
    pub fn asking(&self) -> Option<(Power, bool)> {
        self.ask
    }

    /// Restarting or powering off has started.
    pub fn busy(&self) -> Option<Power> {
        self.busy
    }

    /// The service started POWER: the menu shows it until the device goes down.
    pub fn set_busy(&mut self, power: Power) {
        self.ask = None;
        self.confirm = None;
        self.busy = Some(power);
    }

    pub fn focus(&self) -> usize {
        self.focus
    }

    /// The focused row.
    pub fn row(&self) -> Row {
        self.row
    }

    /// The now-playing row's focused button (drawn selected while that row has the focus).
    pub fn button(&self) -> Option<Button> {
        self.buttons.get(self.button).copied()
    }

    /// The focused tile inside [`Row::AppSwap`].
    pub fn swap_tile(&self) -> SwapTile {
        self.swap_tile
    }

    fn reset(&mut self, ctx: &Context) {
        self.rows = ctx.rows();
        self.row = ctx.first_row();
        self.focus = self.rows.iter().position(|&r| r == self.row).unwrap_or(0);
        self.buttons = ctx.buttons();
        self.button = first_button(&self.buttons);
        self.session = ctx.now_playing.as_ref().map(|np| np.id.clone());
        self.powers = ctx.power.clone();
        self.power = 0;
        self.swap_tile = SwapTile::Ab;
        self.ask = None;
    }

    fn move_to(&mut self, focus: usize) -> Action {
        self.focus = focus;
        self.row = self.rows[focus];
        Action::Redraw
    }

    /// Left (-1) or right (1): between the buttons, or a slider's value.
    fn adjust(&mut self, ctx: &Context, d: i16) -> Action {
        match self.row {
            Row::NowPlaying => {
                let last = self.buttons.len().saturating_sub(1) as i16;
                let next = (self.button as i16 + d).clamp(0, last) as usize;
                if next == self.button || self.buttons.is_empty() {
                    return Action::None;
                }
                self.button = next;
                Action::Redraw
            }
            Row::MusicVolume => {
                let now = i16::from(ctx.music_volume.min(100));
                let next = (now + d * MUSIC_STEP).clamp(0, 100);
                if next == now { Action::None } else { Action::MusicVolume(next as u8) }
            }
            Row::Volume => match ctx.volume {
                Some(v) if (d < 0 && v > 0) || (d > 0 && (v < 100 || ctx.muted)) => Action::Volume(d as i8),
                _ => Action::None,
            },
            Row::Brightness => {
                let Some(now) = ctx.brightness.map(|b| i16::from(b.min(100))) else { return Action::None };
                let next = (now + d * BRIGHTNESS_STEP).clamp(BRIGHTNESS_MIN, 100);
                // A backlight already under the minimum is not raised by Left.
                if next == now || (d < 0 && next > now) {
                    Action::None
                } else {
                    Action::Brightness(next as u8)
                }
            }
            Row::Power => {
                let last = self.powers.len().saturating_sub(1) as i16;
                let next = (self.power as i16 + d).clamp(0, last) as usize;
                if next == self.power || self.powers.is_empty() {
                    return Action::None;
                }
                self.power = next;
                Action::Redraw
            }
            Row::AppSwap => {
                let next = if d < 0 { SwapTile::Ab } else { SwapTile::Xy };
                if next == self.swap_tile {
                    Action::None
                } else {
                    self.swap_tile = next;
                    Action::Redraw
                }
            }
            Row::DpadStick => Action::ToggleDpadStick,
            Row::Continue | Row::Screenshot | Row::Home | Row::Exit | Row::ReturnHome | Row::Download => Action::None,
        }
    }

    fn activate(&mut self, ctx: &Context) -> Action {
        match self.row {
            Row::Continue => Action::Close,
            Row::Screenshot => Action::Screenshot,
            Row::Home => Action::Home,
            Row::Exit => Action::Exit,
            Row::ReturnHome => Action::ReturnHome,
            Row::AppSwap => match self.swap_tile {
                SwapTile::Ab => Action::ToggleAppSwapAb,
                SwapTile::Xy => Action::ToggleAppSwapXy,
            },
            Row::DpadStick => Action::ToggleDpadStick,
            Row::NowPlaying => {
                let playing = ctx.now_playing.as_ref().is_some_and(|np| np.playing);
                match self.button() {
                    Some(Button::Previous) => Action::Command(Command::Previous),
                    Some(Button::PlayPause) => Action::Command(if playing { Command::Pause } else { Command::Play }),
                    Some(Button::Next) => Action::Command(Command::Next),
                    Some(Button::Stop) => Action::Command(Command::Stop),
                    Some(Button::Open) => Action::Open,
                    None => Action::None,
                }
            }
            Row::Download => {
                let Some(job) = &ctx.download else { return Action::None };
                if ctx.supervisors.last().is_some_and(|(_, id, _)| *id == job.app_id) {
                    return Action::Close;
                }
                if !job.installed {
                    return Action::None;
                }
                if !ctx.supervisors.is_empty() && self.confirm.take().is_none() {
                    self.confirm = Some((job.id.clone(), ctx.supervisors.clone()));
                    return Action::Redraw;
                }
                Action::OpenDownload(job.app_id.clone())
            }
            Row::Power => match self.power() {
                Some(Power::Sleep) => Action::Power(Power::Sleep),
                Some(power) => {
                    self.ask = Some((power, false));
                    Action::Redraw
                }
                None => Action::None,
            },
            Row::MusicVolume | Row::Volume | Row::Brightness => Action::None,
        }
    }
}

/// ⏯ when there is one, else the first button.
fn first_button(buttons: &[Button]) -> usize {
    buttons.iter().position(|&b| b == Button::PlayPause).unwrap_or(0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn session(id: &str, commands: &str) -> NowPlaying {
        NowPlaying {
            id: id.into(),
            app_name: "Gizlet Live".into(),
            title: "City Pop Radio".into(),
            subtitle: "Night Drive".into(),
            playing: true,
            commands: Commands::parse(commands),
            ..NowPlaying::default()
        }
    }

    /// A game in front, music from another app in the background.
    pub(crate) fn game_with_music() -> Context {
        let mut np = session("io.gizlet.music", "play pause next previous stop");
        np.app_name = "Gizlet Music".into();
        np.background = true;
        Context {
            foreground: Some("弹跳信使".into()),
            now_playing: Some(np),
            music_volume: 70,
            volume: Some(60),
            brightness: Some(80),
            zh: true,
            clock: "21:40".into(),
            battery: Some(BatteryLevel { percent: 82, charging: false }),
            power: vec![Power::Sleep, Power::Restart, Power::PowerOff],
            ..Context::default()
        }
    }

    /// Gizlet Live in front and playing, so it can go to the background.
    pub(crate) fn live_in_front() -> Context {
        Context {
            foreground: Some("Gizlet Live".into()),
            can_home: true,
            now_playing: Some(session("io.gizlet.live", "play pause next previous stop")),
            music_volume: 100,
            volume: Some(45),
            brightness: Some(60),
            zh: true,
            clock: "21:40".into(),
            battery: Some(BatteryLevel { percent: 82, charging: true }),
            power: vec![Power::Sleep, Power::Restart, Power::PowerOff],
            ..Context::default()
        }
    }

    /// The Launcher, nothing playing, no mixer or backlight.
    pub(crate) fn launcher_empty() -> Context {
        Context { zh: false, clock: "9:05".into(), ..Context::default() }
    }

    fn launcher_with(np: NowPlaying) -> Context {
        Context { now_playing: Some(np), volume: Some(50), brightness: Some(50), ..Context::default() }
    }

    use Row::{Brightness, Continue, Exit, Home, MusicVolume, Volume};

    #[test]
    fn rows_show_only_when_their_condition_holds() {
        assert_eq!(game_with_music().rows(), [Continue, Exit, Row::NowPlaying, Volume, Brightness, MusicVolume, Row::Power]);
        assert_eq!(live_in_front().rows(), [Continue, Home, Exit, Row::NowPlaying, Volume, Brightness, MusicVolume, Row::Power]);
        assert_eq!(launcher_empty().rows(), [Volume, Brightness]);
        assert_eq!(launcher_with(session("a", "play")).rows(), [Row::NowPlaying, Volume, Brightness, MusicVolume]);
        let app_alone = Context { foreground: Some("Game".into()), ..Context::default() };
        assert_eq!(app_alone.rows(), [Continue, Exit, Volume, Brightness]);
        // 回主页 follows can_home alone; the service decides it.
        let home = Context { can_home: true, ..app_alone.clone() };
        assert_eq!(home.rows(), [Continue, Home, Exit, Volume, Brightness]);
        // 截屏 row appears right after 继续 when enabled.
        let shot = Context { can_screenshot: true, ..app_alone };
        assert_eq!(shot.rows(), [Continue, Row::Screenshot, Exit, Volume, Brightness]);
        let mut m = Menu::open(&shot);
        assert_eq!(m.input(&shot, Input::Down), Action::Redraw);
        assert_eq!(m.row(), Row::Screenshot);
        assert_eq!(m.input(&shot, Input::A), Action::Screenshot);
    }

    #[test]
    fn buttons_show_for_the_commands_the_app_accepts() {
        use Button::*;
        assert_eq!(game_with_music().buttons(), [Previous, PlayPause, Next, Stop]);
        assert_eq!(launcher_empty().buttons(), []);
        let only = |commands| launcher_with(session("a", commands)).buttons();
        assert_eq!(only(""), []);
        assert_eq!(only("play"), [PlayPause]);
        assert_eq!(only("pause"), [PlayPause]);
        assert_eq!(only("next seek skipto"), [Next]);
        assert_eq!(only("previous stop"), [Previous, Stop]);

        // 打开 is for an app in the background, and only on the Launcher.
        let mut background = session("a", "play pause");
        background.background = true;
        assert_eq!(launcher_with(background.clone()).buttons(), [PlayPause, Open]);
        let mut service = background.clone();
        service.service = true;
        assert_eq!(launcher_with(service).buttons(), [PlayPause]);
        let over_game = Context { foreground: Some("Game".into()), ..launcher_with(background.clone()) };
        assert_eq!(over_game.buttons(), [PlayPause]);
        assert_eq!(launcher_with(session("a", "play")).buttons(), [PlayPause]);
        // The profile's home launcher stands in for Home at the bottom of the stack:
        // 打开 shows over it just like the built-in Launcher, while Continue and Exit stay hidden.
        let custom = Context { foreground: Some("Arcade Hall".into()), launcher: true, ..launcher_with(background) };
        assert_eq!(custom.buttons(), [PlayPause, Open]);
        assert_eq!(custom.rows(), [Row::NowPlaying, Volume, Brightness, MusicVolume]);
        assert_eq!(Menu::open(&custom).row(), Row::NowPlaying);
        let custom_empty = Context { foreground: Some("Arcade Hall".into()), launcher: true, can_screenshot: true, ..launcher_empty() };
        assert_eq!(custom_empty.rows(), [Row::Screenshot, Volume, Brightness]);
        assert_eq!(Menu::open(&custom_empty).row(), Volume);
        let custom_kids = Context { foreground: Some("Kids World".into()), launcher: true, kids: true, power: vec![Power::Sleep], ..launcher_empty() };
        assert_eq!(custom_kids.rows(), [Volume, Brightness, Row::Power]);
        assert_eq!(Menu::open(&custom_kids).row(), Volume);
    }

    #[test]
    fn opens_on_continue_then_now_playing_then_volume() {
        let menu = Menu::open(&game_with_music());
        assert_eq!((menu.focus(), menu.row()), (0, Continue));
        let menu = Menu::open(&live_in_front());
        assert_eq!((menu.focus(), menu.row()), (0, Continue));
        let menu = Menu::open(&launcher_with(session("a", "play")));
        assert_eq!((menu.focus(), menu.row()), (0, Row::NowPlaying));
        let menu = Menu::open(&launcher_empty());
        assert_eq!((menu.focus(), menu.row()), (0, Volume));
    }

    #[test]
    fn buttons_start_on_play_pause() {
        assert_eq!(Menu::open(&game_with_music()).button(), Some(Button::PlayPause));
        assert_eq!(Menu::open(&launcher_with(session("a", "next stop"))).button(), Some(Button::Next));
        assert_eq!(Menu::open(&launcher_with(session("a", ""))).button(), None);
        assert_eq!(Menu::open(&launcher_empty()).button(), None);
    }

    #[test]
    fn up_and_down_wrap() {
        let ctx = game_with_music();
        let mut menu = Menu::open(&ctx);
        assert_eq!(menu.input(&ctx, Input::Up), Action::Redraw);
        assert_eq!((menu.focus(), menu.row()), (6, Row::Power), "up from Continue is the power row");
        assert_eq!(menu.input(&ctx, Input::Down), Action::Redraw);
        assert_eq!((menu.focus(), menu.row()), (0, Continue));
        for (i, row) in [Exit, Row::NowPlaying, Volume, Brightness, MusicVolume, Row::Power, Continue].into_iter().enumerate() {
            menu.input(&ctx, Input::Down);
            assert_eq!((menu.focus(), menu.row()), ((i + 1) % 7, row));
        }

        let ctx = launcher_empty();
        let mut menu = Menu::open(&ctx);
        menu.input(&ctx, Input::Down);
        assert_eq!(menu.row(), Brightness);
        menu.input(&ctx, Input::Down);
        assert_eq!(menu.row(), Volume);
    }

    /// Opens the menu over CTX with the focus on ROW.
    fn at(ctx: &Context, row: Row) -> Menu {
        let mut menu = Menu::open(ctx);
        while menu.row() != row {
            menu.input(ctx, Input::Down);
        }
        menu
    }

    #[test]
    fn a_closes_goes_home_or_exits() {
        let ctx = live_in_front();
        assert_eq!(at(&ctx, Continue).input(&ctx, Input::A), Action::Close);
        assert_eq!(at(&ctx, Home).input(&ctx, Input::A), Action::Home);
        assert_eq!(at(&ctx, Exit).input(&ctx, Input::A), Action::Exit);
        for row in [MusicVolume, Volume, Brightness] {
            assert_eq!(at(&ctx, row).input(&ctx, Input::A), Action::None, "{row:?}");
        }
        for row in ctx.rows() {
            assert_eq!(at(&ctx, row).input(&ctx, Input::B), Action::Close, "{row:?}");
        }
    }

    pub(crate) fn downloading() -> Download {
        Download {
            id: "dl-01".into(),
            app_id: "io.gizlet.shelf".into(),
            title: "My Pocket Library · RAZ Level AA".into(),
            detail: "后台下载中 · 18 / 30 · 排队 1 项".into(),
            percent: Some(62),
            installed: true,
            cancelling: false,
        }
    }

    #[test]
    fn download_follows_the_visible_job_and_leaves_no_row_when_drained() {
        let mut ctx = Context { download: Some(downloading()), ..launcher_empty() };
        let mut menu = Menu::open(&ctx);
        assert_eq!(ctx.rows(), [Row::Download, Volume, Brightness]);
        assert_eq!(menu.row(), Row::Download);
        assert_eq!(menu.input(&ctx, Input::A), Action::OpenDownload("io.gizlet.shelf".into()));
        assert_eq!(menu.input(&ctx, Input::X), Action::CancelDownload("dl-01".into()));
        ctx.download.as_mut().unwrap().cancelling = true;
        assert_eq!(menu.input(&ctx, Input::X), Action::None);
        ctx.download = Some(Download { id: "dl-02".into(), installed: false, ..downloading() });
        assert_eq!(menu.input(&ctx, Input::X), Action::CancelDownload("dl-02".into()));
        assert_eq!(menu.input(&ctx, Input::A), Action::None);
        ctx.download = None;
        menu.refresh(&ctx);
        assert_eq!(ctx.rows(), [Volume, Brightness]);
        assert_eq!(menu.row(), Volume);
        assert_eq!(menu.input(&ctx, Input::X), Action::None);
        ctx.download = Some(downloading());
        menu.refresh(&ctx);
        assert_eq!(menu.row(), Volume);
    }

    #[test]
    fn switching_needs_consent_for_this_job_and_this_game() {
        let mut ctx = game_with_music();
        ctx.supervisors.push((2, "io.gizlet.game".into(), 11));
        ctx.download = Some(downloading());
        let mut menu = at(&ctx, Row::Download);
        assert_eq!(menu.input(&ctx, Input::A), Action::Redraw);
        assert!(menu.confirming_switch());
        assert_eq!(menu.input(&ctx, Input::B), Action::Redraw);
        assert!(!menu.confirming_switch());
        assert_eq!(menu.input(&ctx, Input::A), Action::Redraw);
        ctx.download.as_mut().unwrap().id = "dl-02".into();
        assert_eq!(menu.input(&ctx, Input::A), Action::Redraw);
        ctx.supervisors[0].2 += 1;
        assert_eq!(menu.input(&ctx, Input::A), Action::Redraw);
        ctx.download.as_mut().unwrap().percent = Some(89);
        assert_eq!(menu.input(&ctx, Input::A), Action::OpenDownload("io.gizlet.shelf".into()));
        ctx.supervisors[0].1 = "io.gizlet.shelf".into();
        assert_eq!(menu.input(&ctx, Input::A), Action::Close);
    }

    #[test]
    fn transport_buttons_send_their_commands() {
        let mut ctx = game_with_music();
        let mut menu = at(&ctx, Row::NowPlaying);
        assert_eq!(menu.input(&ctx, Input::A), Action::Command(Command::Pause));
        ctx.now_playing.as_mut().unwrap().playing = false;
        assert_eq!(menu.input(&ctx, Input::A), Action::Command(Command::Play));

        assert_eq!(menu.input(&ctx, Input::Left), Action::Redraw);
        assert_eq!(menu.button(), Some(Button::Previous));
        assert_eq!(menu.input(&ctx, Input::A), Action::Command(Command::Previous));
        assert_eq!(menu.input(&ctx, Input::Left), Action::None, "stays on the first button");
        menu.input(&ctx, Input::Right);
        assert_eq!(menu.input(&ctx, Input::Right), Action::Redraw);
        assert_eq!(menu.input(&ctx, Input::A), Action::Command(Command::Next));
        menu.input(&ctx, Input::Right);
        assert_eq!(menu.input(&ctx, Input::A), Action::Command(Command::Stop));
        assert_eq!(menu.input(&ctx, Input::Right), Action::None, "stays on the last button");
        assert_eq!(menu.focus(), 2, "left and right do not leave the row");

        let mut background = session("a", "play pause stop");
        background.background = true;
        let ctx = launcher_with(background);
        let mut menu = Menu::open(&ctx);
        menu.input(&ctx, Input::Right);
        menu.input(&ctx, Input::Right);
        assert_eq!(menu.button(), Some(Button::Open));
        assert_eq!(menu.input(&ctx, Input::A), Action::Open);

        let ctx = launcher_with(session("a", ""));
        let mut menu = Menu::open(&ctx);
        assert_eq!(menu.input(&ctx, Input::Right), Action::None);
        assert_eq!(menu.input(&ctx, Input::A), Action::None);
    }

    #[test]
    fn sliders_change_their_values() {
        let mut ctx = game_with_music();
        let mut menu = at(&ctx, MusicVolume);
        assert_eq!(menu.input(&ctx, Input::Left), Action::MusicVolume(65));
        assert_eq!(menu.input(&ctx, Input::Right), Action::MusicVolume(75));
        ctx.music_volume = 98;
        assert_eq!(menu.input(&ctx, Input::Right), Action::MusicVolume(100));
        ctx.music_volume = 100;
        assert_eq!(menu.input(&ctx, Input::Right), Action::None);
        ctx.music_volume = 3;
        assert_eq!(menu.input(&ctx, Input::Left), Action::MusicVolume(0));
        ctx.music_volume = 0;
        assert_eq!(menu.input(&ctx, Input::Left), Action::None);

        let mut menu = at(&ctx, Volume);
        assert_eq!(menu.input(&ctx, Input::Left), Action::Volume(-1));
        assert_eq!(menu.input(&ctx, Input::Right), Action::Volume(1));
        ctx.volume = Some(100);
        assert_eq!(menu.input(&ctx, Input::Right), Action::None);
        ctx.muted = true;
        assert_eq!(menu.input(&ctx, Input::Right), Action::Volume(1), "Right unmutes a muted 100% level");
        ctx.muted = false;
        ctx.volume = Some(0);
        assert_eq!(menu.input(&ctx, Input::Left), Action::None);
        assert_eq!(menu.input(&ctx, Input::Right), Action::Volume(1));
        ctx.volume = None;
        assert_eq!(menu.input(&ctx, Input::Right), Action::None);

        let mut menu = at(&ctx, Brightness);
        assert_eq!(menu.input(&ctx, Input::Left), Action::Brightness(70));
        assert_eq!(menu.input(&ctx, Input::Right), Action::Brightness(90));
        ctx.brightness = Some(95);
        assert_eq!(menu.input(&ctx, Input::Right), Action::Brightness(100));
        ctx.brightness = Some(15);
        assert_eq!(menu.input(&ctx, Input::Left), Action::Brightness(10));
        ctx.brightness = Some(10);
        assert_eq!(menu.input(&ctx, Input::Left), Action::None);
        ctx.brightness = Some(4);
        assert_eq!(menu.input(&ctx, Input::Left), Action::None, "never raised by Left");
        assert_eq!(menu.input(&ctx, Input::Right), Action::Brightness(14));
        ctx.brightness = None;
        assert_eq!(menu.input(&ctx, Input::Right), Action::None);

        for row in [Continue, Exit] {
            assert_eq!(at(&ctx, row).input(&ctx, Input::Right), Action::None);
        }
    }

    #[test]
    fn refresh_keeps_the_focus_on_the_same_row() {
        // A session appears above the focused volume row.
        let mut ctx = Context { foreground: Some("Game".into()), volume: Some(50), ..Context::default() };
        let mut menu = at(&ctx, Volume);
        assert_eq!(menu.focus(), 2);
        ctx.now_playing = Some(session("a", "play pause next"));
        menu.refresh(&ctx);
        assert_eq!((menu.focus(), menu.row()), (3, Volume));
        assert_eq!(menu.button(), Some(Button::PlayPause));

        // The focused now-playing row goes: the focus lands on the row that takes its place.
        let mut menu = at(&ctx, Row::NowPlaying);
        ctx.now_playing = None;
        menu.refresh(&ctx);
        assert_eq!((menu.focus(), menu.row()), (2, Volume));
        assert_eq!(menu.button(), None);

        // 回主页 goes when the session pauses.
        let mut ctx = live_in_front();
        let mut menu = at(&ctx, Home);
        ctx.can_home = false;
        menu.refresh(&ctx);
        assert_eq!((menu.focus(), menu.row()), (1, Exit));
        // The app ends under the menu: 继续 and 退出 go.
        let mut menu = at(&ctx, Exit);
        ctx.foreground = None;
        menu.refresh(&ctx);
        assert_eq!((menu.focus(), menu.row()), (0, Row::NowPlaying));
        // Nothing changed: nothing moves.
        let ctx = game_with_music();
        let mut menu = at(&ctx, MusicVolume);
        menu.refresh(&ctx);
        assert_eq!((menu.focus(), menu.row()), (5, MusicVolume));
    }

    #[test]
    fn refresh_keeps_the_button_in_range() {
        let mut ctx = game_with_music();
        let mut menu = at(&ctx, Row::NowPlaying);
        menu.input(&ctx, Input::Right);
        assert_eq!(menu.button(), Some(Button::Next));
        // Previous goes: still on Next.
        ctx.now_playing.as_mut().unwrap().commands = Commands::parse("play pause next stop");
        menu.refresh(&ctx);
        assert_eq!(menu.button(), Some(Button::Next));
        menu.input(&ctx, Input::Right);
        assert_eq!(menu.button(), Some(Button::Stop));
        // Stop goes too: the focus stays within the buttons there are.
        ctx.now_playing.as_mut().unwrap().commands = Commands::parse("play");
        menu.refresh(&ctx);
        assert_eq!(menu.button(), Some(Button::PlayPause));
        ctx.now_playing.as_mut().unwrap().commands = Commands::parse("");
        menu.refresh(&ctx);
        assert_eq!(menu.button(), None);
        ctx.now_playing.as_mut().unwrap().commands = Commands::parse("previous play");
        menu.refresh(&ctx);
        assert_eq!(menu.button(), Some(Button::Previous));

        // Another session starts on ⏯ again.
        let mut ctx = game_with_music();
        let mut menu = at(&ctx, Row::NowPlaying);
        menu.input(&ctx, Input::Left);
        assert_eq!(menu.button(), Some(Button::Previous));
        ctx.now_playing.as_mut().unwrap().id = "io.gizlet.live".into();
        menu.refresh(&ctx);
        assert_eq!(menu.button(), Some(Button::PlayPause));
    }

    #[test]
    fn up_from_continue_reaches_power_and_sleep_needs_no_answer() {
        let ctx = game_with_music();
        let mut menu = Menu::open(&ctx);
        menu.input(&ctx, Input::Up);
        assert_eq!((menu.row(), menu.power()), (Row::Power, Some(Power::Sleep)));
        assert_eq!(menu.input(&ctx, Input::Left), Action::None, "stays on the first action");
        assert_eq!(menu.input(&ctx, Input::A), Action::Power(Power::Sleep));
        assert_eq!(menu.asking(), None);
    }

    #[test]
    fn restart_and_power_off_ask_first_starting_on_cancel() {
        let ctx = game_with_music();
        let mut menu = at(&ctx, Row::Power);
        assert_eq!(menu.input(&ctx, Input::Right), Action::Redraw);
        assert_eq!(menu.power(), Some(Power::Restart));
        assert_eq!(menu.input(&ctx, Input::A), Action::Redraw);
        assert_eq!(menu.asking(), Some((Power::Restart, false)));
        // A on Cancel, or B, goes back to the row with the same action focused.
        assert_eq!(menu.input(&ctx, Input::A), Action::Redraw);
        assert_eq!((menu.asking(), menu.row(), menu.power()), (None, Row::Power, Some(Power::Restart)));
        menu.input(&ctx, Input::A);
        assert_eq!(menu.input(&ctx, Input::B), Action::Redraw);
        assert_eq!(menu.asking(), None);
        // Up, Down and X do nothing while asking; Left or Right moves to doing it.
        menu.input(&ctx, Input::A);
        for input in [Input::Up, Input::Down, Input::X] {
            assert_eq!(menu.input(&ctx, input), Action::None);
        }
        assert_eq!(menu.input(&ctx, Input::Right), Action::Redraw);
        assert_eq!(menu.asking(), Some((Power::Restart, true)));
        assert_eq!(menu.input(&ctx, Input::A), Action::Power(Power::Restart));
        assert_eq!(menu.asking(), None);

        menu.input(&ctx, Input::Right);
        assert_eq!(menu.power(), Some(Power::PowerOff));
        assert_eq!(menu.input(&ctx, Input::Right), Action::None, "stays on the last action");
        menu.input(&ctx, Input::A);
        menu.input(&ctx, Input::Left);
        assert_eq!(menu.input(&ctx, Input::A), Action::Power(Power::PowerOff));
    }

    #[test]
    fn a_child_gets_sleep_alone_and_a_busy_menu_takes_no_presses() {
        let mut ctx = game_with_music();
        ctx.kids = true;
        ctx.now_playing = None;
        ctx.power = vec![Power::Sleep];
        assert_eq!(ctx.rows(), [Continue, Exit, Volume, Brightness, Row::Power]);
        let mut menu = at(&ctx, Row::Power);
        assert_eq!(menu.input(&ctx, Input::Right), Action::None);
        assert_eq!(menu.input(&ctx, Input::A), Action::Power(Power::Sleep));

        let ctx = game_with_music();
        let mut menu = at(&ctx, Row::Power);
        menu.input(&ctx, Input::Right);
        menu.input(&ctx, Input::A);
        menu.set_busy(Power::Restart);
        assert_eq!((menu.busy(), menu.asking()), (Some(Power::Restart), None));
        for input in [Input::Up, Input::Down, Input::Left, Input::Right, Input::A, Input::B, Input::X] {
            assert_eq!(menu.input(&ctx, input), Action::None);
        }
    }

    #[test]
    fn the_question_goes_with_its_action_and_the_focus_keeps_its_action() {
        let mut ctx = game_with_music();
        let mut menu = at(&ctx, Row::Power);
        menu.input(&ctx, Input::Right);
        menu.input(&ctx, Input::Right);
        menu.input(&ctx, Input::A);
        assert_eq!(menu.asking(), Some((Power::PowerOff, false)));
        // Sleep goes (gizlet-power stopped): Power Off is still the one focused and asked about.
        ctx.power = vec![Power::Restart, Power::PowerOff];
        menu.refresh(&ctx);
        assert_eq!((menu.power(), menu.asking()), (Some(Power::PowerOff), Some((Power::PowerOff, false))));
        ctx.power = vec![Power::Sleep];
        menu.refresh(&ctx);
        assert_eq!((menu.power(), menu.asking()), (Some(Power::Sleep), None));
        ctx.power.clear();
        menu.refresh(&ctx);
        assert_eq!(menu.row(), MusicVolume, "the row goes, and the focus with it");
    }

    #[test]
    fn input_follows_a_context_that_was_not_refreshed() {
        let ctx = game_with_music();
        let mut menu = at(&ctx, Brightness);
        let launcher = launcher_empty();
        assert_eq!(menu.input(&launcher, Input::Down), Action::Redraw);
        assert_eq!((menu.focus(), menu.row()), (0, Volume));
        // A default menu (never opened) still finds a row.
        let mut menu = Menu::default();
        assert_eq!(menu.input(&ctx, Input::A), Action::Close);
    }

    #[test]
    fn stickless_dpad_row_appears_when_available_and_toggles_on_a_or_lr() {
        let mut ctx = game_with_music();
        assert!(!ctx.rows().contains(&Row::DpadStick));

        ctx.can_dpad_stick = true;
        ctx.dpad_as_left_stick = false;
        assert!(ctx.rows().contains(&Row::DpadStick));
        let mut menu = at(&ctx, Row::DpadStick);
        assert_eq!(menu.input(&ctx, Input::A), Action::ToggleDpadStick);
        assert_eq!(menu.input(&ctx, Input::Left), Action::ToggleDpadStick);
        assert_eq!(menu.input(&ctx, Input::Right), Action::ToggleDpadStick);
    }

    #[test]
    fn return_home_row_shows_only_with_app_return_stack_and_activates_return_home() {
        let mut ctx = game_with_music();
        assert!(!ctx.rows().contains(&Row::ReturnHome));

        // Requires both a foreground app and can_return_home.
        let no_fg = Context { can_return_home: true, ..launcher_empty() };
        assert!(!no_fg.rows().contains(&Row::ReturnHome));

        ctx.can_return_home = true;
        let rows = ctx.rows();
        let exit_pos = rows.iter().position(|&r| r == Row::Exit).unwrap();
        assert_eq!(rows[exit_pos + 1], Row::ReturnHome);

        let mut menu = at(&ctx, Row::ReturnHome);
        assert_eq!(menu.input(&ctx, Input::Left), Action::None);
        assert_eq!(menu.input(&ctx, Input::Right), Action::None);
        assert_eq!(menu.input(&ctx, Input::A), Action::ReturnHome);
        assert_eq!(menu.input(&ctx, Input::B), Action::Close);

        // If can_return_home drops while focused, focus lands cleanly on the next row.
        ctx.can_return_home = false;
        menu.refresh(&ctx);
        assert_eq!(menu.row(), Row::NowPlaying);
    }

    #[test]
    fn screenshot_row_sits_below_continue_and_triggers_screenshot_action() {
        let mut ctx = game_with_music();
        assert!(!ctx.rows().contains(&Row::Screenshot));

        ctx.can_screenshot = true;
        let rows = ctx.rows();
        assert_eq!(rows[0], Row::Continue);
        assert_eq!(rows[1], Row::Screenshot);

        let mut menu = at(&ctx, Row::Screenshot);
        assert_eq!(menu.input(&ctx, Input::A), Action::Screenshot);
        assert_eq!(menu.input(&ctx, Input::B), Action::Close);
    }

    #[test]
    fn app_swap_row_navigates_tiles_and_hides_for_kids_or_custom_launcher() {
        let mut ctx = game_with_music();
        assert!(!ctx.rows().contains(&Row::AppSwap));

        ctx.can_app_swap = true;
        assert!(ctx.rows().contains(&Row::AppSwap));

        let mut menu = at(&ctx, Row::AppSwap);
        assert_eq!(menu.swap_tile(), SwapTile::Ab);
        assert_eq!(menu.input(&ctx, Input::A), Action::ToggleAppSwapAb);
        assert_eq!(menu.input(&ctx, Input::Left), Action::None);
        assert_eq!(menu.input(&ctx, Input::Right), Action::Redraw);
        assert_eq!(menu.swap_tile(), SwapTile::Xy);
        assert_eq!(menu.input(&ctx, Input::A), Action::ToggleAppSwapXy);
        assert_eq!(menu.input(&ctx, Input::Left), Action::Redraw);
        assert_eq!(menu.swap_tile(), SwapTile::Ab);

        // Hidden on kids profile, custom launcher, or home screen.
        assert!(!Context { kids: true, ..ctx.clone() }.rows().contains(&Row::AppSwap));
        assert!(!Context { launcher: true, ..ctx.clone() }.rows().contains(&Row::AppSwap));
        assert!(!Context { foreground: None, ..ctx.clone() }.rows().contains(&Row::AppSwap));
    }
}
