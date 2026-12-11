//! The FN system menu: which rows it has, where the focus is, and what a
//! button press does. Drawing is in [`super::draw`]; the service owns the
//! input and acts on the returned [`Action`].

use gizlet_launcher::system_ui::proto::{Command, Commands};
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
    /// 「回主页，继续播放」 is offered: the outermost foreground app declares
    /// background audio, its session plays, and the profile is not a child's.
    pub can_home: bool,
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
    pub battery: Option<u8>,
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
    /// Send the foreground app to the background and go home.
    Home,
    /// End the innermost foreground app.
    Exit,
    /// A media command for the now-playing session.
    Command(Command),
    /// Bring the now-playing app forward (on the Launcher, for an app in the background).
    Open,
    /// The now-playing app's music volume, 0–100.
    MusicVolume(u8),
    /// Change the system volume by this many 5 % steps.
    Volume(i8),
    /// Set the backlight, 0–100.
    Brightness(u8),
}

/// The open menu.
#[derive(Clone, Debug, Default)]
pub struct Menu {
    focus: usize,
}

impl Menu {
    /// Opens the menu, with the focus where `issue` section 03 says.
    pub fn open(_ctx: &Context) -> Menu {
        Menu::default()
    }

    /// Follows a change of the context (a row appears or goes), keeping the focus on the same row.
    pub fn refresh(&mut self, _ctx: &Context) {}

    /// Handles a press.
    pub fn input(&mut self, _ctx: &Context, input: Input) -> Action {
        match input {
            Input::B => Action::Close,
            _ => Action::None,
        }
    }

    pub fn focus(&self) -> usize {
        self.focus
    }
}
