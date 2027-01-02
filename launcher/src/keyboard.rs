//! The on-screen keyboard: a grid driven by the D-pad, which a physical keyboard can also type into.
//!
//! Each text row spans the same [`COLUMNS`], as in the browser's keyboard, so the
//! grid keeps its width in both layers. The letter layer carries `@ . - _`;
//! together the two layers reach every printable ASCII character.

use crate::ime::Ime;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Char(char),
    Shift,
    Symbols,
    Backspace,
    Space,
    Done,
}

impl Key {
    /// Width in key units.
    pub fn width(self) -> f32 {
        match self {
            Key::Char(_) => 1.0,
            Key::Shift | Key::Symbols | Key::Backspace => 1.5,
            Key::Done => 2.0,
            Key::Space => 3.5,
        }
    }
}

pub const DONE_HOLD_SECONDS: u32 = 2;

/// The width of every row, in key units.
pub const COLUMNS: f32 = 10.0;

const ROW_DIGITS: &[Key] = &[
    Key::Char('1'), Key::Char('2'), Key::Char('3'), Key::Char('4'), Key::Char('5'),
    Key::Char('6'), Key::Char('7'), Key::Char('8'), Key::Char('9'), Key::Char('0'),
];
const ROW_QWERTY_LOWER: &[Key] = &[
    Key::Char('q'), Key::Char('w'), Key::Char('e'), Key::Char('r'), Key::Char('t'),
    Key::Char('y'), Key::Char('u'), Key::Char('i'), Key::Char('o'), Key::Char('p'),
];
const ROW_ASDF_LOWER: &[Key] = &[
    Key::Char('a'), Key::Char('s'), Key::Char('d'), Key::Char('f'), Key::Char('g'),
    Key::Char('h'), Key::Char('j'), Key::Char('k'), Key::Char('l'), Key::Char('@'),
];
const ROW_ASDF_GITHUB_LOWER: &[Key] = &[
    Key::Char('a'), Key::Char('s'), Key::Char('d'), Key::Char('f'), Key::Char('g'),
    Key::Char('h'), Key::Char('j'), Key::Char('k'), Key::Char('l'), Key::Char('/'),
];
const ROW_ZXCV_LOWER: &[Key] = &[
    Key::Char('z'), Key::Char('x'), Key::Char('c'), Key::Char('v'), Key::Char('b'),
    Key::Char('n'), Key::Char('m'), Key::Char('.'), Key::Char('-'), Key::Char('_'),
];
const ROW_QWERTY_UPPER: &[Key] = &[
    Key::Char('Q'), Key::Char('W'), Key::Char('E'), Key::Char('R'), Key::Char('T'),
    Key::Char('Y'), Key::Char('U'), Key::Char('I'), Key::Char('O'), Key::Char('P'),
];
const ROW_ASDF_UPPER: &[Key] = &[
    Key::Char('A'), Key::Char('S'), Key::Char('D'), Key::Char('F'), Key::Char('G'),
    Key::Char('H'), Key::Char('J'), Key::Char('K'), Key::Char('L'), Key::Char('@'),
];
const ROW_ASDF_GITHUB_UPPER: &[Key] = &[
    Key::Char('A'), Key::Char('S'), Key::Char('D'), Key::Char('F'), Key::Char('G'),
    Key::Char('H'), Key::Char('J'), Key::Char('K'), Key::Char('L'), Key::Char('/'),
];
const ROW_ZXCV_UPPER: &[Key] = &[
    Key::Char('Z'), Key::Char('X'), Key::Char('C'), Key::Char('V'), Key::Char('B'),
    Key::Char('N'), Key::Char('M'), Key::Char('.'), Key::Char('-'), Key::Char('_'),
];
const ROW_SYM_1: &[Key] = &[
    Key::Char('!'), Key::Char('@'), Key::Char('#'), Key::Char('$'), Key::Char('%'),
    Key::Char('^'), Key::Char('&'), Key::Char('*'), Key::Char('('), Key::Char(')'),
];
const ROW_SYM_2: &[Key] = &[
    Key::Char('`'), Key::Char('~'), Key::Char('='), Key::Char('+'), Key::Char('['),
    Key::Char(']'), Key::Char('{'), Key::Char('}'), Key::Char('\\'), Key::Char('|'),
];
const ROW_SYM_3: &[Key] = &[
    Key::Char(';'), Key::Char(':'), Key::Char('\''), Key::Char('"'), Key::Char(','),
    Key::Char('.'), Key::Char('/'), Key::Char('<'), Key::Char('>'), Key::Char('?'),
];
const ROW_BOTTOM: &[Key] = &[Key::Shift, Key::Symbols, Key::Space, Key::Backspace, Key::Done];

const LAYOUT_LOWER: &[&[Key]] = &[ROW_DIGITS, ROW_QWERTY_LOWER, ROW_ASDF_LOWER, ROW_ZXCV_LOWER, ROW_BOTTOM];
const LAYOUT_UPPER: &[&[Key]] = &[ROW_DIGITS, ROW_QWERTY_UPPER, ROW_ASDF_UPPER, ROW_ZXCV_UPPER, ROW_BOTTOM];
const LAYOUT_GITHUB_LOWER: &[&[Key]] = &[ROW_DIGITS, ROW_QWERTY_LOWER, ROW_ASDF_GITHUB_LOWER, ROW_ZXCV_LOWER, ROW_BOTTOM];
const LAYOUT_GITHUB_UPPER: &[&[Key]] = &[ROW_DIGITS, ROW_QWERTY_UPPER, ROW_ASDF_GITHUB_UPPER, ROW_ZXCV_UPPER, ROW_BOTTOM];
const LAYOUT_SYMBOLS: &[&[Key]] = &[ROW_DIGITS, ROW_SYM_1, ROW_SYM_2, ROW_SYM_3, ROW_BOTTOM];

const LAYOUT_IPV4: &[&[Key]] = &[
    &[Key::Char('1'), Key::Char('2'), Key::Char('3')],
    &[Key::Char('4'), Key::Char('5'), Key::Char('6')],
    &[Key::Char('7'), Key::Char('8'), Key::Char('9')],
    &[Key::Char('.'), Key::Char('0'), Key::Backspace],
    &[Key::Done],
];

/// How a Store lookup names the gizlet to open.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StoreLink {
    Github,
    ShortId,
}

/// What a parent PIN is typed for.
#[derive(Clone, Debug, PartialEq)]
pub enum Pin {
    Unlock,
    Toggle,
    Switch(String),
    /// A new PIN, to be typed again.
    New,
    /// The new PIN typed again, which must match this one.
    Confirm(String),
}

/// What the typed text is for.
#[derive(Clone, Debug, PartialEq)]
pub enum Purpose {
    /// The passphrase of this Wi-Fi network.
    WifiPassphrase(String),
    WifiIp(crate::system::IpField),
    /// root's password for ssh logins.
    SshPassword,
    /// The device's name.
    Hostname,
    /// Words to search the Store for.
    StoreSearch,
    /// A GitHub `owner/repo` or a Short ID to open in the Store.
    StoreLink(StoreLink),
    /// A profile's name: of the profile with this ID, or of a new one.
    ProfileName(Option<String>),
    ParentPin(Pin),
    /// An `ipp://` or `ipps://` printer address.
    PrinterAddress,
    /// An 8-character Virtual LAN Gateway invite code.
    LanJoinCode,
    /// A local path to manually bind to a Schema 5 app asset slot.
    AssetBindPath { id: String, slot: String },
    /// A `.zip` or `.gzla` archive path to import into `device/user-assets/`.
    AssetImportPath { id: String, slot: String },
    /// A new Store comment (`parent_id = None`) or reply (`parent_id = Some(id)`).
    StoreComment {
        repo: String,
        parent_id: Option<u64>,
        reply_to: Option<String>,
        quote: Option<String>,
    },
    /// Custom display title for a local ROM (`rom-overrides.json`).
    RomRename {
        file_key: String,
        app_id: String,
        is_manual: bool,
    },
}

pub enum Outcome {
    None,
    Submit(String),
}

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

static KB_SESSION_PREFIX: OnceLock<u64> = OnceLock::new();
static NEXT_KB_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

fn kb_session_prefix() -> u64 {
    *KB_SESSION_PREFIX.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        let pid = std::process::id() as u64;
        // Mix PID + startup timestamp into a non-zero 32-bit process tag so
        // `(tag << 32) | seq` cannot collide after Launcher restarts.
        let mixed = (pid.rotate_left(17) ^ nanos ^ (nanos >> 23)) & 0xffff_ffff;
        mixed.max(1)
    })
}

fn next_kb_session_id() -> u64 {
    let seq = NEXT_KB_SESSION_SEQ.fetch_add(1, Ordering::Relaxed) & 0xffff_ffff;
    (kb_session_prefix() << 32) | seq.max(1)
}

#[derive(Clone, Debug)]
pub struct Keyboard {
    pub session_id: u64,
    pub title: String,
    pub purpose: Purpose,
    pub text: String,
    pub ime: Ime,
    pub masked: bool,
    pub invalid_ipv4: bool,
    /// Inline error message (used when submitting a comment fails while the keyboard stays open).
    pub feedback: Option<String>,
    /// True while a comment/reply POST is in flight; disables editing until it finishes.
    pub submitting: bool,
    pub shift: bool,
    pub symbols: bool,
    pub row: usize,
    pub col: usize,
    pub max_len: usize,
    a_press: Option<(Key, f64)>,
}

impl Keyboard {
    pub fn passphrase(title: String, ssid: String) -> Keyboard {
        Keyboard {
            session_id: next_kb_session_id(),
            title,
            purpose: Purpose::WifiPassphrase(ssid),
            text: String::new(),
            ime: Ime::default(),
            masked: true,
            invalid_ipv4: false,
            feedback: None,
            submitting: false,
            shift: false,
            symbols: false,
            row: 1,
            col: 0,
            // WPA passphrases are 8 to 63 characters.
            max_len: 63,
            a_press: None,
        }
    }

    /// The ssh password, shown in the clear and starting from the current one.
    pub fn ssh_password(title: String, current: &str) -> Keyboard {
        let mut kb = Keyboard::passphrase(title, String::new());
        kb.purpose = Purpose::SshPassword;
        kb.masked = false;
        kb.text = current.to_string();
        kb
    }

    /// Only free text can be composed. Never offer candidates for secrets,
    /// network settings, identifiers or links, even with masking turned off.
    pub fn allows_ime(&self) -> bool {
        !self.masked && matches!(self.purpose,
            Purpose::StoreSearch | Purpose::ProfileName(_) |
            Purpose::AssetBindPath { .. } | Purpose::AssetImportPath { .. } |
            Purpose::StoreComment { .. } | Purpose::RomRename { .. })
    }

    /// Whether X can toggle masking when no word is being edited.
    pub fn hideable(&self) -> bool {
        !matches!(
            self.purpose,
            Purpose::StoreSearch
                | Purpose::WifiIp(_)
                | Purpose::StoreLink(_)
                | Purpose::PrinterAddress
                | Purpose::LanJoinCode
                | Purpose::AssetBindPath { .. }
                | Purpose::AssetImportPath { .. }
                | Purpose::StoreComment { .. }
                | Purpose::RomRename { .. }
        )
    }

    /// Renaming a local ROM's display title (64-char limit, IME enabled; empty resets to default).
    pub fn rom_title(
        title: String,
        current: &str,
        file_key: String,
        app_id: String,
        is_manual: bool,
    ) -> Keyboard {
        let mut kb = Keyboard::ssh_password(title, current);
        kb.purpose = Purpose::RomRename {
            file_key,
            app_id,
            is_manual,
        };
        kb.max_len = 64;
        kb
    }

    /// Multi-line comment/reply editor (uses taller wrapped input box and "Send" action key).
    pub fn is_comment(&self) -> bool {
        matches!(self.purpose, Purpose::StoreComment { .. })
    }

    /// Single-line reply context `(author, quote)` when replying to a comment.
    pub fn reply_context(&self) -> Option<(&str, &str)> {
        match &self.purpose {
            Purpose::StoreComment { reply_to: Some(author), quote, .. } => {
                Some((author.as_str(), quote.as_deref().unwrap_or("")))
            }
            _ => None,
        }
    }

    /// Composing a new top-level Store comment on `repo`.
    pub fn comment(title: String, repo: String) -> Keyboard {
        let mut kb = Keyboard::ssh_password(title, "");
        kb.purpose = Purpose::StoreComment { repo, parent_id: None, reply_to: None, quote: None };
        kb.max_len = gizlet_packages::store::MAX_HANDHELD_COMMENT_CHARS;
        kb
    }

    /// Composing a reply to `parent_id` by `reply_to` with `quote` preview.
    pub fn reply(title: String, repo: String, parent_id: u64, reply_to: String, quote: String) -> Keyboard {
        let mut kb = Keyboard::ssh_password(title, "");
        kb.purpose = Purpose::StoreComment {
            repo,
            parent_id: Some(parent_id),
            reply_to: Some(reply_to),
            quote: Some(quote),
        };
        kb.max_len = gizlet_packages::store::MAX_HANDHELD_COMMENT_CHARS;
        kb
    }

    /// Plain text in the clear, starting from `current`.
    pub fn text(title: String, purpose: Purpose, current: &str) -> Keyboard {
        let mut kb = Keyboard::ssh_password(title, current);
        kb.purpose = purpose;
        kb.max_len = 200;
        kb
    }

    /// The device's name, starting from the current one: one DNS label.
    pub fn hostname(title: String, current: &str) -> Keyboard {
        let mut kb = Keyboard::ssh_password(title, current);
        kb.purpose = Purpose::Hostname;
        kb.max_len = 63;
        kb
    }

    /// A profile's name, starting from `current`.
    pub fn profile_name(title: String, profile: Option<String>, current: &str) -> Keyboard {
        let mut kb = Keyboard::ssh_password(title, current);
        kb.purpose = Purpose::ProfileName(profile);
        kb.max_len = gizlet_base::profiles::MAX_NAME_CHARS;
        kb
    }

    /// A parent PIN, hidden, starting on the digits.
    pub fn pin(title: String, pin: Pin) -> Keyboard {
        let mut kb = Keyboard::passphrase(title, String::new());
        kb.purpose = Purpose::ParentPin(pin);
        kb.row = 0;
        kb.max_len = gizlet_base::parental::PIN_DIGITS.1;
        kb
    }

    /// A Virtual LAN Gateway join code (uppercase alphanumeric).
    pub fn lan_join_code(title: String) -> Keyboard {
        let mut kb = Keyboard::ssh_password(title, "");
        kb.purpose = Purpose::LanJoinCode;
        kb.shift = true;
        kb.max_len = 16;
        kb
    }

    pub fn ipv4(title: String, field: crate::system::IpField, current: &str) -> Keyboard {
        let mut kb = Keyboard::text(title, Purpose::WifiIp(field), current);
        kb.max_len = 15;
        kb.row = 0;
        kb
    }

    pub fn is_ipv4(&self) -> bool {
        matches!(self.purpose, Purpose::WifiIp(_))
    }

    pub fn rows(&self) -> &'static [&'static [Key]] {
        if self.is_ipv4() {
            return LAYOUT_IPV4;
        }
        if self.symbols {
            return LAYOUT_SYMBOLS;
        }
        let github = self.purpose == Purpose::StoreLink(StoreLink::Github);
        match (self.shift, github) {
            (false, false) => LAYOUT_LOWER,
            (true, false) => LAYOUT_UPPER,
            (false, true) => LAYOUT_GITHUB_LOWER,
            (true, true) => LAYOUT_GITHUB_UPPER,
        }
    }

    pub fn focused(&self) -> Key {
        let rows = self.rows();
        let row = rows[self.row.min(rows.len() - 1)];
        row[self.col.min(row.len() - 1)]
    }

    /// Moves the focus; vertical moves land on the key closest below or above.
    pub fn move_by(&mut self, dx: i32, dy: i32) {
        let rows = self.rows();
        if dx != 0 {
            let len = rows[self.row].len() as i32;
            self.col = (self.col as i32 + dx).rem_euclid(len) as usize;
        }
        if dy != 0 {
            let center = key_center(rows[self.row], self.col);
            self.row = (self.row as i32 + dy).rem_euclid(rows.len() as i32) as usize;
            let target = rows[self.row];
            self.col = (0..target.len())
                .min_by(|&a, &b| (key_center(target, a) - center).abs().total_cmp(&(key_center(target, b) - center).abs()))
                .unwrap_or(0);
        }
    }

    /// A tap activates the key focused on press; a hold submits without activating that key.
    pub fn a_input(&mut self, pressed: bool, held: bool, now: f64) -> Outcome {
        if pressed {
            let key = self.focused();
            if key == Key::Done {
                return self.press(key);
            }
            self.a_press = Some((key, now));
        }
        let Some((key, since)) = self.a_press else { return Outcome::None };
        let key = if !held {
            key
        } else if now - since >= f64::from(DONE_HOLD_SECONDS) {
            Key::Done
        } else {
            return Outcome::None;
        };
        self.a_press = None;
        self.press(key)
    }

    fn press(&mut self, key: Key) -> Outcome {
        match key {
            Key::Char(c) => {
                self.type_char(c);
                if self.shift && !self.symbols {
                    self.shift = false;
                }
            }
            Key::Shift => self.shift = !self.shift,
            Key::Symbols => {
                self.symbols = !self.symbols;
                let rows = self.rows();
                self.row = self.row.min(rows.len() - 1);
                self.col = self.col.min(rows[self.row].len() - 1);
            }
            Key::Backspace => self.backspace(),
            Key::Space => self.type_char(' '),
            Key::Done => if let Some(text) = self.submit() { return Outcome::Submit(text) },
        }
        Outcome::None
    }

    /// Enter, Start, Done and holding A all confirm a draft before they
    /// can submit the field. A failed length check keeps the draft open.
    pub fn submit(&mut self) -> Option<String> {
        if self.ime.composing() {
            self.ime.accept(&mut self.text, self.max_len);
            None
        } else {
            Some(self.text.clone())
        }
    }

    pub fn type_char(&mut self, c: char) {
        self.feedback = None;
        if self.allows_ime() {
            self.ime.input(&mut self.text, self.max_len, c);
        } else {
            self.literal(c);
        }
    }

    /// Voice results have already been converted. In particular, don't
    /// interpret any English words in them as a new pinyin or romaji draft.
    pub fn dictate(&mut self, text: &str) {
        self.feedback = None;
        if !text.is_empty() && self.ime.finish_before_literal(&mut self.text, self.max_len) {
            for c in text.chars() { self.literal(c); }
        }
    }

    fn literal(&mut self, c: char) {
        if self.is_ipv4() && !(c.is_ascii_digit() || c == '.') {
            return;
        }
        if !c.is_control() && self.text.chars().count() < self.max_len {
            self.text.push(c);
            self.invalid_ipv4 = false;
            self.feedback = None;
        }
    }

    pub fn backspace(&mut self) {
        self.ime.backspace(&mut self.text);
        self.invalid_ipv4 = false;
        self.feedback = None;
    }
}

/// The center of key `i`, measured from the middle of its row (rows are centered).
pub fn key_center(row: &[Key], i: usize) -> f32 {
    let total: f32 = row.iter().map(|k| k.width()).sum();
    let before: f32 = row[..i].iter().map(|k| k.width()).sum();
    before + row[i].width() / 2.0 - total / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_shifts_and_moves_by_position() {
        let mut kb = Keyboard::passphrase("t".into(), "x".into());
        assert_eq!(kb.focused(), Key::Char('q'));
        kb.row = 4;
        kb.col = 0;
        kb.press(Key::Shift);
        kb.move_by(0, -1);
        assert_eq!(kb.focused(), Key::Char('Z'));
        kb.press(kb.focused());
        assert_eq!(kb.text, "Z");
        assert_eq!(kb.focused(), Key::Char('z'));
        kb.move_by(0, 1); // z sits over the shift key
        assert_eq!(kb.focused(), Key::Shift);
        kb.move_by(0, -1);
        kb.move_by(4, 0); // b sits over the space bar
        kb.move_by(0, 1);
        assert_eq!(kb.focused(), Key::Space);
        kb.move_by(2, 0);
        assert_eq!(kb.focused(), Key::Done);
        assert!(matches!(kb.a_input(true, true, 0.0), Outcome::Submit(t) if t == "Z"));
    }

    #[test]
    fn every_row_spans_the_grid_and_the_layers_reach_all_of_ascii() {
        let mut kb = Keyboard::passphrase("t".into(), "x".into());
        let mut typed = std::collections::BTreeSet::new();
        for (symbols, shift) in [(false, false), (false, true), (true, false)] {
            kb.symbols = symbols;
            kb.shift = shift;
            for row in kb.rows() {
                assert_eq!(row.iter().map(|k| k.width()).sum::<f32>(), COLUMNS);
                typed.extend(row.iter().filter_map(|k| if let Key::Char(c) = k { Some(*c) } else { None }));
            }
        }
        typed.insert(' ');
        assert_eq!(typed, (' '..='~').collect());
    }

    #[test]
    fn tapping_a_types_the_key_focused_at_press_on_release() {
        let mut kb = Keyboard::passphrase("t".into(), "x".into());
        assert!(matches!(kb.a_input(true, true, 0.0), Outcome::None));
        assert!(kb.text.is_empty());
        kb.move_by(1, 0);
        assert!(matches!(kb.a_input(false, false, 0.1), Outcome::None));
        assert_eq!(kb.text, "q");
    }

    #[test]
    fn holding_a_submits_once_without_typing() {
        let mut kb = Keyboard::hostname("t".into(), "gizlet");
        let threshold = f64::from(DONE_HOLD_SECONDS);
        // The press that opened the keyboard may still be held.
        assert!(matches!(kb.a_input(false, true, 0.0), Outcome::None));
        assert!(matches!(kb.a_input(false, true, threshold), Outcome::None));
        assert!(matches!(kb.a_input(false, false, threshold + 0.1), Outcome::None));

        let start = threshold + 1.0;
        assert!(matches!(kb.a_input(true, true, start), Outcome::None));
        assert!(matches!(kb.a_input(false, true, start + threshold - 0.1), Outcome::None));
        assert!(matches!(kb.a_input(false, true, start + threshold), Outcome::Submit(t) if t == "gizlet"));
        assert!(matches!(kb.a_input(false, true, start + threshold + 0.1), Outcome::None));
        assert!(matches!(kb.a_input(false, false, start + threshold + 0.2), Outcome::None));
        assert_eq!(kb.text, "gizlet");
    }

    #[test]
    fn ime_is_limited_to_free_text_even_when_a_password_is_visible() {
        for mut kb in [
            Keyboard::passphrase("".into(), "".into()),
            Keyboard::ssh_password("".into(), ""),
            Keyboard::pin("".into(), Pin::New),
            Keyboard::hostname("".into(), ""),
            Keyboard::ipv4("".into(), crate::system::IpField::Address, ""),
            Keyboard::lan_join_code("".into()),
            Keyboard::text("".into(), Purpose::StoreLink(StoreLink::Github), ""),
            Keyboard::text("".into(), Purpose::PrinterAddress, ""),
        ] {
            kb.masked = false;
            assert!(!kb.allows_ime());
            kb.type_char('n');
            assert!(!kb.ime.composing());
            assert_eq!(kb.text, if kb.is_ipv4() { "" } else { "n" });
        }
    }

    #[test]
    fn ime_taps_hold_and_dictation_keep_the_field_editable() {
        use crate::input::Action;
        let mut kb = Keyboard::profile_name("".into(), None, "");
        assert!(kb.allows_ime());
        kb.ime.control(crate::ime::action(Action::Select).unwrap());
        for (row, col) in [(3, 5), (1, 7)] { // n i
            kb.row = row;
            kb.col = col;
            kb.a_input(true, true, 0.0);
            kb.a_input(false, false, 0.1);
        }
        assert_eq!(kb.ime.reading(), "ni");
        assert!(kb.text.is_empty());
        kb.a_input(true, true, 1.0);
        assert!(matches!(kb.a_input(false, true, 4.0), Outcome::None));
        kb.a_input(false, false, 4.1);
        assert_eq!(kb.text, "你");
        for c in "hao".chars() { kb.type_char(c); }
        kb.dictate("Gizlet 日本");
        assert_eq!(kb.text, "你好Gizlet 日本");
        assert!(!kb.ime.composing());
        kb.ime.control(crate::ime::action(Action::Select).unwrap());
        for c in "ge-mu".chars() { kb.type_char(c); }
        kb.ime.control(crate::ime::action(Action::R).unwrap());
        assert!(matches!(kb.press(Key::Done), Outcome::None));
        assert!(matches!(kb.press(Key::Done), Outcome::Submit(s) if s == "你好Gizlet 日本ゲーム"));
    }

    #[test]
    fn keyboard_sessions_carry_nonzero_process_tag_and_unique_ids() {
        let a = Keyboard::text("A".into(), Purpose::StoreSearch, "");
        let b = Keyboard::text("B".into(), Purpose::StoreSearch, "");
        assert_ne!(a.session_id >> 32, 0);
        assert_eq!(a.session_id >> 32, b.session_id >> 32);
        assert_ne!(a.session_id, b.session_id);
    }
}
