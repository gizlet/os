//! `Settings → Printers` (`Category::Printers`): its rows, what A and its
//! dialogs do, and the toast when a change finishes. The work itself runs on
//! the worker threads of `crate::printers`.

use super::{App, Category, Dialog, DialogAction, Item, ItemId, ItemValue, Page};
use crate::i18n::T;
use crate::keyboard::{self, Keyboard};
use crate::printers;
use gizlet_base::settings::Language;

impl App {
    /// Keeps Settings → Printers current while it is open, and takes in finished changes.
    pub(super) fn update_printers(&mut self) {
        let open = self.page() == Page::Settings && self.focused_category() == Category::Printers;
        if self.settings_category_settled(Category::Printers) {
            self.printers.refresh(self.time, false);
            if self.printers.found.is_none() && !self.printers.searching {
                self.printers.search();
            }
        }
        let focused = if open { self.focused_item() } else { None };
        let (done, changed) = self.printers.poll(self.time);
        if let Some(done) = done {
            let l = self.lang();
            let text = match done {
                printers::Done::Added(name) => T::PrintAdded.fmt(l, &[&name]),
                printers::Done::Removed(name) => T::PrintRemoved.fmt(l, &[&name]),
                printers::Done::TestPage => self.t(T::PrintTestPageSent).into(),
                printers::Done::Canceled => self.t(T::PrintCanceled).into(),
                printers::Done::Failed(error) => T::Failed.fmt(l, &[&error]),
            };
            self.toast(text);
        }
        if changed {
            self.revision += 1;
            self.refocus(focused);
        }
    }

    /// The words for a printer's status.
    pub fn print_status(&self, status: &gizlet_print::Status) -> String {
        let t = match status {
            gizlet_print::Status::Ready => T::PrinterReady,
            gizlet_print::Status::Printing => T::PrinterPrinting,
            gizlet_print::Status::Offline => T::PrinterOffline,
            gizlet_print::Status::OutOfPaper => T::PrinterOutOfPaper,
            gizlet_print::Status::Jam => T::PrinterJam,
            gizlet_print::Status::DoorOpen => T::PrinterDoorOpen,
            gizlet_print::Status::OutOfInk => T::PrinterOutOfInk,
            gizlet_print::Status::Stopped(message) if !message.is_empty() => return format!("{}: {message}", self.t(T::PrinterStopped)),
            gizlet_print::Status::Stopped(_) => T::PrinterStopped,
        };
        self.t(t).into()
    }

    fn job_status(&self, job: &gizlet_print::spool::Job) -> String {
        use gizlet_print::spool::JobState;
        let l = self.lang();
        match job.state {
            JobState::Completed => self.t(T::JobCompleted).into(),
            JobState::Canceled => self.t(T::JobCanceled).into(),
            JobState::Aborted if job.message.is_empty() => self.t(T::JobAborted).into(),
            JobState::Aborted => format!("{}: {}", self.t(T::JobAborted), job.message),
            _ => match gizlet_print::Status::of_job(job) {
                Some(status) if !status.ok() => T::JobWaitingFor.fmt(l, &[&self.print_status(&status)]),
                _ if job.state == JobState::Processing && job.pages.1 > 0 => {
                    T::JobPrintingPages.fmt(l, &[&job.pages.0.max(1).to_string(), &job.pages.1.to_string()])
                }
                _ if job.state == JobState::Processing => self.t(T::PrinterPrinting).into(),
                _ => self.t(T::JobPending).into(),
            },
        }
    }

    fn print_preferences(&self) -> gizlet_print::Preferences {
        self.print_prefs.clone()
    }

    fn save_print_preferences(&mut self, preferences: &gizlet_print::Preferences) {
        self.print_prefs = preferences.clone();
        self.bg_writer.write_atomic(
            gizlet_print::Preferences::path(self.library.profile()),
            preferences.render().into_bytes(),
        );
        self.revision += 1;
    }

    /// Moves the default paper by `step` through the sizes offered.
    pub(super) fn cycle_paper(&mut self, step: i32) {
        let mut preferences = self.print_preferences();
        let n = gizlet_print::media::MEDIA.len() as i32;
        let at = gizlet_print::media::MEDIA.iter().position(|m| m.pwg == preferences.media()).unwrap_or(0) as i32;
        preferences.media = Some(gizlet_print::media::MEDIA[(at + step).rem_euclid(n) as usize].pwg.into());
        self.save_print_preferences(&preferences);
    }

    pub(super) fn printer_items(&self, items: &mut Vec<Item>) {
        let t = |k: T| self.t(k).to_string();
        let zh = self.lang() == Language::ZhCn;
        let preferences = self.print_preferences();
        let listed: Vec<gizlet_print::spool::Printer> = self.printers.printers.iter().map(|s| s.printer.clone()).collect();
        let default = preferences.printer(&listed).map(|p| p.name.clone());
        items.push(Item::section(t(T::PrintersAdded)));
        if self.printers.printers.is_empty() {
            items.push(Item::notice(t(T::PrintersNone), t(T::PrintersNoneBody)));
        }
        for shown in &self.printers.printers {
            let mut status = shown.status.as_ref().map_or_else(|| t(T::PrintChecking), |s| self.print_status(s));
            if default.as_deref() == Some(shown.printer.name.as_str()) {
                status = format!("{} · {status}", t(T::PrintDefault));
            }
            items.push(Item::new(ItemId::Printer(shown.printer.name.clone()), shown.printer.device.name.clone(), ItemValue::Info(status)));
        }
        items.push(Item::new(ItemId::PrintPaper, t(T::PrintPaper), ItemValue::Choice(gizlet_print::media::label(preferences.media(), zh))));
        if !self.printers.jobs.is_empty() {
            items.push(Item::section(t(T::PrintQueue)));
            for job in &self.printers.jobs {
                items.push(Item::new(ItemId::PrintJob(job.id), job.title.clone(), ItemValue::Info(self.job_status(job))));
            }
        }
        items.push(Item::section(t(T::PrintNearby)));
        if let Some(busy) = &self.printers.busy {
            items.push(Item::new(ItemId::None, busy.clone(), ItemValue::Busy));
        }
        if self.printers.searching {
            items.push(Item::new(ItemId::None, t(T::PrintSearching), ItemValue::Busy));
        } else {
            let nearby = self.printers.nearby();
            if nearby.is_empty() && self.printers.found.is_some() {
                items.push(Item::notice(t(T::PrintNoneNearby), t(T::PrintNoneNearbyBody)));
            }
            for found in nearby {
                let kind = match (found.everywhere, found.airprint) {
                    (true, true) => "IPP Everywhere · AirPrint",
                    (true, false) => "IPP Everywhere",
                    (false, true) => "AirPrint",
                    _ => "IPP",
                };
                items.push(Item::new(ItemId::PrinterAdd(found.name.clone()), found.name.clone(), ItemValue::Info(format!("{kind} · {}", t(T::PrintAdd)))));
            }
            items.push(Item::new(ItemId::PrinterSearch, t(T::PrintSearch), ItemValue::Button));
        }
        items.push(Item::new(ItemId::PrinterAddress, t(T::PrintAddAddress), ItemValue::Button));
    }

    /// What can be done with a printer added.
    fn printer_menu(&mut self, name: &str) {
        let Some(shown) = self.printers.printers.iter().find(|s| s.printer.name == name) else { return };
        let label = shown.printer.device.name.clone();
        let listed: Vec<gizlet_print::spool::Printer> = self.printers.printers.iter().map(|s| s.printer.clone()).collect();
        let is_default = self.print_preferences().printer(&listed).is_some_and(|p| p.name == name);
        let mut buttons = vec![(self.t(T::PrintTestPage).into(), DialogAction::PrinterTestPage(name.into()))];
        if !is_default {
            buttons.push((self.t(T::PrintMakeDefault).into(), DialogAction::PrinterDefault(name.into())));
        }
        buttons.push((self.t(T::PrintRemove).into(), DialogAction::PrinterRemoveAsk(name.into())));
        buttons.push((self.t(T::Close).into(), DialogAction::Close));
        self.dialog = Some(Dialog::new(label, buttons, 0, self.time));
    }

    fn print_op(&mut self, op: printers::Op, label: String) {
        if self.printers.busy() {
            self.toast(self.t(T::PrintBusy));
            return;
        }
        self.printers.send(op, label);
        self.revision += 1;
    }

    /// What A does on a row of Settings → Printers.
    pub(super) fn activate_printer(&mut self, row: &ItemId) {
        match row {
            ItemId::Printer(name) => self.printer_menu(name),
            ItemId::PrintPaper => self.cycle_paper(1),
            ItemId::PrintJob(id) => {
                if let Some(job) = self.printers.jobs.iter().find(|j| j.id == *id && !j.state.finished()) {
                    let title = T::PrintCancelConfirm.fmt(self.lang(), &[&job.title]);
                    let buttons = vec![(self.t(T::Close).into(), DialogAction::Close), (self.t(T::PrintCancelJob).into(), DialogAction::PrintCancel(*id))];
                    self.dialog = Some(Dialog::new(title, buttons, 0, self.time));
                }
            }
            ItemId::PrinterAdd(name) => {
                if let Some(found) = self.printers.nearby().into_iter().find(|f| &f.name == name).cloned() {
                    let label = T::PrintAdding.fmt(self.lang(), &[&found.name]);
                    self.print_op(printers::Op::Add(found), label);
                }
            }
            ItemId::PrinterSearch => self.printers.search(),
            ItemId::PrinterAddress => {
                self.keyboard = Some(Keyboard::text(self.t(T::PrintAddressTitle).into(), keyboard::Purpose::PrinterAddress, "ipp://"));
            }
            _ => {}
        }
    }

    /// Does what the button of a printer dialog chose.
    pub(super) fn printer_dialog_action(&mut self, action: DialogAction) {
        match action {
            DialogAction::PrinterTestPage(name) => self.print_op(printers::Op::TestPage(name), self.t(T::PrintTestPage).into()),
            DialogAction::PrinterDefault(name) => {
                let mut preferences = self.print_preferences();
                preferences.printer = Some(name);
                self.save_print_preferences(&preferences);
            }
            DialogAction::PrinterRemoveAsk(name) => {
                let label = self.printers.printers.iter().find(|s| s.printer.name == name).map_or(name.clone(), |s| s.printer.device.name.clone());
                let title = T::PrintRemoveConfirm.fmt(self.lang(), &[&label]);
                let buttons = vec![(self.t(T::Close).into(), DialogAction::Close), (self.t(T::PrintRemove).into(), DialogAction::PrinterRemove(name))];
                self.dialog = Some(Dialog::new(title, buttons, 0, self.time));
            }
            DialogAction::PrinterRemove(name) => self.print_op(printers::Op::Remove(name), self.t(T::PrintRemove).into()),
            DialogAction::PrintCancel(id) => self.print_op(printers::Op::Cancel(id), self.t(T::PrintCancelJob).into()),
            _ => {}
        }
    }

    /// Adds the printer at the address typed on the keyboard.
    pub(super) fn add_printer_at(&mut self, text: &str) {
        let uri = text.trim().to_string();
        let label = T::PrintAdding.fmt(self.lang(), &[&uri]);
        self.print_op(printers::Op::AddUri(uri), label);
    }
}

/// Whether text typed on the keyboard is an address to add a printer by. The
/// keyboard stays open to fix one that is not.
pub(super) fn is_printer_address(text: &str) -> bool {
    gizlet_print::transport::http_url(text.trim()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::test_prefix;

    #[test]
    fn printer_settings_list_the_printers_and_keep_the_profile_paper() {
        use gizlet_print::{device::Device, spool::Spool};
        let prefix = test_prefix("printers");
        let mut app = App::with_prefix(prefix.clone(), None);
        let items = app.settings_items(Category::Printers);
        assert!(items.contains(&Item::notice(app.t(T::PrintersNone), app.t(T::PrintersNoneBody))));
        assert!(items.iter().any(|i| i.id == ItemId::PrinterAddress));
        let device = Device { name: "Office Laser".into(), formats: vec!["application/pdf".into()], ..Device::default() };
        Spool::new(&prefix).add_printer("Office Laser", "ipp://office.invalid:631/ipp/print", device).unwrap();
        app.printers.refresh(0.0, true);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.printers.refreshing() && std::time::Instant::now() < deadline {
            app.printers.poll(0.0);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!app.printers.refreshing(), "async printer refresh finished");
        let items = app.settings_items(Category::Printers);
        let printer = items.iter().find(|i| i.id == ItemId::Printer("Office_Laser".into())).expect("the printer is listed");
        assert_eq!(printer.label, "Office Laser");
        // The only printer is the default until the profile names one.
        assert!(matches!(&printer.value, ItemValue::Info(status) if status.starts_with(app.t(T::PrintDefault))));
        let zh = app.lang() == Language::ZhCn;
        let paper = items.iter().find(|i| i.id == ItemId::PrintPaper).unwrap().clone();
        assert_eq!(paper.value, ItemValue::Choice(gizlet_print::media::label("iso_a4_210x297mm", zh)));
        app.activate(&paper);
        app.flush_saves();
        let items = app.settings_items(Category::Printers);
        let paper = items.iter().find(|i| i.id == ItemId::PrintPaper).unwrap();
        assert_eq!(paper.value, ItemValue::Choice(gizlet_print::media::label("na_letter_8.5x11in", zh)));
        let saved = gizlet_print::Preferences::load(&gizlet_print::Preferences::path(app.library.profile()));
        assert_eq!(saved.media(), "na_letter_8.5x11in");
        // A printer opens what can be done with it.
        app.activate(&Item::new(ItemId::Printer("Office_Laser".into()), "Office Laser", ItemValue::Info(String::new())));
        let actions: Vec<DialogAction> = app.dialog.as_ref().unwrap().buttons.iter().map(|b| b.1.clone()).collect();
        assert_eq!(
            actions,
            [DialogAction::PrinterTestPage("Office_Laser".into()), DialogAction::PrinterRemoveAsk("Office_Laser".into()), DialogAction::Close]
        );
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn printer_remove_asks_then_removes() {
        use gizlet_print::{device::Device, spool::Spool};
        let prefix = test_prefix("printer-remove");
        let mut app = App::with_prefix(prefix.clone(), None);
        let device = Device { name: "Office Laser".into(), formats: vec!["application/pdf".into()], ..Device::default() };
        Spool::new(&prefix).add_printer("Office Laser", "ipp://office.invalid:631/ipp/print", device).unwrap();
        app.printers.refresh(0.0, true);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.printers.refreshing() && std::time::Instant::now() < deadline {
            app.update_printers();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.printers.printers.len(), 1, "the printer is listed");

        // Remove asks first, naming the printer as the page shows it.
        app.dialog_action(DialogAction::PrinterRemoveAsk("Office_Laser".into()));
        let dialog = app.dialog.take().expect("removing a printer asks first");
        assert_eq!(dialog.title, T::PrintRemoveConfirm.fmt(app.lang(), &["Office Laser"]));
        let actions: Vec<DialogAction> = dialog.buttons.iter().map(|b| b.1.clone()).collect();
        assert_eq!(actions, [DialogAction::Close, DialogAction::PrinterRemove("Office_Laser".into())]);
        assert_eq!(Spool::new(&prefix).printers().len(), 1, "nothing is removed before the answer");

        // The answer removes it on the worker, and the page says so when it is done.
        app.dialog_action(DialogAction::PrinterRemove("Office_Laser".into()));
        assert_eq!(app.printers.busy.as_deref(), Some(app.t(T::PrintRemove)));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while (app.printers.busy() || app.printers.refreshing()) && std::time::Instant::now() < deadline {
            app.update_printers();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!app.printers.busy(), "the removal finished");
        assert_eq!(app.toasts.last().map(|t| t.text.clone()), Some(T::PrintRemoved.fmt(app.lang(), &["Office Laser"])));
        assert!(Spool::new(&prefix).printers().is_empty(), "the spool no longer has it");
        assert!(app.printers.printers.is_empty(), "the page no longer lists it");
        let _ = std::fs::remove_dir_all(prefix);
    }
}
