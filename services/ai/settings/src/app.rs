//! The settings page: what the helper reports, the focus, and what A, B and
//! the D-pad do with it, then drawing it.

use crate::draw::{alpha, mix, pal, Painter, Weight, H, W};
use crate::helper::{self, Done};
use crate::input::{Button, Controls};
use crate::keyboard::{self, Key, Keyboard, Outcome};
use crate::page::{Action, Page, Qr, Row};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};

const TOP_H: f32 = 92.0;
const BOTTOM_H: f32 = 72.0;
const MARGIN: f32 = 64.0;
const ROW_H: f32 = 66.0;
const PAD: f32 = 22.0;
const BODY_SIZE: f32 = 21.0;
const BODY_LINE: f32 = 30.0;
/// The side of a QR code's white square.
const QR_SIDE: f32 = 250.0;
const TOAST_SECONDS: f64 = 4.0;

/// This program's own words; the page's come from the helper.
#[derive(Clone, Copy)]
pub enum T {
    Exit,
    Back,
    Select,
    Close,
    Reading,
    Unreadable,
    Failed,
    Space,
    Delete,
    Done,
    Show,
    Hide,
    Ok,
}

impl T {
    pub fn get(self, zh: bool) -> &'static str {
        let (en, cn) = match self {
            T::Exit => ("Exit", "退出"),
            T::Back => ("Back", "返回"),
            T::Select => ("Select", "选择"),
            T::Close => ("Close", "关闭"),
            T::Reading => ("Reading the settings", "正在读取设置"),
            T::Unreadable => ("Can't read the settings", "无法读取设置"),
            T::Failed => ("Failed: ", "失败："),
            T::Space => ("Space", "空格"),
            T::Delete => ("Delete", "删除"),
            T::Done => ("Done", "完成"),
            T::Show => ("Show", "显示"),
            T::Hide => ("Hide", "隐藏"),
            T::Ok => ("OK", "确定"),
        };
        if zh {
            cn
        } else {
            en
        }
    }
}

/// A button's question before it does what it says.
struct Confirm {
    title: String,
    label: String,
    id: String,
    danger: bool,
    /// 0 is Close, 1 the action.
    focus: usize,
}

pub struct App {
    zh: bool,
    helper: PathBuf,
    page: Option<Result<Page, String>>,
    work: Option<Receiver<Done>>,
    asked: f64,
    /// Switches turned, by ID, and their new values, until the page after them arrives.
    pending: BTreeMap<String, String>,
    /// Buttons pressed and fields submitted, by ID, shown with a spinner meanwhile.
    working: BTreeSet<String>,
    /// Changes asked for while the helper was busy, done in order.
    queued: VecDeque<Action>,
    /// The focused row's index.
    focus: usize,
    scroll: f32,
    confirm: Option<Confirm>,
    keyboard: Option<Keyboard>,
    toast: Option<(String, f64)>,
    pub quit: bool,
}

impl App {
    pub fn new(helper: PathBuf) -> App {
        let zh = std::env::var("GIZLET_LANG").is_ok_and(|l| l.to_ascii_lowercase().starts_with("zh"));
        App {
            zh,
            helper,
            page: None,
            work: None,
            asked: f64::NEG_INFINITY,
            pending: BTreeMap::new(),
            working: BTreeSet::new(),
            queued: VecDeque::new(),
            focus: 0,
            scroll: 0.0,
            confirm: None,
            keyboard: None,
            toast: None,
            quit: false,
        }
    }

    fn t(&self, t: T) -> &'static str {
        t.get(self.zh)
    }

    pub fn typing(&self) -> bool {
        self.keyboard.is_some()
    }

    fn rows(&self) -> &[Row] {
        match &self.page {
            Some(Ok(page)) => &page.rows,
            _ => &[],
        }
    }

    /// Takes in what the helper finished and asks it for more.
    pub fn update(&mut self, now: f64) {
        if let Some(work) = &self.work {
            match work.try_recv() {
                Ok(done) => self.take(done, now),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.take(Done { failed: None, page: Err("the helper stopped".into()) }, now),
            }
        }
        if self.work.is_none() {
            if let Some(action) = self.queued.pop_front() {
                self.send(Some(action), now);
            } else {
                let refresh = match &self.page {
                    Some(Ok(page)) => page.refresh,
                    _ => 3.0,
                };
                if now - self.asked >= refresh {
                    self.send(None, now);
                }
            }
        }
        if self.toast.as_ref().is_some_and(|(_, at)| now - at > TOAST_SECONDS) {
            self.toast = None;
        }
    }

    fn send(&mut self, action: Option<Action>, now: f64) {
        self.asked = now;
        self.work = Some(helper::start(self.helper.clone(), action));
    }

    fn take(&mut self, done: Done, now: f64) {
        self.work = None;
        if self.queued.is_empty() {
            self.pending.clear();
            self.working.clear();
        }
        if let Some(error) = done.failed {
            self.toast = Some((format!("{}{error}", self.t(T::Failed)), now));
        }
        // Keep the focus on the same row if it is still there.
        let focused = self.rows().get(self.focus).map(|r| (r.id().map(String::from), r.label().to_string()));
        self.page = Some(done.page);
        let rows = self.rows();
        let same = focused.and_then(|(id, label)| {
            rows.iter().position(|r| r.focusable() && if id.is_some() { r.id().map(String::from) == id } else { r.label() == label })
        });
        self.focus = same.or_else(|| self.nearest(self.focus)).unwrap_or(0);
    }

    /// The focusable row at or after `index`, else before it.
    fn nearest(&self, index: usize) -> Option<usize> {
        let rows = self.rows();
        (index..rows.len()).chain((0..index.min(rows.len())).rev()).find(|&i| rows[i].focusable())
    }

    pub fn input(&mut self, c: &Controls, now: f64) {
        if self.keyboard.is_some() {
            return self.keyboard_input(c, now);
        }
        if let Some(confirm) = &mut self.confirm {
            if [Button::Up, Button::Down, Button::Left, Button::Right].iter().any(|&b| c.pressed(b)) {
                confirm.focus = 1 - confirm.focus;
            }
            if c.pressed(Button::B) {
                self.confirm = None;
            } else if c.pressed(Button::A) {
                let confirm = self.confirm.take().expect("open");
                if confirm.focus == 1 {
                    self.act(Action::Press(confirm.id), None, now);
                }
            }
            return;
        }
        if c.pressed(Button::B) {
            self.quit = true;
            return;
        }
        let rows = self.rows();
        let up = (0..self.focus.min(rows.len())).rev().find(|&i| rows[i].focusable());
        let down = (self.focus + 1..rows.len()).find(|&i| rows[i].focusable());
        if let Some(i) = up.filter(|_| c.pressed(Button::Up)) {
            self.focus = i;
        }
        if let Some(i) = down.filter(|_| c.pressed(Button::Down)) {
            self.focus = i;
        }
        if c.pressed(Button::A) {
            if let Some(row) = self.rows().get(self.focus).cloned() {
                self.activate(row, now);
            }
        }
    }

    fn activate(&mut self, row: Row, now: f64) {
        if row.id().is_some_and(|id| self.working.contains(id)) {
            return;
        }
        match row {
            Row::Toggle { id, value, .. } => {
                let on = self.pending.get(&id).map_or(value, |v| v == "true");
                let to = (!on).to_string();
                self.act(Action::Set(id.clone(), to.clone()), Some((id, to)), now);
            }
            Row::Button { id, label, danger, confirm: Some(title) } => {
                self.confirm = Some(Confirm { title, label, id, danger, focus: 0 });
            }
            Row::Button { id, .. } => self.act(Action::Press(id), None, now),
            Row::Text { id, label, value, secret, max } => {
                self.keyboard = Some(Keyboard::new(id, label, &value, secret, max));
            }
            _ => {}
        }
    }

    /// Asks the helper for `action`, showing a switch's `pending` value meanwhile, or a spinner.
    fn act(&mut self, action: Action, pending: Option<(String, String)>, now: f64) {
        match pending {
            Some((id, value)) => {
                self.pending.insert(id, value);
            }
            None => {
                self.working.insert(action.id().to_string());
            }
        }
        if self.work.is_some() {
            // A later value for the same switch replaces one still waiting.
            if let Action::Set(id, _) = &action {
                self.queued.retain(|q| !matches!(q, Action::Set(other, _) if other == id));
            }
            self.queued.push_back(action);
        } else {
            self.send(Some(action), now);
        }
    }

    fn keyboard_input(&mut self, c: &Controls, now: f64) {
        let kb = self.keyboard.as_mut().expect("open");
        let typed = &c.typed;
        for &ch in &typed.chars {
            kb.type_char(ch);
        }
        let mut submit = None;
        let mut cancel = typed.escape;
        if typed.backspace {
            kb.backspace();
        }
        if typed.enter || c.pressed(Button::Start) {
            submit = Some(kb.text.clone());
        }
        for (b, dx, dy) in [(Button::Up, 0, -1), (Button::Down, 0, 1), (Button::Left, -1, 0), (Button::Right, 1, 0)] {
            if c.pressed(b) {
                kb.move_by(dx, dy);
            }
        }
        if c.pressed(Button::A) {
            if let Outcome::Submit(text) = kb.press() {
                submit = Some(text);
            }
        }
        if c.pressed(Button::B) {
            if kb.text.is_empty() {
                cancel = true;
            } else {
                kb.backspace();
            }
        }
        if c.pressed(Button::Y) {
            kb.type_char(' ');
        }
        if c.pressed(Button::X) && kb.secret {
            kb.masked = !kb.masked;
        }
        if cancel {
            self.keyboard = None;
        } else if let Some(text) = submit {
            let id = kb.id.clone();
            self.keyboard = None;
            self.act(Action::Set(id, text), None, now);
        }
    }

    pub fn draw(&mut self, p: &mut Painter, swapped: bool) {
        p.background();
        p.text_mid(crate::TITLE, MARGIN, TOP_H / 2.0 + 2.0, 34.0, Weight::Bold, pal::TEXT);
        let mut hints: Vec<(&str, &str)> = vec![("B", self.t(T::Exit))];
        if self.rows().get(self.focus).is_some_and(|r| matches!(r, Row::Toggle { .. } | Row::Button { .. } | Row::Text { .. })) {
            hints.push(("A", self.t(T::Select)));
        }
        self.draw_rows(p);
        if let Some((text, _)) = self.toast.clone() {
            toast(p, &text);
        }
        if self.confirm.is_some() {
            self.draw_confirm(p);
            hints = vec![("B", self.t(T::Back)), ("A", self.t(T::Ok))];
        }
        if self.keyboard.is_some() {
            hints = self.draw_keyboard(p);
        }
        draw_hints(p, &hints, swapped);
    }

    fn row_height(&self, p: &mut Painter, row: &Row, width: f32) -> f32 {
        match row {
            Row::Section { .. } => 54.0,
            Row::Notice { body, .. } if !body.is_empty() => 86.0 + body_lines(p, body, width).len() as f32 * BODY_LINE,
            Row::Notice { .. } => 70.0,
            Row::Link { .. } => QR_SIDE + 44.0,
            _ => ROW_H,
        }
    }

    fn draw_rows(&mut self, p: &mut Painter) {
        let (left, width) = (MARGIN, W - 2.0 * MARGIN);
        let (top, bottom) = (TOP_H + 10.0, H - BOTTOM_H - 6.0);
        let rows: Vec<Row> = match &self.page {
            None => vec![Row::Busy { label: self.t(T::Reading).into() }],
            Some(Err(error)) => vec![Row::Notice { label: self.t(T::Unreadable).into(), body: error.clone() }],
            Some(Ok(page)) => page.rows.clone(),
        };
        let focused = self.page.as_ref().is_some_and(|p| p.is_ok()).then_some(self.focus);
        let mut ys = Vec::with_capacity(rows.len());
        let mut y = 0.0;
        for row in &rows {
            ys.push(y);
            y += self.row_height(p, row, width);
        }
        let total = y;
        let view = bottom - top;
        let mut target = self.scroll;
        if let Some(f) = focused.filter(|&f| f < rows.len()) {
            let first = if f > 0 && matches!(rows[f - 1], Row::Section { .. }) { f - 1 } else { f };
            let end = ys.get(f + 1).copied().unwrap_or(total);
            if ys[first] < target {
                target = ys[first];
            }
            if end - target > view {
                target = end - view;
            }
        }
        target = target.clamp(0.0, (total - view).max(0.0));
        self.scroll += (target - self.scroll) * 0.35;
        if (target - self.scroll).abs() < 0.5 {
            self.scroll = target;
        }
        p.clip(0.0, top - 6.0, W, view + 12.0);
        for (i, row) in rows.iter().enumerate() {
            let y = top + ys[i] - self.scroll;
            let h = self.row_height(p, row, width);
            if y > bottom + 20.0 || y + h < top - 20.0 {
                continue;
            }
            self.draw_row(p, row, left, y, width, h, focused == Some(i) && row.focusable());
        }
        p.unclip();
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_row(&self, p: &mut Painter, row: &Row, x: f32, y: f32, w: f32, h: f32, focused: bool) {
        let cy = y + h / 2.0;
        let size = 24.0;
        match row {
            Row::Section { label } => {
                p.text(label, x + 4.0, y + h - 30.0, 22.0, Weight::Bold, pal::DIM);
                return;
            }
            Row::Notice { label, body } => {
                let card_h = h - 14.0;
                p.rect(x, y + 6.0, w, card_h, 16.0, alpha(pal::SURFACE, 0.8));
                if body.is_empty() {
                    p.text_mid(label, x + PAD, y + 6.0 + card_h / 2.0, size, Weight::Regular, pal::DIM);
                    return;
                }
                let iy = y + 6.0 + 38.0;
                p.circle(x + PAD + 16.0, iy, 16.0, alpha(pal::WARM, 0.2));
                p.text_center("!", x + PAD + 16.0, iy, 24.0, Weight::Bold, pal::WARM);
                p.text_mid(label, x + PAD + 46.0, iy, 24.0, Weight::Bold, pal::TEXT);
                for (i, line) in body_lines(p, body, w).iter().enumerate() {
                    p.text(line, x + PAD + 46.0, iy + 24.0 + i as f32 * BODY_LINE, BODY_SIZE, Weight::Regular, pal::DIM);
                }
                return;
            }
            Row::Busy { label } => {
                p.spinner(x + PAD + 10.0, cy, 11.0, 3.0, pal::ACCENT);
                p.text_mid(label, x + PAD + 34.0, cy, size, Weight::Regular, pal::DIM);
                return;
            }
            Row::Link { label, url, qr } => {
                draw_qr(p, label, url, qr, x, y, w, h, focused);
                return;
            }
            _ => {}
        }
        if focused {
            p.outline(x, y + 3.0, w, h - 6.0, 14.0, 4.0, focus_color(p), pal::SURFACE_HI);
        } else {
            p.rect(x + PAD, y + h - 1.0, w - PAD * 2.0, 1.0, 0.0, alpha(pal::LINE, 0.6));
        }
        let (lx, right) = (x + PAD, x + w - PAD);
        let working = row.id().is_some_and(|id| self.working.contains(id));
        if working {
            p.spinner(right - 12.0, cy, 11.0, 3.0, pal::ACCENT);
        }
        match row {
            Row::Info { label, value } => {
                let lw = p.measure(label, size, Weight::Regular);
                let available = (right - lx - lw - 30.0).max(60.0);
                if p.measure(value, size, Weight::Regular) > available {
                    p.text_mid(label, lx, cy - 13.0, size, Weight::Regular, pal::TEXT);
                    let v = p.fit(value, right - lx, BODY_SIZE, Weight::Regular);
                    p.text_right(&v, right, cy + 14.0, BODY_SIZE, Weight::Regular, pal::DIM);
                } else {
                    p.text_mid(label, lx, cy, size, Weight::Regular, pal::TEXT);
                    p.text_right(value, right, cy, size, Weight::Regular, pal::DIM);
                }
            }
            Row::Toggle { id, label, value } => {
                p.text_mid(label, lx, cy, size, Weight::Regular, pal::TEXT);
                let on = self.pending.get(id).map_or(*value, |v| v == "true");
                switch(p, right - 54.0, cy, on);
            }
            Row::Button { label, danger, .. } => {
                p.text_mid(label, lx, cy, size, Weight::Bold, if *danger { pal::DANGER } else { pal::ACCENT });
                if !working {
                    chevron(p, right - 8.0, cy, 22.0, alpha(pal::DIM, 0.8));
                }
            }
            Row::Text { label, value, secret, .. } => {
                if value.is_empty() {
                    p.text_mid(label, lx, cy, size, Weight::Bold, pal::ACCENT);
                } else {
                    p.text_mid(label, lx, cy, size, Weight::Regular, pal::TEXT);
                    let shown = if *secret { "•".repeat(8) } else { value.clone() };
                    let lw = p.measure(label, size, Weight::Regular);
                    let shown = p.fit(&shown, (right - 40.0 - lx - lw - 30.0).max(60.0), size, Weight::Regular);
                    p.text_right(&shown, right - 30.0, cy, size, Weight::Regular, pal::DIM);
                }
                if !working {
                    chevron(p, right - 8.0, cy, 22.0, alpha(pal::DIM, 0.8));
                }
            }
            _ => {}
        }
    }

    fn draw_confirm(&self, p: &mut Painter) {
        let Some(c) = &self.confirm else { return };
        p.rect(0.0, 0.0, W, H, 0.0, alpha(pal::BLACK, 0.55));
        let w = 600.0;
        let x = (W - w) / 2.0;
        let lines = p.wrap(&c.title, w - 96.0, 26.0, Weight::Bold);
        let title_h = 50.0 + lines.len() as f32 * 34.0;
        let h = title_h + 2.0 * 64.0 + 24.0;
        let y = (H - h) / 2.0;
        p.rect(x, y, w, h, 24.0, pal::SURFACE);
        for (i, line) in lines.iter().enumerate() {
            p.text(line, x + 48.0, y + 34.0 + i as f32 * 34.0, 26.0, Weight::Bold, pal::TEXT);
        }
        p.rect(x, y + title_h, w, 1.0, 0.0, pal::LINE);
        let close = self.t(T::Close).to_string();
        for (i, label) in [close, c.label.clone()].iter().enumerate() {
            let ry = y + title_h + 12.0 + i as f32 * 64.0;
            if c.focus == i {
                p.outline(x + 16.0, ry + 4.0, w - 32.0, 56.0, 12.0, 4.0, focus_color(p), pal::SURFACE_HI);
            }
            let color = if i == 1 && c.danger { pal::DANGER } else { pal::TEXT };
            let weight = if c.focus == i { Weight::Bold } else { Weight::Regular };
            p.text_mid(label, x + 48.0, ry + 32.0, 24.0, weight, color);
        }
    }

    fn draw_keyboard(&self, p: &mut Painter) -> Vec<(&'static str, &'static str)> {
        let Some(kb) = &self.keyboard else { return Vec::new() };
        p.rect(0.0, 0.0, W, H, 0.0, alpha(pal::BLACK, 0.45));
        let sheet = 172.0;
        p.rect(0.0, sheet, W, H - sheet + 30.0, 26.0, pal::SURFACE);
        let (x, fw) = (60.0, W - 120.0);
        p.text_mid(&kb.title, x, sheet + 40.0, 22.0, Weight::Bold, pal::TEXT);
        let fy = sheet + 68.0;
        p.rect(x, fy, fw, 58.0, 14.0, pal::SURFACE_HI);
        let shown = if kb.masked { "•".repeat(kb.text.chars().count()) } else { kb.text.clone() };
        let toggle = kb.secret.then(|| if kb.masked { self.t(T::Show) } else { self.t(T::Hide) });
        let toggle_w = toggle.map_or(0.0, |t| p.measure(t, 21.0, Weight::Regular) + 50.0);
        let mut visible = shown.clone();
        while !visible.is_empty() && p.measure(&visible, 24.0, Weight::Regular) > fw - 60.0 - toggle_w {
            visible.remove(0);
        }
        let tw = p.text_mid(&visible, x + 26.0, fy + 29.0, 24.0, Weight::Regular, pal::TEXT);
        if (p.time * 2.0) as i64 % 2 == 0 {
            p.rect(x + 28.0 + tw, fy + 14.0, 3.0, 30.0, 0.0, pal::ACCENT);
        }
        if let Some(t) = toggle {
            let right = x + fw - 22.0;
            let w = p.measure(t, 21.0, Weight::Regular);
            p.text_mid(t, right - w, fy + 29.0, 21.0, Weight::Regular, pal::DIM);
            glyph(p, "X", right - w - 22.0, fy + 29.0, 13.0);
        }
        let unit = fw / keyboard::COLUMNS;
        let ky = fy + 80.0;
        for (r, row) in kb.rows().iter().enumerate() {
            let ry = ky + r as f32 * 60.0;
            let mut ux = 0.0;
            for (c, key) in row.iter().enumerate() {
                let kx = x + ux * unit + 4.0;
                let kw = key.width() * unit - 8.0;
                ux += key.width();
                let focused = kb.row == r && kb.col == c;
                let lit = matches!(key, Key::Shift) && kb.shift || matches!(key, Key::Symbols) && kb.symbols;
                let (bg, fg) = if focused {
                    (pal::ACCENT_HI, pal::ON_ACCENT)
                } else if matches!(key, Key::Done) {
                    (pal::ACCENT, pal::ON_ACCENT)
                } else if lit {
                    (mix(pal::SURFACE_HI, pal::ACCENT, 0.35), pal::TEXT)
                } else {
                    (pal::SURFACE_HI, pal::TEXT)
                };
                p.rect(kx, ry, kw, 52.0, 10.0, bg);
                let label = match key {
                    Key::Char(ch) => ch.to_string(),
                    Key::Shift => "aA".into(),
                    Key::Symbols => (if kb.symbols { "abc" } else { "#+=" }).into(),
                    Key::Space => self.t(T::Space).into(),
                    Key::Backspace => "←".into(),
                    Key::Done => self.t(T::Done).into(),
                };
                let weight = if matches!(key, Key::Done) { Weight::Bold } else { Weight::Regular };
                p.text_center(&label, kx + kw / 2.0, ry + 26.0, 24.0, weight, fg);
            }
        }
        let mut hints = vec![("Y", self.t(T::Space)), ("B", self.t(T::Delete)), ("A", self.t(T::Select))];
        hints.insert(0, ("START", self.t(T::Done)));
        hints
    }
}

fn body_lines(p: &mut Painter, body: &str, w: f32) -> Vec<String> {
    p.wrap(body, w - PAD * 2.0 - 46.0, BODY_SIZE, Weight::Regular).into_iter().take(5).collect()
}

fn focus_color(p: &Painter) -> crate::rl::Color {
    let pulse = ((p.time * 3.0).sin() * 0.5 + 0.5) as f32;
    mix(pal::ACCENT, pal::ACCENT_HI, 0.35 + 0.4 * pulse)
}

fn switch(p: &Painter, x: f32, cy: f32, on: bool) {
    let (w, h) = (54.0, 30.0);
    p.rect(x, cy - h / 2.0, w, h, h / 2.0, if on { pal::ACCENT } else { mix(pal::LINE, pal::DIM, 0.35) });
    let kx = if on { x + w - h / 2.0 } else { x + h / 2.0 };
    p.circle(kx, cy, h / 2.0 - 4.0, pal::WHITE);
}

fn chevron(p: &Painter, cx: f32, cy: f32, s: f32, c: crate::rl::Color) {
    let t = s * 0.12;
    p.line(cx - s * 0.12, cy - s * 0.26, cx + s * 0.14, cy, t, c);
    p.line(cx + s * 0.14, cy, cx - s * 0.12, cy + s * 0.26, t, c);
}

/// A button's glyph: a letter in a circle, or a word in a pill.
fn glyph(p: &mut Painter, g: &str, cx: f32, cy: f32, r: f32) -> f32 {
    let hole = mix(pal::BG_BOTTOM, pal::BG_TOP, 0.5);
    if g.chars().count() == 1 {
        p.circle(cx, cy, r, pal::TEXT);
        p.text_center(g, cx, cy + r * 0.04, r * 1.35, Weight::Bold, hole);
        r * 2.0
    } else {
        let h = r * 2.0;
        let w = (p.measure(g, h * 0.5, Weight::Bold) + h * 0.7).max(h * 1.5);
        p.rect(cx - w / 2.0, cy - h / 2.0, w, h, h / 2.0, pal::TEXT);
        p.text_center(g, cx, cy + h * 0.03, h * 0.5, Weight::Bold, hole);
        w
    }
}

fn draw_hints(p: &mut Painter, items: &[(&str, &str)], swapped: bool) {
    let top = H - BOTTOM_H;
    p.rect(MARGIN * 0.6, top, W - MARGIN * 1.2, 1.0, 0.0, alpha(pal::LINE, 0.7));
    let cy = top + BOTTOM_H / 2.0;
    let mut x = W - MARGIN;
    for (g, label) in items.iter().rev() {
        // With A and B swapped, the button that does it is labelled with the other letter.
        let g = match (*g, swapped) {
            ("A", true) => "B",
            ("B", true) => "A",
            (g, _) => g,
        };
        x -= p.measure(label, 24.0, Weight::Regular);
        p.text_mid(label, x, cy, 24.0, Weight::Regular, pal::TEXT);
        x -= 10.0;
        let r = 14.0;
        let w = if g.chars().count() == 1 { r * 2.0 } else { (p.measure(g, r, Weight::Bold) + r * 1.4).max(r * 3.0) };
        glyph(p, g, x - w / 2.0, cy, r);
        x -= w + 30.0;
    }
}

fn toast(p: &mut Painter, text: &str) {
    let lines: Vec<String> = p.wrap(text, 760.0, 22.0, Weight::Regular).into_iter().take(3).collect();
    let w = lines.iter().map(|l| p.measure(l, 22.0, Weight::Regular)).fold(0.0, f32::max) + 56.0;
    let h = 28.0 + lines.len() as f32 * 30.0;
    let (x, y) = ((W - w) / 2.0, H - BOTTOM_H - 24.0 - h);
    p.rect(x, y, w, h, 18.0, mix(pal::SURFACE_HI, pal::BLACK, 0.15));
    for (i, line) in lines.iter().enumerate() {
        p.text(line, x + 28.0, y + 14.0 + i as f32 * 30.0, 22.0, Weight::Regular, pal::TEXT);
    }
}

/// A link as a QR code on white, with its label and the link beside it. The
/// modules are whole pixels, so a phone reads it from the handheld's screen.
#[allow(clippy::too_many_arguments)]
fn draw_qr(p: &mut Painter, label: &str, url: &str, qr: &Qr, x: f32, y: f32, w: f32, h: f32, focused: bool) {
    let card_h = h - 14.0;
    if focused {
        p.outline(x, y + 6.0, w, card_h, 16.0, 4.0, focus_color(p), pal::SURFACE_HI);
    } else {
        p.rect(x, y + 6.0, w, card_h, 16.0, alpha(pal::SURFACE, 0.8));
    }
    let (qx, qy) = (x + PAD, y + 6.0 + (card_h - QR_SIDE) / 2.0);
    p.rect(qx, qy, QR_SIDE, QR_SIDE, 12.0, pal::WHITE);
    // A quiet zone of four modules on every side.
    let modules = qr.width + 8;
    let module_px = (p.pixels(QR_SIDE) / modules as f32).floor().max(1.0);
    let m = module_px / p.scale;
    let size = m * qr.width as f32;
    let (ox, oy) = (p.snap(qx + (QR_SIDE - size) / 2.0), p.snap(qy + (QR_SIDE - size) / 2.0));
    for row in 0..qr.width {
        let mut col = 0;
        while col < qr.width {
            if !qr.at(col, row) {
                col += 1;
                continue;
            }
            let start = col;
            while col < qr.width && qr.at(col, row) {
                col += 1;
            }
            p.rect(ox + start as f32 * m, oy + row as f32 * m, (col - start) as f32 * m, m, 0.0, pal::BLACK);
        }
    }
    let tx = qx + QR_SIDE + 28.0;
    let tw = x + w - PAD - tx;
    let mut ty = qy + 8.0;
    for line in p.wrap(label, tw, 24.0, Weight::Bold).into_iter().take(3) {
        p.text(&line, tx, ty, 24.0, Weight::Bold, pal::TEXT);
        ty += 32.0;
    }
    ty += 8.0;
    let link = url.trim_start_matches("https://").trim_start_matches("http://");
    for line in p.wrap(link, tw, BODY_SIZE, Weight::Regular).into_iter().take(4) {
        p.text(&line, tx, ty, BODY_SIZE, Weight::Regular, pal::DIM);
        ty += BODY_LINE;
    }
}
