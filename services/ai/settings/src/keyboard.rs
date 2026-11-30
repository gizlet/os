//! The on-screen keyboard: a grid the D-pad moves over, which a physical
//! keyboard can also type into. Its layout follows the launcher's.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Char(char),
    Shift,
    Symbols,
    Space,
    Backspace,
    Done,
}

impl Key {
    /// Width in key units; every row is ten units wide.
    pub fn width(self) -> f32 {
        match self {
            Key::Char(_) => 1.0,
            Key::Shift | Key::Symbols | Key::Backspace => 1.5,
            Key::Done => 2.0,
            Key::Space => 3.5,
        }
    }
}

pub const COLUMNS: f32 = 10.0;
const LETTERS: [&str; 4] = ["1234567890", "qwertyuiop", "asdfghjkl@", "zxcvbnm.-_"];
const SYMBOLS: [&str; 4] = ["1234567890", "!@#$%^&*()", "`~=+[]{}\\|", ";:'\",./<>?"];

#[derive(Clone, Debug)]
pub struct Keyboard {
    /// The field being edited.
    pub id: String,
    pub title: String,
    pub text: String,
    pub secret: bool,
    /// Whether the text is hidden now.
    pub masked: bool,
    pub shift: bool,
    pub symbols: bool,
    pub row: usize,
    pub col: usize,
    pub max: usize,
}

/// What a key press did.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    None,
    Submit(String),
}

impl Keyboard {
    pub fn new(id: String, title: String, current: &str, secret: bool, max: usize) -> Keyboard {
        let text = if secret { String::new() } else { current.chars().take(max).collect() };
        Keyboard { id, title, text, secret, masked: secret, shift: false, symbols: false, row: 1, col: 0, max }
    }

    pub fn rows(&self) -> Vec<Vec<Key>> {
        let layer = if self.symbols { SYMBOLS } else { LETTERS };
        let mut rows: Vec<Vec<Key>> = layer
            .iter()
            .map(|r| r.chars().map(|c| Key::Char(if self.shift && !self.symbols { c.to_ascii_uppercase() } else { c })).collect())
            .collect();
        rows.push(vec![Key::Shift, Key::Symbols, Key::Space, Key::Backspace, Key::Done]);
        rows
    }

    pub fn focused(&self) -> Key {
        let rows = self.rows();
        let row = &rows[self.row.min(rows.len() - 1)];
        row[self.col.min(row.len() - 1)]
    }

    /// Moves the focus, keeping it over the same place on the next row.
    pub fn move_by(&mut self, dx: i32, dy: i32) {
        let rows = self.rows();
        if dx != 0 {
            let n = rows[self.row].len() as i32;
            self.col = (self.col as i32 + dx).rem_euclid(n) as usize;
        }
        if dy != 0 {
            let x = center(&rows[self.row], self.col);
            self.row = (self.row as i32 + dy).rem_euclid(rows.len() as i32) as usize;
            let row = &rows[self.row];
            self.col = (0..row.len()).min_by(|&a, &b| (center(row, a) - x).abs().total_cmp(&(center(row, b) - x).abs())).unwrap_or(0);
        }
    }

    pub fn type_char(&mut self, c: char) {
        if self.text.chars().count() < self.max && !c.is_control() {
            self.text.push(c);
        }
    }

    pub fn backspace(&mut self) {
        self.text.pop();
    }

    /// Presses the focused key.
    pub fn press(&mut self) -> Outcome {
        match self.focused() {
            Key::Char(c) => {
                self.type_char(c);
                self.shift = false;
            }
            Key::Shift => self.shift = !self.shift,
            Key::Symbols => self.symbols = !self.symbols,
            Key::Space => self.type_char(' '),
            Key::Backspace => self.backspace(),
            Key::Done => return Outcome::Submit(self.text.clone()),
        }
        Outcome::None
    }
}

/// The middle of key `i` of `row`, in key units.
pub fn center(row: &[Key], i: usize) -> f32 {
    row[..i].iter().map(|k| k.width()).sum::<f32>() + row[i].width() / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_is_as_wide() {
        let kb = Keyboard::new("x".into(), String::new(), "", false, 10);
        for row in kb.rows() {
            assert_eq!(row.iter().map(|k| k.width()).sum::<f32>(), COLUMNS);
        }
    }

    #[test]
    fn types_shifts_and_submits() {
        let mut kb = Keyboard::new("hostname".into(), "Name".into(), "r36", false, 5);
        assert_eq!(kb.focused(), Key::Char('q'));
        kb.row = 4;
        kb.col = 0;
        kb.press();
        kb.row = 1;
        kb.press();
        assert_eq!(kb.text, "r36Q");
        kb.press();
        kb.press();
        assert_eq!(kb.text, "r36Qq", "at most five characters");
        kb.move_by(0, 3);
        assert_eq!(kb.focused(), Key::Shift, "down from the left lands on the left");
        kb.move_by(9, 0);
        kb.move_by(-5, 0);
        assert_eq!(kb.focused(), Key::Done, "left wraps around");
        assert_eq!(kb.press(), Outcome::Submit("r36Qq".into()));
    }

    #[test]
    fn a_secret_starts_empty_and_hidden() {
        let kb = Keyboard::new("authkey".into(), "Key".into(), "old", true, 200);
        assert!(kb.text.is_empty() && kb.masked);
    }
}
