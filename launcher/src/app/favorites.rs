//! Home's temporary favorites editor. Only Start commits the draft to this profile.

use super::{Action, App, HomeRow, Input, Page, T, GRID_COLUMNS, GRID_PAGE_SIZE};
use std::collections::HashSet;
use std::ops::Range;

#[derive(Default)]
pub struct FavoriteOrder {
    /// IDs visible on entry, independent of library rescans and recent launches.
    ids: Vec<String>,
    /// Indices into `ids`, in draft order. A pickup saves just this permutation for B.
    slots: Vec<usize>,
    pickup: Option<Vec<usize>>,
    pub focus: usize,
    first: usize,
    /// Last insertion in the current viewport, for the icons sliding into their new places.
    pub shift: Option<(usize, usize, f64)>,
}

impl FavoriteOrder {
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn visible(&self) -> Range<usize> {
        self.first..(self.first + GRID_PAGE_SIZE).min(self.len())
    }

    pub fn id(&self, index: usize) -> &str {
        &self.ids[self.slots[index]]
    }

    pub fn changed(&self) -> bool {
        !self.slots.is_sorted()
    }

    pub fn carrying(&self) -> bool {
        self.pickup.is_some()
    }

    fn follow(&mut self) {
        let row = self.focus / GRID_COLUMNS;
        let last = self.len().saturating_sub(1) / GRID_COLUMNS;
        let first = (self.first / GRID_COLUMNS).clamp(row.saturating_sub(1), row.min(last.saturating_sub(1)));
        self.first = first * GRID_COLUMNS;
    }

    fn move_to(&mut self, to: usize, insert: bool, now: f64) {
        if to >= self.len() || to == self.focus {
            return;
        }
        let from = self.focus;
        self.focus = to;
        self.follow();
        if insert {
            let item = self.slots.remove(from);
            self.slots.insert(to, item);
        }
        self.shift = (insert && self.visible().contains(&from)).then_some((from, to, now));
    }

    fn retain_visible(&mut self, visible: &HashSet<&str>) {
        let selected = self.slots.get(self.focus).copied();
        let keep = |&i: &usize| visible.contains(self.ids[i].as_str());
        self.slots.retain(keep);
        if let Some(at) = self.slots.iter().position(|&i| Some(i) == selected) {
            self.focus = at;
            if let Some(before) = &mut self.pickup {
                before.retain(keep);
            }
        } else {
            self.focus = self.focus.min(self.len().saturating_sub(1));
            self.pickup = None;
        }
        if self.len() < 2 {
            self.pickup = None;
        }
        self.shift = None;
        self.follow();
    }
}

impl App {
    pub(super) fn open_favorite_order(&mut self) {
        let ids: Vec<_> = self.favorites().iter().map(|p| p.id().to_owned()).collect();
        self.favorite_order = FavoriteOrder {
            focus: self.home_tile.min(ids.len() - 1),
            slots: (0..ids.len()).collect(),
            ids,
            ..Default::default()
        };
        self.favorite_order.follow();
        self.push(Page::FavoriteOrder);
    }

    /// Reconcile against Home after an app, service or inbox change and again at commit.
    /// New stars and previously hidden packages never join the in-progress edit.
    pub(super) fn refresh_favorite_order(&mut self) {
        let mut draft = std::mem::take(&mut self.favorite_order);
        let visible = self.favorites().into_iter().map(|p| p.id()).collect();
        draft.retain_visible(&visible);
        self.favorite_order = draft;
    }

    fn finish_favorite_order(&mut self, save: bool) {
        self.refresh_favorite_order();
        let draft = &self.favorite_order;
        if save && draft.changed() {
            // Only fill the latest slots still occupied by editable IDs. Hidden and
            // newly arrived favorites stay exactly where this profile put them.
            let ordered = draft.slots.iter().map(|&i| draft.ids[i].as_str());
            let editable: HashSet<_> = ordered.clone().collect();
            let mut settings = self.settings.clone();
            let slots = settings.favorites.iter_mut().filter(|id| editable.contains(id.as_str()));
            for (slot, id) in slots.zip(ordered) {
                id.clone_into(slot);
            }
            // The Launcher alone writes settings.ini. As with inbox stars, drain older
            // asynchronous preference writes before acknowledging the atomic save.
            self.bg_writer.flush();
            if let Err(error) = settings.save(&self.settings_path) {
                eprintln!("Gizlet launcher: cannot save favorite order: {error}");
                self.toast(self.t(T::FavoritesSaveFailed));
                return;
            }
            self.settings = settings;
        }
        let draft = std::mem::take(&mut self.favorite_order);
        self.pages.pop();
        self.home_row = HomeRow::Tiles;
        self.refocus_favorites(draft.slots.get(draft.focus).map(|&i| draft.ids[i].as_str()));
        if save && draft.changed() {
            self.toast(self.t(T::FavoritesSaved));
        }
    }

    pub(super) fn favorite_order_input(&mut self, input: &Input) {
        for &action in &input.pressed {
            let draft = &mut self.favorite_order;
            let at = draft.focus;
            match action {
                Action::Start => return self.finish_favorite_order(true),
                Action::B => {
                    let Some(before) = draft.pickup.take() else { return self.finish_favorite_order(false) };
                    let origin = before.iter().position(|&i| i == draft.slots[at]).unwrap();
                    draft.move_to(origin, true, self.time);
                }
                _ if draft.len() < 2 => {}
                Action::A => {
                    if draft.pickup.take().is_none() {
                        draft.pickup = Some(draft.slots.clone());
                    }
                }
                Action::X if at > 0 => {
                    draft.move_to(0, true, self.time);
                    draft.pickup = None;
                }
                Action::Left | Action::Right | Action::Up | Action::Down => {
                    let to = match action {
                        Action::Left => at.saturating_sub(1),
                        Action::Right => at + 1,
                        Action::Up if at >= GRID_COLUMNS => at - GRID_COLUMNS,
                        Action::Down => at + GRID_COLUMNS,
                        _ => at,
                    };
                    draft.move_to(to, draft.carrying(), self.time);
                }
                _ => {}
            }
        }
    }
}
