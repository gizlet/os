//! State machine and async tasks for `我的口袋 → 截图` (`HomeView::Screenshots`)
//! and the `Settings → Storage` screenshots shortcut.

use super::{App, Category, Dialog, DialogAction, HomeView, Page, Sfx};
use crate::i18n::T;
use crate::input::Action;
use gizlet_base::profiles::Profiles;
use gizlet_screenshots::{
    export, store, ExportSummary, ExportTarget, ExportTargetKind, ScreenshotEntry, ScreenshotIndex,
    ScreenshotSource,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

const RESCAN_STALE_SECS: f64 = 3.0;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ShotFilter {
    #[default]
    All,
    System,
    App(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShotAction {
    Export(ExportTarget),
    Delete,
}

enum ShotOpResult {
    Scanned {
        profile_dir: PathBuf,
        index: ScreenshotIndex,
        targets: Vec<ExportTarget>,
    },
    Exported(Result<ExportSummary, String>),
    Deleted {
        path: PathBuf,
        res: Result<(), String>,
    },
}

pub struct ScreenshotsState {
    pub profile_dir: Option<PathBuf>,
    pub index: ScreenshotIndex,
    pub targets: Vec<ExportTarget>,
    pub loaded: bool,
    pub scanning: bool,
    pub exporting: bool,
    pub last_scan: f64,
    pub filter: ShotFilter,
    pub grid_sel: usize,
    pub fullscreen: bool,
    pub hud_visible: bool,
    pub action_sheet: bool,
    pub action_sel: usize,
    pub return_to_storage: bool,
    pending_evict: Vec<PathBuf>,
    scan_rx: Option<Receiver<ShotOpResult>>,
    export_rx: Option<Receiver<ShotOpResult>>,
    delete_rxs: Vec<Receiver<ShotOpResult>>,
}

impl Default for ScreenshotsState {
    fn default() -> Self {
        Self {
            profile_dir: None,
            index: ScreenshotIndex::default(),
            targets: Vec::new(),
            loaded: false,
            scanning: false,
            exporting: false,
            last_scan: f64::NEG_INFINITY,
            filter: ShotFilter::All,
            grid_sel: 0,
            fullscreen: false,
            hud_visible: true,
            action_sheet: false,
            action_sel: 0,
            return_to_storage: false,
            pending_evict: Vec::new(),
            scan_rx: None,
            export_rx: None,
            delete_rxs: Vec::new(),
        }
    }
}

impl ScreenshotsState {
    pub fn total_count(&self) -> usize {
        self.index.items.len()
    }

    pub fn filtered_indices(&self) -> Vec<usize> {
        self.index
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let keep = match &self.filter {
                    ShotFilter::All => true,
                    ShotFilter::System => item.source == ScreenshotSource::System,
                    ShotFilter::App(id) => item.app_id == *id,
                };
                keep.then_some(i)
            })
            .collect()
    }

    pub fn selected_entry(&self) -> Option<&ScreenshotEntry> {
        let filtered = self.filtered_indices();
        if filtered.is_empty() {
            return None;
        }
        let idx = filtered[self.grid_sel.min(filtered.len() - 1)];
        self.index.items.get(idx)
    }

    pub fn available_filters(&self, all_label: &str, sys_label: &str) -> Vec<(ShotFilter, String, usize)> {
        let mut out = Vec::new();
        out.push((ShotFilter::All, all_label.to_string(), self.index.items.len()));
        let sys_count = self
            .index
            .items
            .iter()
            .filter(|i| i.source == ScreenshotSource::System)
            .count();
        if sys_count > 0 {
            out.push((ShotFilter::System, sys_label.to_string(), sys_count));
        }
        let mut by_app: HashMap<&str, (&str, usize)> = HashMap::new();
        for item in &self.index.items {
            if item.app_id == store::SYSTEM_APP_ID {
                continue;
            }
            let entry = by_app
                .entry(item.app_id.as_str())
                .or_insert((item.app_name.as_str(), 0));
            entry.1 += 1;
        }
        let mut apps: Vec<(&str, &str, usize)> = by_app
            .into_iter()
            .map(|(id, (name, count))| (id, name, count))
            .collect();
        apps.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(b.1)));
        for (id, name, count) in apps {
            out.push((ShotFilter::App(id.to_owned()), name.to_owned(), count));
        }
        out
    }

    pub fn clamp_selection(&mut self) {
        let filtered = self.filtered_indices();
        if filtered.is_empty() {
            if self.filter != ShotFilter::All && !self.index.items.is_empty() {
                self.filter = ShotFilter::All;
                let total = self.index.items.len();
                self.grid_sel = self.grid_sel.min(total.saturating_sub(1));
                return;
            }
            self.grid_sel = 0;
            self.fullscreen = false;
            self.action_sheet = false;
        } else {
            self.grid_sel = self.grid_sel.min(filtered.len() - 1);
        }
    }

    pub fn fullscreen_actions(&self, kids: bool) -> Vec<ShotAction> {
        let mut actions = Vec::new();
        if !kids {
            for t in &self.targets {
                actions.push(ShotAction::Export(t.clone()));
            }
        }
        actions.push(ShotAction::Delete);
        actions
    }

    pub fn take_evictions(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.pending_evict)
    }

    pub fn busy(&self) -> bool {
        self.scanning || self.exporting
    }
}

impl App {
    pub fn screenshots_fullscreen_viewer_open(&self) -> bool {
        self.page() == Page::Home
            && self.redesign.home_view == HomeView::Screenshots
            && self.screenshots.fullscreen
    }

    pub fn screenshots_can_filter(&self) -> bool {
        self.page() == Page::Home
            && self.redesign.home_view == HomeView::Screenshots
            && !self.screenshots.index.items.is_empty()
    }

    pub fn screenshots_has_actions(&self) -> bool {
        self.page() == Page::Home
            && self.redesign.home_view == HomeView::Screenshots
            && !self.screenshots.index.items.is_empty()
            && !self.kids
    }

    pub fn drain_screenshot_evictions(&mut self) -> Vec<PathBuf> {
        self.screenshots.take_evictions()
    }

    pub fn open_home_screenshots(&mut self, from_storage: bool) {
        if self.kids {
            return;
        }
        self.pages.truncate(1);
        if self.pages.is_empty() {
            self.pages.push(Page::Home);
        } else {
            self.pages[0] = Page::Home;
        }
        self.redesign.drawer = super::Drawer::None;
        self.redesign.top_nav_focused = false;
        self.redesign.sub_nav_focused = false;
        self.redesign.home_view = HomeView::Screenshots;
        self.redesign.home_platform = None;
        self.screenshots.fullscreen = false;
        self.screenshots.action_sheet = false;
        self.screenshots.return_to_storage = from_storage;
        self.request_screenshots_scan(true);
        self.revision += 1;
    }

    pub fn request_screenshots_scan(&mut self, force: bool) {
        if self.screenshots.scanning {
            return;
        }
        if !force && self.screenshots.loaded && (self.time - self.screenshots.last_scan) < RESCAN_STALE_SECS {
            return;
        }
        self.screenshots.scanning = true;
        self.screenshots.last_scan = self.time;
        let prefix = self.prefix.clone();
        let lang = self.lang_code().to_owned();
        let app_names: HashMap<String, String> = self
            .apps
            .iter()
            .map(|a| (a.id().to_owned(), a.manifest.name_for(&lang).to_owned()))
            .collect();
        let (tx, rx) = mpsc::channel();
        self.screenshots.scan_rx = Some(rx);
        std::thread::Builder::new()
            .name("gizlet-shot-scan".into())
            .spawn(move || {
                let profile_dir = Profiles::new(prefix.clone()).current_dir_or_mount();
                let index = store::list_screenshots(&profile_dir, &app_names);
                let targets = export::detect_export_targets(&prefix);
                let _ = tx.send(ShotOpResult::Scanned { profile_dir, index, targets });
            })
            .ok();
    }

    pub(super) fn start_screenshots_export(&mut self, target_kind: ExportTargetKind, single: Option<PathBuf>) {
        if self.kids || self.screenshots.exporting {
            return;
        }
        let Some(target) = self
            .screenshots
            .targets
            .iter()
            .find(|t| t.kind == target_kind)
            .cloned()
        else {
            self.toast(self.t(T::ScreenshotsExportNone));
            return;
        };
        let entries: Vec<ScreenshotEntry> = if let Some(path) = single {
            self.screenshots
                .index
                .items
                .iter()
                .filter(|e| e.path == path)
                .cloned()
                .collect()
        } else {
            self.screenshots
                .filtered_indices()
                .into_iter()
                .filter_map(|i| self.screenshots.index.items.get(i).cloned())
                .collect()
        };
        if entries.is_empty() {
            return;
        }
        self.screenshots.exporting = true;
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.screenshots.export_rx = Some(rx);
        std::thread::Builder::new()
            .name("gizlet-shot-export".into())
            .spawn(move || {
                let profile_dir = Profiles::new(prefix).current_dir_or_mount();
                let res = export::export_entries(&profile_dir, &entries, &target);
                let _ = tx.send(ShotOpResult::Exported(res));
            })
            .ok();
        self.revision += 1;
    }

    pub(super) fn start_screenshot_delete(&mut self, path: PathBuf) {
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.screenshots.delete_rxs.push(rx);
        std::thread::Builder::new()
            .name("gizlet-shot-del".into())
            .spawn(move || {
                let profile_dir = Profiles::new(prefix).current_dir_or_mount();
                let res = store::delete_screenshot(&profile_dir, &path);
                let _ = tx.send(ShotOpResult::Deleted { path, res });
            })
            .ok();
        self.revision += 1;
    }

    pub(super) fn poll_screenshots(&mut self) {
        let mut results = Vec::new();
        if let Some(rx) = self.screenshots.scan_rx.as_ref() {
            match rx.try_recv() {
                Ok(r) => {
                    results.push(r);
                    self.screenshots.scan_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.screenshots.scan_rx = None;
                    self.screenshots.scanning = false;
                }
            }
        }
        if let Some(rx) = self.screenshots.export_rx.as_ref() {
            match rx.try_recv() {
                Ok(r) => {
                    results.push(r);
                    self.screenshots.export_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.screenshots.export_rx = None;
                    self.screenshots.exporting = false;
                }
            }
        }
        self.screenshots.delete_rxs.retain(|rx| match rx.try_recv() {
            Ok(r) => {
                results.push(r);
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => false,
        });
        for res in results {
            match res {
                ShotOpResult::Scanned { profile_dir, index, targets } => {
                    self.screenshots.scanning = false;
                    self.screenshots.loaded = true;
                    self.screenshots.profile_dir = Some(profile_dir);
                    self.screenshots.index = index;
                    self.screenshots.targets = targets;
                    self.screenshots.clamp_selection();
                    self.revision += 1;
                }
                ShotOpResult::Exported(outcome) => {
                    self.screenshots.exporting = false;
                    match outcome {
                        Ok(summary) => {
                            let target_name = match summary.target {
                                ExportTargetKind::Tf2 => "TF2",
                                ExportTargetKind::Tf1 => "TF1",
                            };
                            self.toast(T::ScreenshotsExportDone.fmt(
                                self.lang(),
                                &[
                                    &summary.copied.to_string(),
                                    target_name,
                                    &summary.skipped.to_string(),
                                ],
                            ));
                        }
                        Err(e) => self.toast(T::Failed.fmt(self.lang(), &[&e])),
                    }
                    self.revision += 1;
                }
                ShotOpResult::Deleted { path, res } => {
                    match res {
                        Ok(()) => {
                            self.screenshots.index.items.retain(|e| e.path != path);
                            self.screenshots.index.total_bytes =
                                self.screenshots.index.items.iter().map(|e| e.size).sum();
                            self.screenshots.pending_evict.push(path);
                            self.screenshots.action_sheet = false;
                            self.screenshots.clamp_selection();
                            self.toast(self.t(T::ScreenshotsDeleted));
                        }
                        Err(e) => self.toast(T::Failed.fmt(self.lang(), &[&e])),
                    }
                    self.revision += 1;
                }
            }
        }
    }

    pub(super) fn trigger_export_all_screenshots(&mut self) {
        if self.kids || self.screenshots.exporting {
            return;
        }
        let targets = self.screenshots.targets.clone();
        match targets.as_slice() {
            [] => self.toast(self.t(T::ScreenshotsExportNone)),
            [only] => self.start_screenshots_export(only.kind, None),
            _ => {
                let mut buttons = Vec::new();
                for t in &targets {
                    let lbl = match t.kind {
                        ExportTargetKind::Tf2 => self.t(T::ScreenshotsExportTf2).to_string(),
                        ExportTargetKind::Tf1 => self.t(T::ScreenshotsExportTf1).to_string(),
                    };
                    buttons.push((
                        lbl,
                        DialogAction::ExportScreenshots {
                            target: t.kind,
                            single: None,
                        },
                    ));
                }
                buttons.push((self.t(T::Cancel).into(), DialogAction::Close));
                self.dialog = Some(Dialog {
                    title: self.t(T::ScreenshotsExportAll).into(),
                    details: Vec::new(),
                    warning: None,
                    buttons,
                    focus: 0,
                    opened: self.time,
                });
                self.revision += 1;
            }
        }
    }

    pub(super) fn screenshots_grid_input(&mut self, a: Action) -> bool {
        let filtered = self.screenshots.filtered_indices();
        let total = filtered.len();
        let cols = self.display_cols();
        if total > 0 {
            self.screenshots.grid_sel = self.screenshots.grid_sel.min(total - 1);
        } else {
            self.screenshots.grid_sel = 0;
        }
        let cur = self.screenshots.grid_sel;
        match a {
            Action::B if self.screenshots.return_to_storage => {
                self.screenshots.return_to_storage = false;
                self.ui_sound(Sfx::Back);
                self.open_settings_cat_focus(Category::Storage, true);
                return true;
            }
            Action::B if self.opened_for.as_ref().is_some_and(|o| o.is_home_screenshots()) => {
                self.ui_sound(Sfx::Back);
                self.redesign.home_view = HomeView::Shelf;
                self.revision += 1;
                return true;
            }
            Action::Up if total == 0 || cur < cols => {
                self.enter_sub_or_top_nav();
                return true;
            }
            Action::Up | Action::Down | Action::Left | Action::Right if total > 0 => {
                let next = super::grid_step_by(cur, total, a, cols, cols * 2);
                if next != cur {
                    self.screenshots.grid_sel = next;
                    let pan = ((next % cols) as f32 / (cols.saturating_sub(1).max(1)) as f32 * 2.0 - 1.0) * 0.7;
                    self.revision += 1;
                    self.ui_sound_at(Sfx::Move, pan);
                } else {
                    self.ui_sound(Sfx::Edge);
                }
            }
            Action::A | Action::Start if total > 0 => {
                self.screenshots.fullscreen = true;
                self.screenshots.hud_visible = true;
                self.screenshots.action_sheet = false;
                self.screenshots.action_sel = 0;
                self.revision += 1;
                self.ui_sound(Sfx::Confirm);
                return true;
            }
            Action::X if !self.screenshots.index.items.is_empty() => {
                let filters = self.screenshots.available_filters(
                    self.t(T::ScreenshotsFilterAll),
                    self.t(T::ScreenshotsFilterSystem),
                );
                if filters.len() > 1 {
                    let pos = filters
                        .iter()
                        .position(|(f, _, _)| *f == self.screenshots.filter)
                        .unwrap_or(0);
                    let next = (pos + 1) % filters.len();
                    self.screenshots.filter = filters[next].0.clone();
                    self.screenshots.grid_sel = 0;
                    self.revision += 1;
                    self.ui_sound(Sfx::Tab);
                } else {
                    self.ui_sound(Sfx::Edge);
                }
                return true;
            }
            Action::Y if total > 0 && !self.kids => {
                self.ui_sound(Sfx::Confirm);
                self.trigger_export_all_screenshots();
                return true;
            }
            _ => {}
        }
        false
    }

    pub(super) fn screenshots_fullscreen_input(&mut self, actions: &[Action]) {
        let filtered = self.screenshots.filtered_indices();
        let total = filtered.len();
        if total == 0 {
            self.screenshots.fullscreen = false;
            self.screenshots.action_sheet = false;
            self.revision += 1;
            return;
        }
        self.screenshots.grid_sel = self.screenshots.grid_sel.min(total - 1);

        for &a in actions {
            if self.screenshots.action_sheet {
                let opts = self.screenshots.fullscreen_actions(self.kids);
                let n = opts.len().max(1);
                match a {
                    Action::B | Action::X => {
                        self.screenshots.action_sheet = false;
                        self.revision += 1;
                        self.ui_sound(Sfx::Back);
                    }
                    Action::Up => {
                        self.screenshots.action_sel = (self.screenshots.action_sel + n - 1) % n;
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    }
                    Action::Down => {
                        self.screenshots.action_sel = (self.screenshots.action_sel + 1) % n;
                        self.revision += 1;
                        self.ui_sound(Sfx::Move);
                    }
                    Action::A | Action::Start => {
                        let chosen = opts.get(self.screenshots.action_sel).cloned();
                        self.screenshots.action_sheet = false;
                        if let (Some(act), Some(entry)) = (chosen, self.screenshots.selected_entry().cloned()) {
                            match act {
                                ShotAction::Export(target) => {
                                    self.ui_sound(Sfx::Confirm);
                                    self.start_screenshots_export(target.kind, Some(entry.path));
                                }
                                ShotAction::Delete => {
                                    self.ui_sound(Sfx::Confirm);
                                    let name = entry
                                        .path
                                        .file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_default();
                                    self.dialog = Some(Dialog {
                                        title: self.t(T::ScreenshotsDeleteConfirm).into(),
                                        details: vec![super::DialogDetail { text: name, danger: false }],
                                        warning: None,
                                        buttons: vec![
                                            (self.t(T::Cancel).into(), DialogAction::Close),
                                            (
                                                self.t(T::ScreenshotsDelete).into(),
                                                DialogAction::DeleteScreenshot(entry.path),
                                            ),
                                        ],
                                        focus: 0,
                                        opened: self.time,
                                    });
                                }
                            }
                        }
                        self.revision += 1;
                        return;
                    }
                    _ => {}
                }
                continue;
            }

            match a {
                Action::B => {
                    self.screenshots.fullscreen = false;
                    self.screenshots.action_sheet = false;
                    self.revision += 1;
                    self.ui_sound(Sfx::Back);
                    return;
                }
                Action::Left | Action::L => {
                    if total > 1 {
                        self.screenshots.grid_sel = (self.screenshots.grid_sel + total - 1) % total;
                        self.revision += 1;
                        self.ui_sound_at(Sfx::Move, -0.5);
                    } else {
                        self.ui_sound(Sfx::Edge);
                    }
                }
                Action::Right | Action::R => {
                    if total > 1 {
                        self.screenshots.grid_sel = (self.screenshots.grid_sel + 1) % total;
                        self.revision += 1;
                        self.ui_sound_at(Sfx::Move, 0.5);
                    } else {
                        self.ui_sound(Sfx::Edge);
                    }
                }
                Action::Y => {
                    self.screenshots.hud_visible = !self.screenshots.hud_visible;
                    self.revision += 1;
                    self.ui_sound(Sfx::Tab);
                }
                Action::X | Action::A | Action::Start => {
                    self.screenshots.action_sheet = true;
                    self.screenshots.action_sel = 0;
                    self.revision += 1;
                    self.ui_sound(Sfx::Confirm);
                }
                _ => {}
            }
        }
    }
}
