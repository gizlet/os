//! Inline IP editor shared by Settings → Wi-Fi and Settings → Network.
use super::{App, Category, Item, ItemId, ItemValue, Keyboard, Page, Request, T};
use crate::system::{IpField, IpOutcome, StaticIp, WifiIp, WifiLink};
use std::net::Ipv4Addr;

pub(super) struct Editor {
    pub(super) category: Category,
    ssid: String,
    previous: usize,
    draft: Option<Draft>,
}

impl Editor {
    pub(super) fn loading(&self) -> bool {
        self.draft.is_none()
    }
}

struct Draft {
    manual: bool,
    custom_dns: bool,
    values: [String; 5],
    // Profiles edited outside the Launcher can have more than two servers.
    extra_dns: Vec<Ipv4Addr>,
}

fn label(field: IpField) -> T {
    match field {
        IpField::Address => T::WifiIpAddress,
        IpField::Netmask => T::WifiIpMask,
        IpField::Gateway => T::WifiIpGateway,
        IpField::Primary => T::WifiIpPrimary,
        IpField::Secondary => T::WifiIpSecondary,
    }
}

impl Draft {
    fn new(ip: WifiIp) -> Self {
        let mut draft = Self {
            manual: ip.manual.is_some(),
            custom_dns: ip.manual.is_none() && !ip.dns.is_empty(),
            values: Default::default(),
            extra_dns: ip.dns.iter().skip(2).copied().collect(),
        };
        let values = &mut draft.values;
        values[IpField::Netmask as usize] = "255.255.255.0".into();
        if let Some(m) = ip.manual {
            values[IpField::Address as usize] = m.address.to_string();
            values[IpField::Netmask as usize] = m.netmask.to_string();
            if let Some(gateway) = m.gateway {
                values[IpField::Gateway as usize] = gateway.to_string();
            }
        }
        for (field, server) in [IpField::Primary, IpField::Secondary].into_iter().zip(ip.dns) {
            values[field as usize] = server.to_string();
        }
        draft
    }

    fn config(&self) -> Result<WifiIp, IpField> {
        let parse = |field: IpField| self.values[field as usize].parse::<Ipv4Addr>().map_err(|_| field);
        let mut ip = WifiIp::default();
        if self.manual {
            ip.manual = Some(StaticIp {
                address: parse(IpField::Address)?,
                netmask: parse(IpField::Netmask)?,
                gateway: if self.values[IpField::Gateway as usize].is_empty() {
                    None
                } else {
                    Some(parse(IpField::Gateway)?)
                },
            });
        }
        if self.manual || self.custom_dns {
            let secondary = !self.values[IpField::Secondary as usize].is_empty();
            if !self.manual || secondary || !self.values[IpField::Primary as usize].is_empty() {
                ip.dns.push(parse(IpField::Primary)?);
                if secondary {
                    ip.dns.push(parse(IpField::Secondary)?);
                    ip.dns.extend_from_slice(&self.extra_dns);
                }
            }
        }
        ip.validate()?;
        Ok(ip)
    }
}

impl App {
    pub(super) fn wifi_ssid(&self) -> Option<&str> {
        self.snapshot.as_ref()?.wifi.as_ref().ok()?.link.active_ssid()
    }

    pub(super) fn ip_shortcut(&self, link: &WifiLink, title: T) -> Option<Item> {
        let ssid = link.active_ssid()?;
        let value = match &link.ip {
            Some(ip) => {
                ItemValue::Info(self.t(if ip.manual.is_some() { T::WifiIpManual } else { T::WifiIpAuto }).into())
            }
            None => ItemValue::Button,
        };
        Some(Item::new(ItemId::WifiIp(ssid.to_string()), self.t(title), value))
    }

    pub(super) fn open_wifi_ip(&mut self, ssid: &str) {
        if self.wifi.saving_ip.is_some() || self.wifi.connecting.is_some() {
            self.toast(self.t(if self.wifi.saving_ip.is_some() { T::WifiIpSaving } else { T::WifiConnecting }));
            return;
        }
        self.wifi.editor = Some(Editor {
            category: self.focused_category(),
            ssid: ssid.into(),
            previous: self.focus.item,
            draft: None,
        });
        self.focus.item = 0;
        self.revision += 1;
        self.system.send(Request::WifiReadIp(ssid.into()));
    }

    pub(super) fn close_wifi_ip(&mut self) {
        if let Some(editor) = self.wifi.editor.take() {
            if self.page() == Page::Settings && self.focused_category() == editor.category {
                self.focus.item = editor.previous;
            }
            self.revision += 1;
        }
    }

    pub(super) fn wifi_ip_read(&mut self, ssid: &str, ip: Option<WifiIp>) {
        let Some(editor) = self.wifi.editor.as_mut().filter(|e| e.ssid == ssid && e.draft.is_none()) else { return };
        if let Some(ip) = ip {
            editor.draft = Some(Draft::new(ip));
            self.focus.item = 1;
        } else {
            self.close_wifi_ip();
            self.toast(self.t(T::WifiIpReadFailed));
        }
    }

    pub(super) fn wifi_ip_items(&self, editor: &Editor) -> Vec<Item> {
        let t = |key| self.t(key);
        let mut items = vec![Item::section(format!("{} · {}", t(T::WifiIp), editor.ssid))];
        let Some(d) = &editor.draft else {
            items.push(Item::new(ItemId::None, t(T::WifiIpReading), ItemValue::Busy));
            return items;
        };
        if self.wifi.saving_ip.is_some() {
            items.push(Item::new(ItemId::None, t(T::WifiIpSaving), ItemValue::Busy));
            return items;
        }
        let mode = t(if d.manual { T::WifiIpManual } else { T::WifiIpAuto });
        items.push(Item::new(ItemId::WifiIpMode, t(T::WifiIpMode), ItemValue::Choice(mode.into())));
        let field = |id: IpField, optional: bool| {
            let text = &d.values[id as usize];
            let empty = t(match id {
                IpField::Gateway => T::WifiIpLocalOnly,
                _ if optional => T::WifiIpOptional,
                _ => T::WifiIpRequired,
            });
            let value = if text.is_empty() { empty } else { text.as_str() };
            Item::new(ItemId::WifiIpField(id), t(label(id)), ItemValue::Info(value.into()))
        };
        if d.manual {
            items.push(field(IpField::Address, false));
            items.push(field(IpField::Netmask, false));
            items.push(field(IpField::Gateway, true));
        } else {
            items.push(Item::new(ItemId::WifiIpDns, t(T::WifiIpDns), ItemValue::Toggle(d.custom_dns)));
        }
        if d.manual || d.custom_dns {
            items.push(field(IpField::Primary, d.manual));
            items.push(field(IpField::Secondary, true));
        }
        let action = match self.wifi_ssid() {
            Some(current) if current == editor.ssid => T::WifiIpReconnect,
            Some(_) => T::WifiIpSave,
            None => T::WifiIpConnect,
        };
        items.push(Item::new(ItemId::WifiIpSave, t(action), ItemValue::Button));
        items
    }

    pub(super) fn change_wifi_ip(&mut self, id: &ItemId) {
        let Some(d) = self.wifi.editor.as_mut().and_then(|e| e.draft.as_mut()) else { return };
        match id {
            ItemId::WifiIpMode => d.manual = !d.manual,
            ItemId::WifiIpDns => d.custom_dns = !d.custom_dns,
            _ => return,
        }
    }

    pub(super) fn edit_wifi_ip(&mut self, field: IpField) {
        if let Some(d) = self.wifi.editor.as_ref().and_then(|e| e.draft.as_ref()) {
            self.keyboard = Some(Keyboard::ipv4(self.t(label(field)).into(), field, &d.values[field as usize]));
        }
    }

    pub(super) fn set_wifi_ip_field(&mut self, field: IpField, text: String) {
        if let Some(d) = self.wifi.editor.as_mut().and_then(|e| e.draft.as_mut()) {
            d.values[field as usize] = text;
            self.revision += 1;
        }
    }

    fn ip_error(&self, field: IpField) -> String {
        match field {
            IpField::Netmask => self.t(T::WifiIpInvalidMask).into(),
            IpField::Gateway => self.t(T::WifiIpInvalidGateway).into(),
            _ => T::WifiIpInvalid.fmt(self.lang(), &[self.t(label(field))]),
        }
    }

    pub(super) fn save_wifi_ip(&mut self) {
        let Some(editor) = &self.wifi.editor else { return };
        let Some(d) = &editor.draft else { return };
        if self.wifi.saving_ip.is_some() {
            return;
        }
        let ip = match d.config() {
            Ok(ip) => ip,
            Err(field) => {
                if let Some(i) = self.wifi_ip_items(editor).iter().position(|it| it.id == ItemId::WifiIpField(field)) {
                    self.focus.item = i;
                }
                self.toast(self.ip_error(field));
                return;
            }
        };
        let ssid = editor.ssid.clone();
        let connect = self.wifi_ssid().is_none_or(|current| current == ssid);
        self.wifi.saving_ip = Some(ssid.clone());
        self.system.send(Request::WifiSaveIp { ssid, ip, connect });
    }

    pub(super) fn wifi_ip_saved(&mut self, ssid: &str, outcome: IpOutcome) {
        if self.wifi.saving_ip.as_deref() != Some(ssid) {
            return;
        }
        self.wifi.saving_ip = None;
        if outcome != IpOutcome::SaveFailed {
            self.close_wifi_ip();
        }
        match outcome {
            IpOutcome::Connected => self.toast(T::WifiConnectedTo.fmt(self.lang(), &[ssid])),
            IpOutcome::ReconnectFailed => self.toast(self.t(T::WifiIpReconnectFailed)),
            IpOutcome::NeedsAutoConnect => self.toast(self.t(T::WifiIpNeedsAuto)),
            IpOutcome::SaveFailed => self.toast(self.t(T::WifiIpSaveFailed)),
            IpOutcome::Saved => self.toast(T::WifiIpSaved.fmt(self.lang(), &[ssid])),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::test_prefix;
    use crate::input::{Action, Input, TextInput};
    use crate::system::{Event, System, WifiNetwork, WifiState};

    fn press(action: Action) -> Input {
        Input { pressed: vec![action], ..Input::default() }
    }

    fn select(app: &mut App, id: ItemId) {
        let items = app.settings_items(app.focused_category());
        app.focus.item = items.iter().position(|item| item.id == id).unwrap();
        app.settings_input(&press(Action::A));
    }

    fn type_ip(app: &mut App, field: IpField, value: &str) {
        select(app, ItemId::WifiIpField(field));
        app.keyboard_input(&press(Action::X));
        let text = value.chars().map(TextInput::Char).chain([TextInput::Submit]).collect();
        let revision = app.revision;
        app.keyboard_input(&Input { text, ..Input::default() });
        if app.keyboard.is_none() {
            assert!(app.revision > revision, "accepted values must refresh the cached row");
        }
    }

    #[test]
    fn edit_without_a_lease_validate_save_and_cancel() {
        let prefix = test_prefix("wifi-ip");
        let mut app = App::with_prefix(prefix.clone(), None);
        let (system, requests) = System::for_test();
        app.system = system;
        let mut snap = crate::system::probe(prefix.clone());
        snap.network.clear();
        snap.wifi = Ok(WifiState {
            on: true,
            adapter: true,
            link: WifiLink { ssid: Some("Home".into()), connecting: None, ip: Some(WifiIp::default()), signal: Some(90) },
        });
        app.snapshot = Some(snap);
        app.open_settings_cat_focus(Category::Network, true);
        select(&mut app, ItemId::WifiIp("Home".into()));
        assert_eq!(requests.try_recv().unwrap(), Request::WifiReadIp("Home".into()));
        app.settings_input(&press(Action::B));
        app.on_event(Event::WifiIpRead { ssid: "Home".into(), ip: Some(WifiIp::default()) });
        assert!(app.wifi.editor.is_none(), "a late reply must not reopen the editor");

        app.open_settings_cat_focus(Category::Wifi, true);
        select(&mut app, ItemId::WifiIp("Home".into()));
        assert_eq!(requests.try_recv().unwrap(), Request::WifiReadIp("Home".into()));
        app.on_event(Event::WifiIpRead { ssid: "Home".into(), ip: Some(WifiIp::default()) });
        app.settings_input(&press(Action::Right));
        type_ip(&mut app, IpField::Address, "192.168.1.33");
        app.settings_input(&press(Action::B));
        assert!(requests.try_recv().is_err(), "back discards the draft without writing");
        select(&mut app, ItemId::WifiIp("Home".into()));
        assert_eq!(requests.try_recv().unwrap(), Request::WifiReadIp("Home".into()));
        app.on_event(Event::WifiIpRead { ssid: "Home".into(), ip: Some(WifiIp::default()) });
        assert!(!app.settings_items(Category::Wifi).iter().any(|i| matches!(i.id, ItemId::WifiIpField(_))));
        app.settings_input(&press(Action::Right));
        type_ip(&mut app, IpField::Address, "192.168.1.999");
        assert!(app.keyboard.as_ref().unwrap().invalid_ipv4);
        app.keyboard_input(&press(Action::X));
        assert!(!app.keyboard.as_ref().unwrap().invalid_ipv4);
        app.keyboard_input(&press(Action::Y));
        assert_eq!(app.keyboard.as_ref().unwrap().text, ".");
        app.keyboard_input(&press(Action::B));
        app.keyboard_input(&press(Action::B));
        type_ip(&mut app, IpField::Address, "192.168.1.42");
        type_ip(&mut app, IpField::Gateway, "192.168.2.1");
        select(&mut app, ItemId::WifiIpSave);
        assert!(requests.try_recv().is_err());
        assert_eq!(app.settings_items(Category::Wifi)[app.focus.item].id, ItemId::WifiIpField(IpField::Gateway));
        type_ip(&mut app, IpField::Gateway, "192.168.1.1");
        type_ip(&mut app, IpField::Primary, "1.1.1.1");
        select(&mut app, ItemId::WifiIpSave);
        let Request::WifiSaveIp { ssid, ip, connect } = requests.try_recv().unwrap() else { panic!() };
        assert_eq!(ssid, "Home");
        assert!(connect);
        assert_eq!(ip.manual.unwrap().address.octets(), [192, 168, 1, 42]);
        assert_eq!(ip.dns[0].octets(), [1, 1, 1, 1]);
        app.on_event(Event::WifiIpSaved { ssid: ssid.clone(), outcome: IpOutcome::SaveFailed });
        assert!(app.wifi.editor.is_some());
        select(&mut app, ItemId::WifiIpSave);
        assert!(matches!(requests.try_recv(), Ok(Request::WifiSaveIp { .. })));
        app.on_event(Event::WifiIpSaved { ssid, outcome: IpOutcome::Connected });
        assert!(app.wifi.editor.is_none());

        app.wifi.networks = Some(vec![
            WifiNetwork { ssid: "Other".into(), signal: 54, secured: true, known: true },
            WifiNetwork { ssid: "Guest".into(), signal: 60, secured: false, known: false },
            WifiNetwork { ssid: "Home".into(), signal: 90, secured: true, known: false },
        ]);
        let items = app.settings_items(Category::Wifi);
        let row = |ssid: &str| items.iter().position(|i| i.id == ItemId::WifiNetwork(ssid.into())).unwrap();
        app.focus.item = row("Guest");
        assert_eq!(app.settings_hints(&items), (None, Some(T::Refresh)));
        app.focus.item = row("Home");
        assert_eq!(app.settings_hints(&items).0, Some(T::WifiManage));
        app.focus.item = row("Other");
        app.focus.in_content = false;
        assert_eq!(app.settings_hints(&items), (None, None));
        app.focus.in_content = true;
        assert_eq!(app.settings_hints(&items).0, Some(T::WifiManage));
        app.settings_input(&press(Action::X));
        app.dialog_input(&press(Action::A));
        assert_eq!(requests.try_recv().unwrap(), Request::WifiReadIp("Other".into()));
        assert_eq!(app.settings_hints(&items), (None, None));
        app.on_event(Event::WifiIpRead { ssid: "Other".into(), ip: Some(ip) });
        select(&mut app, ItemId::WifiIpMode);
        select(&mut app, ItemId::WifiIpSave);
        assert_eq!(
            requests.try_recv().unwrap(),
            Request::WifiSaveIp { ssid: "Other".into(), ip: WifiIp::default(), connect: false }
        );
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn dhcp_can_override_dns_and_revert_without_losing_the_draft() {
        let mut draft = Draft::new(WifiIp::default());
        draft.custom_dns = true;
        assert_eq!(draft.config(), Err(IpField::Primary));
        draft.values[IpField::Primary as usize] = "1.1.1.1".into();
        draft.values[IpField::Secondary as usize] = "8.8.8.8".into();
        let ip = draft.config().unwrap();
        assert!(ip.manual.is_none());
        assert_eq!(ip.dns.len(), 2);
        let mut reloaded = Draft::new(ip.clone());
        reloaded.custom_dns = false;
        assert_eq!(reloaded.config().unwrap(), WifiIp::default());
        reloaded.custom_dns = true;
        assert_eq!(reloaded.config().unwrap(), ip);
    }
}
