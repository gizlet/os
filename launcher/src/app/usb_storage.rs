use super::*;
use gizlet_launcher::local_assets::{MountedVolumes, UsbMount};

impl App {
    pub(super) fn usb_storage_items(&self, items: &mut Vec<Item>) {
        if self.kids || self.mounted_volumes.usb_drives().next().is_none() {
            return;
        }
        items.push(Item::section(self.t(T::UsbDrives)));
        for drive in self.mounted_volumes.usb_drives() {
            let labels: Vec<_> = self
                .mounted_volumes
                .volumes
                .iter()
                .filter_map(|v| {
                    let mount = self.mounted_volumes.usb_mount(&v.mount_root)?;
                    (mount.disk() == drive.disk()).then_some(v.label.as_str())
                })
                .collect();
            items.push(Item::new(
                ItemId::UsbEject(drive.clone()),
                T::UsbEject.fmt(self.lang(), &[drive.disk()]),
                ItemValue::WideInfo(labels.join(" · ")),
            ));
        }
    }

    pub(super) fn confirm_usb_eject(&mut self, drive: &UsbMount) {
        if self.kids {
            return;
        }
        let l = self.lang();
        self.dialog = Some(Dialog {
            title: T::UsbEjectConfirm.fmt(l, &[drive.disk()]),
            warning: None,
            buttons: vec![
                (self.t(T::Cancel).into(), DialogAction::Close),
                (
                    T::UsbEject.fmt(l, &[drive.disk()]),
                    DialogAction::UsbEject(drive.clone()),
                ),
            ],
            focus: 0,
            opened: self.time,
        });
        self.revision += 1;
    }

    pub(super) fn start_usb_eject(&mut self, drive: UsbMount) {
        if self.kids {
            return;
        }
        if self.tf2_pending.is_some()
            || self.asset_scan_running()
            || self.asset_scan_action.is_some()
            || self.asset_op.is_some()
        {
            self.toast(self.t(T::UsbEjectBusy));
            return;
        }
        if self.mounted_volumes.usb_mount(&drive.root()) != Some(&drive) {
            self.toast(self.t(T::UsbChanged));
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.asset_scan_action = Some(rx);
        self.revision += 1;
        std::thread::spawn(move || {
            let _ = tx.send(AssetScanActionDone::UsbEjected {
                disk: drive.disk().to_string(),
                unmounted: drive.eject(),
            });
        });
    }

    pub(super) fn update_storage_mounts(&mut self, mounted: MountedVolumes) {
        self.update_tf2_mounts(&mounted);
        // A page-entry snapshot taken before the event must not bring back a removed disk.
        self.asset_enter_work = None;
        if self.dialog.as_ref().is_some_and(|dialog| {
            dialog.buttons.iter().any(|(_, action)| match action {
                DialogAction::AssetScanRoot { root, .. } => {
                    self.mounted_volumes.usb_mount(root) != mounted.usb_mount(root)
                }
                DialogAction::UsbEject(drive) => mounted.usb_mount(&drive.root()) != Some(drive),
                _ => false,
            })
        }) {
            self.dialog = None;
        }
        self.mounted_volumes = mounted;
        self.asset_prompt_dismissed
            .retain(|k| self.mounted_volumes.is_volume_mounted(k));
        self.refresh_asset_state();
        self.asset_new_card_prompt_pending = true;
        self.apps_revision += 1;
        self.revision += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usb(seq: u64) -> MountedVolumes {
        let text = "35 1 8:1 / /media/usb-sda1 ro,nodev,nosuid,noexec - vfat /dev/sda1 ro\n\
                    38 1 8:2 / /media/usb-sda2 ro,nodev,nosuid,noexec - exfat /dev/sda2 ro";
        MountedVolumes::from_mountinfo(
            text,
            |s| Some(format!("{seq}-{}", s.chars().last().unwrap())),
            |s| Some(if s.ends_with('1') { "ROMS" } else { "MUSIC" }.into()),
            |_| Some(seq),
            "boot",
        )
    }

    #[test]
    fn usb_prompts_per_partition_and_ejects_once_without_stale_actions() {
        let prefix = super::super::tests::test_prefix("usb-storage");
        let mut app = App::with_prefix(prefix.clone(), None);
        app.snapshot = Some(crate::system::probe(prefix.clone()));
        app.welcome = None;
        app.pages = vec![Page::Home];
        // A USB hub event must not invalidate the independent TF2 eject result.
        app.snapshot.as_mut().unwrap().tf2 = Some(crate::system::tf2::fixture(false));
        app.toast(app.t(T::Tf2Safe));
        app.update_storage_mounts(usb(20));
        assert!(app
            .snapshot
            .as_ref()
            .unwrap()
            .tf2
            .as_ref()
            .unwrap()
            .target
            .safe_to_remove());
        assert!(app.toasts.iter().any(|t| t.text == app.t(T::Tf2Safe)));
        app.maybe_prompt_new_card();
        let first = app.dialog.take().unwrap();
        assert!(first.title.contains("USB") && first.title.contains("ROMS"));
        assert!(app.asset_scan_action.is_none());
        assert!(app.asset_new_card_prompt_pending);
        app.maybe_prompt_new_card();
        assert!(app.dialog.as_ref().unwrap().title.contains("MUSIC"));
        assert!(!app.asset_new_card_prompt_pending);
        app.update_storage_mounts(usb(21));
        assert!(
            app.dialog.is_none(),
            "old scan confirmation dismissed on swap"
        );
        for category in [Category::Storage, Category::AssetsScan, Category::Usb] {
            let items = app.settings_items(category);
            let eject: Vec<_> = items
                .iter()
                .filter(|i| matches!(i.id, ItemId::UsbEject(_)))
                .collect();
            assert_eq!(eject.len(), 1, "one eject row in {category:?}");
            app.activate(eject[0]);
            let confirmation = app.dialog.take().unwrap();
            assert_eq!(
                confirmation.buttons[confirmation.focus].1,
                DialogAction::Close
            );
            assert!(matches!(
                confirmation.buttons[1].1,
                DialogAction::UsbEject(_)
            ));
        }
        let drive = app.mounted_volumes.usb_drives().next().unwrap().clone();
        app.tf2_pending = Some(crate::system::tf2::fixture(true).target);
        app.start_usb_eject(drive.clone());
        assert!(app.asset_scan_action.is_none());
        app.tf2_pending = None;
        app.confirm_usb_eject(&drive);
        app.update_storage_mounts(MountedVolumes::default());
        assert!(app.dialog.is_none());
        app.start_usb_eject(drive);
        assert!(
            app.asset_scan_action.is_none(),
            "stale eject must not start a helper"
        );
        app.kids = true;
        app.update_storage_mounts(usb(22));
        app.maybe_prompt_new_card();
        assert!(app.dialog.is_none());
        let mut items = Vec::new();
        app.usb_storage_items(&mut items);
        assert!(items.is_empty());
        drop(app);
        let _ = std::fs::remove_dir_all(prefix);
    }
}
