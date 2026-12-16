//! The profile's own launcher, as the built-in Launcher sees it (see `gizlet_launcher::handoff`):
//! handing it the screen, the pages opened here for it (`--open`) that hand the screen back when
//! left, the dock's way back to it and the dialog after it kept failing, choosing one for a profile,
//! and the permissions each profile grants apps (`gizlet_launcher::permissions`).

use super::{App, Category, Dialog, DialogAction, Item, ItemId, ItemValue, Page};
use crate::apps;
use crate::i18n::T;
use gizlet_launcher::handoff::{self, LauncherMode, SystemTarget, Target};
use gizlet_launcher::permissions::{self, Grants, Permission};

/// A page opened here for a launcher (`--open`): leaving it hands the screen back.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenedFor {
    /// How many pages deep it is: going back past it hands the screen back.
    depth: usize,
    /// A category of Settings: going back to the list of categories does too.
    settings_content: bool,
    /// The power menu, a dialog over home: closing it does too.
    dialog: bool,
    return_to: Target,
    /// The profile's launcher when it opened: one chosen anew meanwhile gets the screen instead.
    launcher: Option<String>,
}

/// What the person sees a permission called.
pub fn permission_title(permission: Permission) -> T {
    match permission {
        Permission::AppsRead => T::PermAppsRead,
        Permission::AppsLaunch => T::PermAppsLaunch,
        Permission::StatusRead => T::PermStatusRead,
        Permission::SystemOpen => T::PermSystemOpen,
        Permission::DeviceControl => T::PermDeviceControl,
        Permission::FsExternal => T::PermFsExternal,
        Permission::SavesManage => T::PermSavesManage,
        Permission::PackagesManage => T::PermPackagesManage,
    }
}

/// The permissions `package` declares, if it is an app.
pub fn declared(package: &apps::App) -> Vec<Permission> {
    if package.manifest.kind() == apps::Kind::App {
        permissions::parse_all(&package.manifest.permissions)
    } else {
        Vec::new()
    }
}

/// Whether `package` is offered as a launcher: an app that reads the apps here or starts them.
pub fn is_launcher_candidate(package: &apps::App) -> bool {
    declared(package).iter().any(|p| matches!(p, Permission::AppsRead | Permission::AppsLaunch))
}

/// What a profile starting `package` as its launcher grants it, unless decided before: what a
/// launcher usually needs among what it declares, never files, saves or packages.
fn launcher_grants(grants: &Grants, package: &apps::App, kids: bool) -> Option<std::collections::BTreeSet<Permission>> {
    let id = package.id();
    if grants.get(id).is_some_and(|g| g.reviewed_version.is_some()) {
        return None;
    }
    Some(declared(package).into_iter().filter(|p| p.launcher_default() && !(kids && p.kids_blocked())).collect())
}

impl App {
    /// The current profile's launcher, when it can start: installed, and allowed in kids mode.
    pub fn profile_launcher(&self) -> Option<&apps::App> {
        let id = self.settings.launcher.as_deref()?;
        let package = self.apps.iter().find(|app| app.id() == id)?;
        let profile = self.profiles.current.as_deref()?;
        self.parental.allowed(profile, id).then_some(package)
    }

    /// The name of the app `id` in the interface's language, or the ID.
    fn app_name(&self, id: &str) -> String {
        self.apps.iter().find(|app| app.id() == id).map_or_else(|| id.to_string(), |app| app.manifest.name_for(self.lang_code()).to_string())
    }

    /// Hands the screen to `target`: the session starts it once this Launcher has quit. On a
    /// computer, where no session runs, a launcher opens in a window of its own instead.
    pub fn hand_off(&mut self, target: Target) {
        if !cfg!(feature = "gizlet-os") && !cfg!(test) {
            if let Target::Launcher { id, .. } | Target::App { id, .. } = &target {
                let name = self.app_name(id);
                self.hand_screen(&id.clone(), &name);
            }
            return;
        }
        self.flush_writes();
        self.handoff = Some(target);
        self.leave = true;
    }

    /// Where the screen goes as this Launcher quits, other than an app it asked for.
    pub fn take_handoff(&mut self) -> Option<Target> {
        self.handoff.take()
    }

    /// Back to the profile's launcher: the dock's 进入〈启动器〉, or 重试 after it kept failing.
    pub(super) fn enter_profile_launcher(&mut self) {
        let Some(id) = self.profile_launcher().map(|app| app.id().to_string()) else {
            self.toast(self.t(T::HomeLauncherCleared));
            return;
        };
        if let Err(error) = handoff::launchable(&self.prefix, &id) {
            self.toast(T::Failed.fmt(self.lang(), &[&error]));
            return;
        }
        self.hand_off(Target::Launcher { id, mode: LauncherMode::Launcher });
    }

    /// Opens what `--open TARGET` names over home, for `return_to` to get the screen back once the
    /// person leaves it. A page kids mode does not offer is not opened.
    pub fn open_for_launcher(&mut self, target: &str, return_to: Option<Target>) {
        let Some(page) = SystemTarget::parse(target) else { return };
        if self.kids && !page.kids_allowed() {
            return;
        }
        let (mut settings_content, mut dialog) = (false, false);
        match &page {
            SystemTarget::Home => return,
            SystemTarget::Services => self.open_services(),
            SystemTarget::ServiceDetail(id) => self.open_service(id.clone()),
            SystemTarget::AppDetail(id) => {
                if self.apps.iter().any(|app| app.id() == id) {
                    self.open_details(id.clone(), apps::Kind::App);
                }
            }
            SystemTarget::NowPlaying => self.open_now_playing(),
            SystemTarget::Power => {
                self.power_dialog();
                dialog = self.dialog.is_some();
            }
            SystemTarget::Store => self.open_store(),
            SystemTarget::StoreUpdates => {
                self.open_store();
                self.store.show_tab(crate::storefront::RowKind::Updates);
            }
            SystemTarget::StoreSearch => {
                self.open_store();
                self.store_search_keyboard();
            }
            SystemTarget::StoreDetail(key) if key.contains('/') => {
                self.store.open(key, None);
                self.push(Page::StoreDetail);
            }
            SystemTarget::StoreDetail(key) => {
                // A short ID: the Store's page opens once gizlet.io says whose it is.
                self.open_store();
                self.store.resolve(key.clone());
            }
            SystemTarget::Settings(None) => self.push(Page::Settings),
            SystemTarget::Profiles => {
                self.open_settings_category(Category::Profiles);
                settings_content = true;
            }
            SystemTarget::Settings(Some(key)) => {
                let Some(category) = Category::ALL.into_iter().find(|c| c.key() == *key) else { return };
                self.open_settings_category(category);
                settings_content = true;
            }
        }
        if let Some(return_to) = return_to.filter(|_| dialog || self.pages.len() > 1) {
            let launcher = self.settings.launcher.clone();
            self.opened_for = Some(OpenedFor { depth: self.pages.len(), settings_content, dialog, return_to, launcher });
        }
    }

    /// Settings, open on `category`'s content.
    fn open_settings_category(&mut self, category: Category) {
        self.push(Page::Settings);
        let categories = self.categories();
        let Some(index) = categories.iter().position(|c| *c == category) else { return };
        self.focus.category = index;
        let items = self.settings_items(category);
        self.focus.item = items.iter().position(Item::focusable).unwrap_or(0);
        self.focus.in_content = true;
    }

    /// After each frame's input: hands the screen back to the launcher that opened a page here
    /// once the person leaves it, or to a launcher just chosen once they are back home.
    pub(super) fn check_launcher_return(&mut self) {
        if self.leave {
            return;
        }
        if let Some(opened) = &self.opened_for {
            let left = if opened.dialog {
                self.dialog.is_none()
            } else {
                self.pages.len() < opened.depth
                    || (opened.settings_content && self.pages.len() == opened.depth && self.page() == Page::Settings && !self.focus.in_content)
            };
            if left {
                let back = opened.return_to.clone();
                let chosen_anew = opened.launcher != self.settings.launcher;
                self.opened_for = None;
                if chosen_anew && matches!(back, Target::Launcher { mode: LauncherMode::Launcher, .. }) {
                    // The profile's launcher was chosen anew meanwhile, as Settings' 主屏启动器
                    // does: the new one gets the screen, or home stays for the built-in.
                    self.launcher_chosen = false;
                    if self.settings.launcher.is_some() {
                        self.enter_profile_launcher();
                    }
                } else {
                    self.hand_off(back);
                }
            }
            return;
        }
        let home = if self.kids { Page::Kids } else { Page::Home };
        if self.launcher_chosen && self.pages.as_slice() == [home] && self.dialog.is_none() && self.keyboard.is_none() {
            self.launcher_chosen = false;
            self.enter_profile_launcher();
        }
    }

    /// The dialog after the profile's launcher `id` failed to start time and again.
    pub fn launcher_crashed(&mut self, id: &str) {
        let title = T::LauncherCrashed.fmt(self.lang(), &[&self.app_name(id)]);
        let buttons = vec![
            (self.t(T::LauncherRetry).into(), DialogAction::LauncherRetry),
            (self.t(T::LauncherUseBuiltIn).into(), DialogAction::LauncherUseBuiltIn),
            (self.t(T::LauncherStayHere).into(), DialogAction::Close),
        ];
        self.dialog = Some(Dialog { title, buttons, focus: 0, opened: self.time });
    }

    /// The launcher dialog's buttons.
    pub(super) fn launcher_dialog_action(&mut self, action: DialogAction) {
        match action {
            DialogAction::LauncherRetry => self.enter_profile_launcher(),
            DialogAction::LauncherUseBuiltIn => self.set_current_launcher(None),
            _ => {}
        }
    }

    /// The dock's first button while the profile has a launcher: back to it.
    pub(super) fn launcher_in_dock(&self) -> bool {
        !self.kids && self.profile_launcher().is_some()
    }

    /// What the dock's launcher button says: 进入〈启动器〉.
    pub fn launcher_dock_caption(&self) -> String {
        let name = self.profile_launcher().map(|app| app.manifest.name_for(self.lang_code()).to_string()).unwrap_or_default();
        T::EnterLauncher.fmt(self.lang(), &[&name])
    }

    /// Makes `id` the current profile's launcher, or the built-in home with `None`. A launcher
    /// chosen takes the screen once the person is back home.
    pub(super) fn set_current_launcher(&mut self, id: Option<String>) {
        if self.settings.launcher == id {
            return;
        }
        self.settings.launcher = id.clone();
        self.save();
        self.revision += 1;
        match id {
            Some(id) => {
                if let Some(package) = self.apps.iter().find(|app| app.id() == id).cloned() {
                    // Decided on the grants as they are when written, which an install may have changed.
                    let kids = self.kids;
                    self.change_grants(move |grants| {
                        if let Some(granted) = launcher_grants(grants, &package, kids) {
                            grants.set_all(package.id(), &granted, &package.manifest.version, &declared(&package));
                        }
                    });
                }
                self.launcher_chosen = true;
                self.toast(T::HomeLauncherChosen.fmt(self.lang(), &[&self.app_name(&id)]));
            }
            None => {
                self.launcher_chosen = false;
                self.toast(self.t(T::HomeLauncherCleared));
            }
        }
    }

    /// Makes `id` the launcher of the profile `profile`, another than the current one: in its own
    /// `settings.ini` and grants, and for a child's profile among the apps it may open.
    fn set_profile_launcher(&mut self, profile: &str, id: Option<String>) {
        let dir = self.prefix.join("profiles").join(profile);
        let kids = self.parental.is_child(profile);
        let package = id.as_deref().and_then(|id| self.apps.iter().find(|app| app.id() == id)).cloned();
        if let (true, Some(id)) = (kids, id.as_deref()) {
            if !self.parental.allowed(profile, id) {
                let mut next = self.parental.clone();
                next.set_allowed(profile, id, true);
                self.start_parental_save(next, None, false);
            }
        }
        let chosen = id.clone();
        self.bg_writer.run_job(move || {
            let settings_path = crate::settings::settings_path(&dir);
            let mut settings = crate::settings::Settings::load(&settings_path);
            settings.launcher = chosen;
            settings.save(&settings_path)?;
            if let Some(package) = package {
                Grants::update(&Grants::path(&dir), |grants| match launcher_grants(grants, &package, kids) {
                    Some(granted) => {
                        grants.set_all(package.id(), &granted, &package.manifest.version, &declared(&package));
                        true
                    }
                    None => false,
                })?;
            }
            Ok(())
        });
        self.profile_launchers.insert(profile.to_string(), id.clone());
        self.revision += 1;
        self.toast(match id {
            Some(id) => self.app_name(&id),
            None => self.t(T::HomeLauncherCleared).into(),
        });
    }

    /// The launcher of the profile `profile`: the current one's settings, or another's file.
    fn launcher_of(&self, profile: &str) -> Option<String> {
        if self.profiles.current.as_deref() == Some(profile) {
            return self.settings.launcher.clone();
        }
        if let Some(known) = self.profile_launchers.get(profile) {
            return known.clone();
        }
        let path = crate::settings::settings_path(&self.prefix.join("profiles").join(profile));
        crate::settings::Settings::load(&path).launcher
    }

    /// The installed apps offered as launchers, by name.
    fn launcher_candidates(&self) -> Vec<&apps::App> {
        let mut candidates: Vec<&apps::App> = self.apps.iter().filter(|app| is_launcher_candidate(app)).collect();
        candidates.sort_by_key(|app| app.manifest.name_for(self.lang_code()).to_lowercase());
        candidates
    }

    /// The profile details' 主屏启动器 rows: its launcher, chosen in turn with A, and the current
    /// profile's launcher's permissions. A child's profile needs the parent PIN first.
    pub(super) fn profile_launcher_items(&self, items: &mut Vec<Item>, profile: &str, unlocked: bool) {
        if self.kids || (self.parental.kids(profile) && !unlocked) {
            return;
        }
        let l = self.lang();
        items.push(Item::section(T::HomeLauncher.get(l)));
        let launcher = self.launcher_of(profile);
        let name = launcher.as_deref().map_or_else(|| T::HomeLauncherBuiltIn.get(l).to_string(), |id| self.app_name(id));
        items.push(Item::new(ItemId::LauncherChoice, T::HomeLauncher.get(l), ItemValue::Choice(name)));
        if let (true, Some(package)) = (self.profiles.current.as_deref() == Some(profile), launcher.as_deref().and_then(|id| self.apps.iter().find(|app| app.id() == id))) {
            let declared = declared(package);
            if !declared.is_empty() {
                let granted = self.grants.count(package.id(), &declared).to_string();
                let label = T::HomeLauncherPermissions.fmt(l, &[&granted, &declared.len().to_string()]);
                items.push(Item::new(ItemId::LauncherPermissions(package.id().into()), label, ItemValue::Button));
            }
        }
        items.push(Item::notice(T::HomeLauncherHint.get(l), ""));
    }

    /// An app's details: the permissions it declares, each a switch for the current profile, and
    /// for a launcher, choosing it or trying it out.
    pub(super) fn app_launcher_items(&self, items: &mut Vec<Item>, package: &apps::App) {
        if self.kids {
            return;
        }
        let l = self.lang();
        let id = package.id();
        let declared = declared(package);
        if !declared.is_empty() {
            let granted = self.grants.granted(id);
            let count = declared.iter().filter(|p| granted.contains(p)).count();
            items.push(Item::section(T::Permissions.fmt(l, &[&count.to_string(), &declared.len().to_string()])));
            if !self.grants.unreviewed(id, &declared, &package.manifest.version).is_empty() && self.grants.get(id).is_some() {
                items.push(Item::notice(T::PermissionsNew.get(l), ""));
            }
            for permission in &declared {
                let title = permission_title(*permission).get(l);
                items.push(Item::new(ItemId::Permission(id.into(), permission.id()), title, ItemValue::Toggle(granted.contains(permission))));
            }
            let profile = self.profiles.list.iter().find(|p| self.profiles.current.as_deref() == Some(p.id.as_str())).map_or("", |p| p.label());
            items.push(Item::notice(T::PermissionsProfileOnly.fmt(l, &[profile]), ""));
        }
        if is_launcher_candidate(package) {
            items.push(Item::section(T::HomeLauncher.get(l)));
            let chosen = self.settings.launcher.as_deref() == Some(id);
            let label = if chosen { T::HomeLauncherIsSet } else { T::HomeLauncherSet };
            items.push(Item::new(ItemId::LauncherSet(id.into()), label.get(l), ItemValue::Button));
            if !chosen {
                items.push(Item::new(ItemId::LauncherTry(id.into()), T::HomeLauncherTry.get(l), ItemValue::Button));
            }
        }
    }

    /// A on one of the rows above.
    pub(super) fn activate_launcher_item(&mut self, item: &ItemId) {
        match item {
            ItemId::Permission(id, permission) => {
                let Some(package) = self.apps.iter().find(|app| app.id() == id).cloned() else { return };
                let Some(permission) = Permission::parse(permission) else { return };
                if !declared(&package).contains(&permission) {
                    return;
                }
                let on = !self.grants.granted(id).contains(&permission);
                let (id, version, all) = (id.clone(), package.manifest.version.clone(), declared(&package));
                self.change_grants(move |grants| grants.set(&id, permission, on, &version, &all));
                self.revision += 1;
            }
            ItemId::LauncherSet(id) => {
                let id = (self.settings.launcher.as_deref() != Some(id.as_str())).then(|| id.clone());
                self.set_current_launcher(id);
            }
            ItemId::LauncherTry(id) => {
                if handoff::launchable(&self.prefix, id).is_ok() {
                    self.hand_off(Target::Launcher { id: id.clone(), mode: LauncherMode::Preview });
                }
            }
            ItemId::LauncherPermissions(id) => self.open_details(id.clone(), apps::Kind::App),
            ItemId::LauncherChoice => {
                let Some(profile) = self.profile_editor.as_ref().map(|editor| editor.id.clone()) else { return };
                let unlocked = self.profile_editor.as_ref().is_some_and(|editor| editor.unlocked);
                if self.kids || (self.parental.kids(&profile) && !unlocked) {
                    return;
                }
                let current = self.launcher_of(&profile);
                let mut choices: Vec<Option<String>> = vec![None];
                choices.extend(self.launcher_candidates().into_iter().map(|app| Some(app.id().to_string())));
                if current.is_some() && !choices.contains(&current) {
                    choices.push(current.clone());
                }
                let at = choices.iter().position(|choice| *choice == current).unwrap_or(0);
                let next = choices[(at + 1) % choices.len()].clone();
                if self.profiles.current.as_deref() == Some(profile.as_str()) {
                    self.set_current_launcher(next);
                } else {
                    self.set_profile_launcher(&profile, next);
                }
            }
            _ => {}
        }
    }

    /// Changes the current profile's grants: here at once, and in its file off the UI thread, on
    /// what the file holds then and under the lock every writer of it takes, so what an install,
    /// update or uninstall wrote there stays.
    fn change_grants(&mut self, change: impl Fn(&mut Grants) + Send + 'static) {
        change(&mut self.grants);
        let path = Grants::path(self.library.profile());
        self.bg_writer.run_job(move || {
            Grants::update(&path, |grants| {
                change(grants);
                true
            })
            .map(|_| ())
        });
    }

    /// Reads the current profile's grants again: installs, updates and uninstalls change the file.
    /// An uninstall also takes its app away as every profile's launcher on disk: a later save here
    /// must not write it back, nor other profiles' launchers be shown from what was read before.
    pub(super) fn reload_grants(&mut self) {
        self.grants = Grants::load(&Grants::path(self.library.profile()));
        let installed = |id: &str| self.apps.iter().any(|app| app.id() == id);
        // Gone from the library and from the settings on disk: not one an update is replacing.
        let uninstalled = self.settings.launcher.as_deref().is_some_and(|id| {
            !installed(id) && crate::settings::Settings::load(&self.settings_path).launcher.as_deref() != Some(id)
        });
        if uninstalled {
            self.settings.launcher = None;
            self.launcher_chosen = false;
        }
        self.profile_launchers.retain(|_, id| id.as_deref().is_none_or(installed));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{Action, Input};
    use std::path::{Path, PathBuf};

    const HALL: &str = "io.gizlet.arcade-hall";

    fn prefix(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gizlet-app-launcher-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn install(prefix: &Path, id: &str, permissions: &[&str]) {
        install_at(prefix, id, "0.2.0", permissions);
    }

    fn install_at(prefix: &Path, id: &str, version: &str, permissions: &[&str]) {
        let dir = prefix.join("device/packages/apps").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = serde_json::json!({
            "schema": 3, "kind": "app", "id": id, "name": "Arcade Hall", "version": version,
            "target": apps::device_target(), "tier": "lite", "entry": "bin/hall", "permissions": permissions,
        });
        std::fs::write(dir.join(apps::MANIFEST), manifest.to_string()).unwrap();
    }

    fn press(app: &mut App, action: Action) {
        app.update(&Input { pressed: vec![action], ..Input::default() }, 0.01);
    }

    fn launcher() -> Target {
        Target::Launcher { id: HALL.into(), mode: LauncherMode::Launcher }
    }

    #[test]
    fn every_permission_has_a_title() {
        for permission in Permission::ALL {
            let zh = permission_title(permission).get(crate::settings::Language::ZhCn);
            let en = permission_title(permission).get(crate::settings::Language::En);
            assert!(!zh.is_empty() && !en.is_empty() && zh != en, "{permission:?}");
        }
    }

    #[test]
    fn a_settings_page_opened_for_a_launcher_hands_the_screen_back_when_left() {
        let root = prefix("open-settings");
        let mut app = App::with_prefix(root.clone(), None);
        app.open_for_launcher("settings/wifi", Some(launcher()));
        assert_eq!(app.page(), Page::Settings);
        assert_eq!(app.focused_category(), Category::Wifi);
        assert!(app.focus.in_content);
        press(&mut app, Action::Down);
        assert_eq!(app.take_handoff(), None, "moving about the page keeps it");
        press(&mut app, Action::B);
        assert_eq!(app.take_handoff(), Some(launcher()), "B at the page's root goes back to the launcher");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_launcher_changed_while_its_settings_page_was_open_gets_the_screen_instead() {
        const OTHER: &str = "io.gizlet.other-hall";
        let root = prefix("changed-launcher");
        install(&root, HALL, &["apps.read"]);
        install(&root, OTHER, &["apps.read"]);
        let mut app = App::with_prefix(root.clone(), None);
        app.set_current_launcher(Some(HALL.into()));
        let _ = app.take_handoff();
        // Opened from Arcade Hall, which is chosen away from while it is open.
        app.open_for_launcher("settings/wifi", Some(launcher()));
        app.set_current_launcher(Some(OTHER.into()));
        press(&mut app, Action::B);
        assert_eq!(app.take_handoff(), Some(Target::Launcher { id: OTHER.into(), mode: LauncherMode::Launcher }), "the new choice, not Arcade Hall");
        // Chosen away from for the built-in: the built-in keeps the screen, on Settings' list.
        let mut app = App::with_prefix(root.clone(), None);
        app.set_current_launcher(Some(HALL.into()));
        app.open_for_launcher("settings/wifi", Some(launcher()));
        app.set_current_launcher(None);
        press(&mut app, Action::B);
        assert_eq!(app.take_handoff(), None);
        assert_eq!(app.pages, [Page::Home, Page::Settings]);
        // Unchanged, it goes back to the launcher that opened it, as before.
        let mut app = App::with_prefix(root.clone(), None);
        app.set_current_launcher(Some(HALL.into()));
        let _ = app.take_handoff();
        app.open_for_launcher("settings/wifi", Some(launcher()));
        press(&mut app, Action::B);
        assert_eq!(app.take_handoff(), Some(launcher()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_store_page_and_unknown_or_kids_pages() {
        let root = prefix("open-store");
        let mut app = App::with_prefix(root.clone(), None);
        app.open_for_launcher("store/detail/github.com/gizlet/overeaten", Some(launcher()));
        assert_eq!(app.pages, [Page::Home, Page::StoreDetail]);
        press(&mut app, Action::B);
        assert_eq!(app.take_handoff(), Some(launcher()));
        // store/updates opens the Updates tab, once the lists are read if they are not yet.
        let mut app = App::with_prefix(root.clone(), None);
        app.open_for_launcher("store/updates", Some(launcher()));
        assert_eq!(app.pages, [Page::Home, Page::Store]);
        let updates = |app: &App| app.store.shown().map(|row| row.kind) == Some(crate::storefront::RowKind::Updates)
            || (app.store.rows.is_empty() && app.store.wanted_tab == Some(crate::storefront::RowKind::Updates));
        assert!(updates(&app));
        let mut app = App::with_prefix(root.clone(), None);
        app.open_for_launcher("shell", Some(launcher()));
        assert_eq!(app.pages, [Page::Home], "not a page here");
        app.kids = true;
        app.open_for_launcher("store", Some(launcher()));
        assert_eq!(app.pages, [Page::Home], "kids mode opens no Store");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn choosing_a_launcher_grants_what_it_needs_and_it_takes_the_screen_once_home() {
        let root = prefix("choose");
        install(&root, HALL, &["apps.read", "apps.launch", "status.read", "fs.external"]);
        let mut app = App::with_prefix(root.clone(), None);
        assert!(!app.dock().contains(&super::super::HomeButton::Launcher));
        app.open_details(HALL.into(), apps::Kind::App);
        let items = app.app_items();
        let toggles: Vec<&Item> = items.iter().filter(|item| matches!(item.id, ItemId::Permission(..))).collect();
        assert_eq!(toggles.len(), 4, "one switch per declared permission");
        assert!(toggles.iter().all(|item| item.value == ItemValue::Toggle(false)), "nothing granted yet");
        assert!(items.iter().any(|item| item.id == ItemId::LauncherSet(HALL.into())));
        app.activate_launcher_item(&ItemId::LauncherSet(HALL.into()));
        assert_eq!(app.settings.launcher.as_deref(), Some(HALL));
        let granted = app.grants.granted(HALL);
        assert_eq!(
            granted.into_iter().collect::<Vec<_>>(),
            [Permission::AppsRead, Permission::AppsLaunch, Permission::StatusRead],
            "files stay off"
        );
        assert_eq!(app.take_handoff(), None, "not while the person is on its details");
        press(&mut app, Action::B);
        assert_eq!(app.pages, [Page::Home]);
        assert_eq!(app.take_handoff(), Some(launcher()), "home again: the launcher takes the screen");
        app.flush_writes();
        let settings = crate::settings::Settings::load(&crate::settings::settings_path(app.library.profile()));
        assert_eq!(settings.launcher.as_deref(), Some(HALL));
        let saved = Grants::load(&Grants::path(app.library.profile()));
        assert_eq!(saved.granted(HALL).len(), 3);
        assert_eq!(saved.get(HALL).unwrap().reviewed_version.as_deref(), Some("0.2.0"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_permission_switch_and_the_dock_way_back() {
        let root = prefix("toggle");
        install(&root, HALL, &["apps.read", "saves.manage"]);
        let mut app = App::with_prefix(root.clone(), None);
        app.activate_launcher_item(&ItemId::Permission(HALL.into(), "saves.manage"));
        app.activate_launcher_item(&ItemId::Permission(HALL.into(), "packages.manage"));
        assert_eq!(app.grants.granted(HALL).into_iter().collect::<Vec<_>>(), [Permission::SavesManage], "only what it declares");
        app.activate_launcher_item(&ItemId::Permission(HALL.into(), "saves.manage"));
        assert!(app.grants.granted(HALL).is_empty());
        // A launcher set: the dock leads with it, and A goes back to it.
        app.set_current_launcher(Some(HALL.into()));
        app.launcher_chosen = false;
        assert_eq!(app.dock()[0], super::super::HomeButton::Launcher);
        assert!(app.launcher_dock_caption().contains("Arcade Hall"));
        app.enter_profile_launcher();
        assert_eq!(app.take_handoff(), Some(launcher()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_update_points_out_only_new_permissions_and_a_switch_keeps_the_focus() {
        let root = prefix("review");
        install(&root, HALL, &["apps.read", "saves.manage"]);
        let mut app = App::with_prefix(root.clone(), None);
        // At 0.2.0 the person grants apps.read and leaves saves.manage off.
        app.activate_launcher_item(&ItemId::Permission(HALL.into(), "apps.read"));
        app.flush_writes();
        let new = T::PermissionsNew.get(app.lang()).to_string();
        let notice = |app: &App| app.app_items().iter().any(|item| item.label == new);
        // 0.3.0 asks for the same: nothing to point out.
        install_at(&root, HALL, "0.3.0", &["apps.read", "saves.manage"]);
        let mut app = App::with_prefix(root.clone(), None);
        app.open_details(HALL.into(), apps::Kind::App);
        assert!(!notice(&app), "what was left off is not new");
        // 0.4.0 adds packages.manage: the notice shows above the switches until one answers it.
        install_at(&root, HALL, "0.4.0", &["apps.read", "saves.manage", "packages.manage"]);
        let mut app = App::with_prefix(root.clone(), None);
        app.open_details(HALL.into(), apps::Kind::App);
        assert!(notice(&app));
        let saves = ItemId::Permission(HALL.into(), "saves.manage");
        app.focus.item = app.app_items().iter().position(|item| item.id == saves).unwrap();
        press(&mut app, Action::A);
        assert!(!notice(&app), "answered");
        assert_eq!(app.app_items()[app.focus.item].id, saves, "the focus stays on the switch pressed");
        assert!(app.grants.granted(HALL).contains(&Permission::SavesManage));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_uninstalled_home_launcher_is_not_saved_back() {
        let root = prefix("uninstalled-launcher");
        install(&root, HALL, &["apps.read"]);
        let mut app = App::with_prefix(root.clone(), None);
        app.set_current_launcher(Some(HALL.into()));
        app.flush_writes();
        // Uninstalled by the Store's queue, in a process of its own.
        std::fs::remove_dir_all(root.join("device/packages/apps").join(HALL)).unwrap();
        gizlet_launcher::permissions::forget_everywhere(&root, HALL);
        app.apps = app.library.scan();
        app.reload_grants();
        assert_eq!(app.settings.launcher, None);
        // Any setting saved after does not bring it back.
        app.save();
        app.flush_writes();
        assert_eq!(crate::settings::Settings::load(&app.settings_path).launcher, None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_switch_writes_only_its_own_change_over_what_uninstalls_wrote() {
        const PLAYER: &str = "io.gizlet.player";
        let root = prefix("stale-grants");
        install(&root, HALL, &["apps.read", "fs.external"]);
        install(&root, PLAYER, &["status.read"]);
        let mut app = App::with_prefix(root.clone(), None);
        app.activate_launcher_item(&ItemId::Permission(HALL.into(), "fs.external"));
        app.flush_writes();
        let path = Grants::path(app.library.profile());
        assert!(Grants::load(&path).granted(HALL).contains(&Permission::FsExternal));
        // Uninstalled elsewhere (the Store's queue), while this Launcher still has its old grants.
        gizlet_launcher::permissions::forget_everywhere(&root, HALL);
        app.activate_launcher_item(&ItemId::Permission(PLAYER.into(), "status.read"));
        app.flush_writes();
        let saved = Grants::load(&path);
        assert!(saved.get(HALL).is_none(), "the uninstalled app's grants are not written back");
        assert!(saved.granted(PLAYER).contains(&Permission::StatusRead));
        // And the next look at the library reads them again.
        app.reload_grants();
        assert!(app.grants.get(HALL).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn after_a_launcher_kept_failing_the_person_retries_or_goes_back_to_the_system_home() {
        let root = prefix("crash");
        install(&root, HALL, &["apps.read"]);
        let mut app = App::with_prefix(root.clone(), None);
        app.set_current_launcher(Some(HALL.into()));
        app.launcher_chosen = false;
        app.launcher_crashed(HALL);
        let dialog = app.dialog.as_ref().unwrap();
        assert!(dialog.title.contains("Arcade Hall"));
        assert_eq!(dialog.buttons[0].1, DialogAction::LauncherRetry);
        app.launcher_dialog_action(DialogAction::LauncherRetry);
        assert_eq!(app.take_handoff(), Some(launcher()));
        app.launcher_dialog_action(DialogAction::LauncherUseBuiltIn);
        assert_eq!(app.settings.launcher, None);
        assert!(!app.dock().contains(&super::super::HomeButton::Launcher));
        let _ = std::fs::remove_dir_all(root);
    }
}
