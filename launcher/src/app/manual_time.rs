//! Inline offline manual date & time editor in Settings → Date & Time.
use super::{App, Category, Item, ItemId, ItemValue, Page, Request, T};
use gizlet_base::clock;
use gizlet_base::manual_time::{Field, LocalDateTime};

pub(super) struct TimeEditor {
    draft: LocalDateTime,
}

fn field_label(field: Field) -> T {
    match field {
        Field::Year => T::TimeYear,
        Field::Month => T::TimeMonth,
        Field::Day => T::TimeDay,
        Field::Hour => T::TimeHour,
        Field::Minute => T::TimeMinute,
    }
}

impl App {
    pub(super) fn time_editor_active(&self) -> bool {
        self.time_editor.is_some()
            && self.page() == Page::Settings
            && self.focused_category() == Category::Time
            && self.focus.in_content
    }

    pub(super) fn open_time_editor(&mut self) {
        if self.time_saving {
            return;
        }
        let now = clock::now();
        let draft = LocalDateTime::from_clock(now.year, now.month, now.day, now.hour, now.minute);
        self.time_editor = Some(TimeEditor { draft });
        let items = self.time_editor_items();
        self.focus.item = items
            .iter()
            .position(|it| it.id == ItemId::TimeManualField(Field::Year))
            .unwrap_or(0);
        self.revision += 1;
    }

    pub(super) fn close_time_editor(&mut self) {
        if self.time_editor.take().is_some() {
            if self.page() == Page::Settings && self.focused_category() == Category::Time {
                let items = self.settings_items(Category::Time);
                self.focus.item = items
                    .iter()
                    .position(|it| it.id == ItemId::TimeManualOpen)
                    .unwrap_or(0);
            }
            self.revision += 1;
        }
    }

    pub(super) fn time_editor_items(&self) -> Vec<Item> {
        let l = self.lang();
        let t = |key: T| key.get(l).to_string();
        let Some(editor) = &self.time_editor else {
            return Vec::new();
        };
        let mut items = vec![Item::section(t(T::TimeManualOpen))];
        if self.time_saving {
            items.push(Item::new(ItemId::None, t(T::TimeManualSaving), ItemValue::Busy));
            return items;
        }
        let dt = editor.draft;
        let h24 = self.settings.clock_24h;
        let preview = format!("{}  {}", dt.format_date(l == gizlet_base::settings::Language::ZhCn), dt.format_time(h24));
        items.push(Item::info(t(T::TimeNow), preview));
        items.push(Item::new(
            ItemId::TimeManualField(Field::Year),
            t(field_label(Field::Year)),
            ItemValue::Choice(format!("{:04}", dt.year)),
        ));
        items.push(Item::new(
            ItemId::TimeManualField(Field::Month),
            t(field_label(Field::Month)),
            ItemValue::Choice(format!("{:02}", dt.month)),
        ));
        items.push(Item::new(
            ItemId::TimeManualField(Field::Day),
            t(field_label(Field::Day)),
            ItemValue::Choice(format!("{:02}", dt.day)),
        ));
        items.push(Item::new(
            ItemId::TimeManualField(Field::Hour),
            t(field_label(Field::Hour)),
            ItemValue::Choice(dt.format_hour(h24)),
        ));
        items.push(Item::new(
            ItemId::TimeManualField(Field::Minute),
            t(field_label(Field::Minute)),
            ItemValue::Choice(format!("{:02}", dt.minute)),
        ));
        let auto_sync_on = self
            .snapshot
            .as_ref()
            .and_then(|s| s.clock.as_ref().ok())
            .is_some_and(|c| c.auto_sync);
        let hint = if auto_sync_on { T::TimeManualHint } else { T::TimeManualHintOffline };
        items.push(Item::notice(t(hint), ""));
        items.push(Item::new(ItemId::TimeManualSave, t(T::TimeManualSave), ItemValue::Button));
        items
    }

    pub(super) fn step_time_field(&mut self, field: Field, delta: i32) {
        if let Some(editor) = self.time_editor.as_mut() {
            editor.draft = editor.draft.step(field, delta);
            self.revision += 1;
        }
    }

    pub(super) fn advance_time_editor_focus(&mut self, field: Field) {
        let target = match field.next() {
            Some(next) => ItemId::TimeManualField(next),
            None => ItemId::TimeManualSave,
        };
        let items = self.time_editor_items();
        if let Some(idx) = items.iter().position(|it| it.id == target) {
            self.focus.item = idx;
            self.revision += 1;
        }
    }

    pub(super) fn save_time_editor(&mut self) {
        if self.time_saving {
            return;
        }
        let Some(editor) = &self.time_editor else {
            return;
        };
        match editor.draft.to_unix_seconds() {
            Ok(epoch_secs) => {
                self.time_saving = true;
                self.revision += 1;
                self.system.send(Request::SetTime { epoch_secs });
            }
            Err(err) => {
                self.toast(T::Failed.fmt(self.lang(), &[&err]));
            }
        }
    }

    pub(super) fn toggle_time_auto_sync(&mut self) {
        if self.time_auto_sync_switching.is_some() {
            return;
        }
        let Some(current) = self
            .snapshot
            .as_ref()
            .and_then(|s| s.clock.as_ref().ok())
            .map(|c| c.auto_sync)
        else {
            return;
        };
        let next = !current;
        self.time_auto_sync_switching = Some(next);
        self.revision += 1;
        self.system.send(Request::SetTimeAutoSync(next));
    }

    pub(super) fn time_settled(&mut self, result: Result<(), String>, auto_sync_turned_off: bool) {
        self.time_saving = false;
        match result {
            Ok(()) => {
                clock::invalidate_time();
                self.close_time_editor();
                let key = if auto_sync_turned_off {
                    T::TimeManualSavedAutoOff
                } else {
                    T::TimeManualSaved
                };
                self.toast(self.t(key));
            }
            Err(err) => {
                self.toast(T::Failed.fmt(self.lang(), &[&err]));
            }
        }
        self.revision += 1;
    }

    pub(super) fn time_auto_sync_settled(&mut self, auto_sync: bool, result: Result<(), String>) {
        self.time_auto_sync_switching = None;
        match result {
            Ok(()) => {
                clock::invalidate_time();
                let key = if auto_sync { T::TimeAutoSyncOn } else { T::TimeAutoSyncOff };
                self.toast(self.t(key));
            }
            Err(err) => {
                self.toast(T::Failed.fmt(self.lang(), &[&err]));
            }
        }
        self.revision += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::test_prefix;
    use crate::input::{Action, Input};
    use crate::system::{ClockState, Event, System};

    fn press(action: Action) -> Input {
        Input { pressed: vec![action], ..Input::default() }
    }

    fn select(app: &mut App, id: ItemId) {
        let items = app.settings_items(Category::Time);
        app.focus.item = items.iter().position(|item| item.id == id).unwrap();
        app.settings_input(&press(Action::A));
    }

    #[test]
    fn editor_handles_leap_day_shoulder_steps_12h_display_and_save_cancel() {
        let prefix = test_prefix("manual-time-ui");
        let mut app = App::with_prefix(prefix.clone(), None);
        let (system, requests) = System::for_test();
        app.system = system;
        let mut snap = crate::system::probe(prefix.clone());
        snap.clock = Ok(ClockState {
            zone: "Etc/UTC".into(),
            automatic: None,
            synced: false,
            auto_sync: true,
            can_set_time: true,
        });
        app.snapshot = Some(snap);
        app.settings.clock_24h = false;
        app.open_settings_cat_focus(Category::Time, true);

        // Open editor and seed draft to 2024-02-29 19:05.
        select(&mut app, ItemId::TimeManualOpen);
        assert!(app.time_editor_active());
        app.time_editor.as_mut().unwrap().draft = LocalDateTime {
            year: 2024,
            month: 2,
            day: 29,
            hour: 19,
            minute: 5,
        };
        let items = app.settings_items(Category::Time);
        assert_eq!(items.iter().find(|i| i.id == ItemId::TimeManualField(Field::Hour)).unwrap().value, ItemValue::Choice("7 PM".into()));
        assert_eq!(app.settings_hints(&items), (None, None));

        // Year Right clamps Feb 29 -> Feb 28; R shoulder button jumps +10 years.
        app.focus.item = items.iter().position(|i| i.id == ItemId::TimeManualField(Field::Year)).unwrap();
        app.settings_input(&press(Action::Right));
        assert_eq!(app.time_editor.as_ref().unwrap().draft.year, 2025);
        assert_eq!(app.time_editor.as_ref().unwrap().draft.day, 28);
        assert!(app.handle_input(&press(Action::R), 0.0));
        assert_eq!(app.time_editor.as_ref().unwrap().draft.year, 2035);
        assert_eq!(app.focused_category(), Category::Time, "R must step field instead of leaving Settings");
        assert!(app.handle_input(&press(Action::L), 0.0));
        assert_eq!(app.time_editor.as_ref().unwrap().draft.year, 2025);
        assert_eq!(app.focused_category(), Category::Time, "L must step field instead of leaving Settings");

        // Pressing A advances through fields onto Save.
        app.settings_input(&press(Action::A));
        assert_eq!(app.settings_items(Category::Time)[app.focus.item].id, ItemId::TimeManualField(Field::Month));

        // Cancel with B discards changes and restores focus to the open button.
        app.settings_input(&press(Action::B));
        assert!(!app.time_editor_active());
        assert!(requests.try_recv().is_err());
        assert_eq!(app.settings_items(Category::Time)[app.focus.item].id, ItemId::TimeManualOpen);

        // Reopen, save, keep editor on error, close on success.
        select(&mut app, ItemId::TimeManualOpen);
        app.time_editor.as_mut().unwrap().draft = LocalDateTime {
            year: 2026,
            month: 12,
            day: 24,
            hour: 19,
            minute: 35,
        };
        let expected_epoch = app.time_editor.as_ref().unwrap().draft.to_unix_seconds().unwrap();
        select(&mut app, ItemId::TimeManualSave);
        assert!(app.time_saving);
        assert_eq!(requests.try_recv().unwrap(), Request::SetTime { epoch_secs: expected_epoch });

        app.on_event(Event::TimeSettled { result: Err("permission denied".into()), auto_sync_turned_off: false });
        assert!(!app.time_saving);
        assert!(app.time_editor_active());

        select(&mut app, ItemId::TimeManualSave);
        assert_eq!(requests.try_recv().unwrap(), Request::SetTime { epoch_secs: expected_epoch });
        app.on_event(Event::TimeSettled { result: Ok(()), auto_sync_turned_off: true });
        assert!(!app.time_saving);
        assert!(!app.time_editor_active());
        assert!(app.toasts.iter().any(|t| t.text == app.t(T::TimeManualSavedAutoOff)));

        // Auto-sync toggle emits Request::SetTimeAutoSync(false).
        select(&mut app, ItemId::TimeAutoSync);
        assert_eq!(requests.try_recv().unwrap(), Request::SetTimeAutoSync(false));
        app.on_event(Event::TimeAutoSyncSettled { auto_sync: false, result: Ok(()) });
        assert!(app.time_auto_sync_switching.is_none());

        let _ = std::fs::remove_dir_all(prefix);
    }
}
