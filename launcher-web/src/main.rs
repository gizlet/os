//! A browser proof of the Launcher Store, drawn by rayui and fed by the live
//! gizlet.io Store API. The shell, tab order, platform order and query shape
//! follow launcher/src/ui and launcher/src/store.rs.

use rayui::prelude::*;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::ffi::{c_char, CStr, CString};

const API: &str = "https://gizlet.io/api/v1/gizlets";
const TARGET: &str = "aarch64-unknown-linux-gnu";
const TIER: &str = "lite";

/// The same platform order as launcher/src/app.rs::PlatformFilter::ALL,
/// with the Store's All entry first.
#[derive(Clone, Copy)]
struct PlatformSpec {
    key: &'static str,
    label: &'static str,
    name: &'static str,
    icon: Icon,
}

const PLATFORMS: [PlatformSpec; 14] = [
    PlatformSpec {
        key: "all",
        label: "全部",
        name: "所有平台",
        icon: Icon::Grid,
    },
    PlatformSpec {
        key: "native",
        label: "Gizlet",
        name: "原生应用",
        icon: Icon::Gamepad,
    },
    PlatformSpec {
        key: "port",
        label: "移植",
        name: "Ports",
        icon: Icon::Gamepad,
    },
    PlatformSpec {
        key: "portmaster",
        label: "PortMaster",
        name: "PortMaster",
        icon: Icon::Grid,
    },
    PlatformSpec {
        key: "nes",
        label: "NES",
        name: "Nintendo",
        icon: Icon::Gamepad,
    },
    PlatformSpec {
        key: "snes",
        label: "SNES",
        name: "Super Nintendo",
        icon: Icon::Gamepad,
    },
    PlatformSpec {
        key: "gb",
        label: "GB",
        name: "Game Boy",
        icon: Icon::Gamepad,
    },
    PlatformSpec {
        key: "gba",
        label: "GBA",
        name: "Game Boy Advance",
        icon: Icon::Gamepad,
    },
    PlatformSpec {
        key: "pce",
        label: "PCE",
        name: "PC Engine",
        icon: Icon::Gamepad,
    },
    PlatformSpec {
        key: "wswan",
        label: "WSwan",
        name: "WonderSwan",
        icon: Icon::Gamepad,
    },
    PlatformSpec {
        key: "psp",
        label: "PSP",
        name: "PlayStation Portable",
        icon: Icon::Gamepad,
    },
    PlatformSpec {
        key: "dc",
        label: "DC",
        name: "Dreamcast",
        icon: Icon::Gamepad,
    },
    PlatformSpec {
        key: "naomi",
        label: "NAOMI",
        name: "Arcade",
        icon: Icon::Gamepad,
    },
    PlatformSpec {
        key: "atomiswave",
        label: "Atomiswave",
        name: "Arcade",
        icon: Icon::Gamepad,
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageKind {
    Apps,
    NativeGames,
    EmulatorGames,
    Runtimes,
}

impl PageKind {
    fn index(self) -> usize {
        match self {
            Self::Apps => 0,
            Self::NativeGames => 1,
            Self::EmulatorGames => 2,
            Self::Runtimes => 3,
        }
    }

    fn from_index(index: usize) -> Self {
        match index {
            1 => Self::NativeGames,
            2 => Self::EmulatorGames,
            3 => Self::Runtimes,
            _ => Self::Apps,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Apps => "应用",
            Self::NativeGames => "普通游戏",
            Self::EmulatorGames => "模拟器游戏",
            Self::Runtimes => "模拟器工具",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AppSection {
    Featured,
    Downloads,
}

impl AppSection {
    fn index(self) -> usize {
        match self {
            Self::Featured => 0,
            Self::Downloads => 1,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LayoutKind {
    Grid,
    List,
}

impl LayoutKind {
    fn index(self) -> usize {
        match self {
            Self::Grid => 0,
            Self::List => 1,
        }
    }
}

#[derive(Clone)]
enum Msg {
    Page(usize),
    AppSection(usize),
    Platform(usize),
    Layout(usize),
    Install(usize),
    Open(usize),
    Retry,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Rating {
    #[serde(default)]
    average: Option<f32>,
    #[serde(default)]
    count: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Summary {
    #[serde(default)]
    repo: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    names: BTreeMap<String, String>,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    downloads: u64,
    #[serde(default)]
    rating: Rating,
    #[serde(default)]
    awesome: bool,
    #[serde(default)]
    hero: bool,
}

#[derive(Debug, Deserialize)]
struct CatalogResponse {
    #[serde(default)]
    gizlets: Vec<Summary>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoadState {
    Loading,
    Ready,
    Error,
}

extern "C" {
    fn launcher_store_start(url: *const c_char);
    fn launcher_store_json_len() -> i32;
    fn launcher_store_json_copy(ptr: *mut c_char, capacity: i32) -> i32;
    fn launcher_store_error_len() -> i32;
    fn launcher_store_error_copy(ptr: *mut c_char, capacity: i32) -> i32;
}

struct StoreApp {
    page: PageKind,
    app_section: AppSection,
    platform: usize,
    layout: LayoutKind,
    items: Vec<Summary>,
    state: LoadState,
    request_url: String,
    request_started: bool,
    request_finished: bool,
    error: Option<String>,
    queue_count: usize,
    toast: Option<(String, u32)>,
    toast_serial: u32,
}

impl StoreApp {
    fn new() -> Self {
        let mut app = Self {
            page: PageKind::EmulatorGames,
            app_section: AppSection::Featured,
            platform: 7,
            layout: LayoutKind::Grid,
            items: Vec::new(),
            state: LoadState::Loading,
            request_url: String::new(),
            request_started: false,
            request_finished: false,
            error: None,
            queue_count: 0,
            toast: None,
            toast_serial: 0,
        };
        app.begin_request();
        app
    }

    fn begin_request(&mut self) {
        self.request_url = self.make_url();
        self.request_started = false;
        self.request_finished = false;
        self.state = LoadState::Loading;
        self.error = None;
        self.items.clear();
    }

    fn make_url(&self) -> String {
        let category = match self.page {
            PageKind::Apps => "app",
            PageKind::NativeGames | PageKind::EmulatorGames => "game",
            PageKind::Runtimes => "app",
        };
        let sort = match (self.page, self.app_section) {
            (PageKind::Apps, AppSection::Downloads) => "downloads",
            (PageKind::Apps, AppSection::Featured) => "fame",
            _ => "default",
        };
        let mut url = format!(
            "{API}?target={TARGET}&tier={TIER}&channel=dev&hosted=1&split=2&kind=app&category={category}&sort={sort}&limit=48"
        );
        if matches!(self.page, PageKind::EmulatorGames) {
            let key = PLATFORMS[self.platform].key;
            if key != "all" {
                url.push_str("&platform=");
                url.push_str(key);
            }
        }
        url
    }

    fn show(&mut self, message: impl Into<String>) {
        self.toast_serial = self.toast_serial.wrapping_add(1);
        self.toast = Some((message.into(), self.toast_serial));
    }

    fn title_for(item: &Summary) -> String {
        item.names
            .get("zh-CN")
            .or_else(|| item.names.get("zh"))
            .cloned()
            .unwrap_or_else(|| item.name.clone())
    }

    fn subtitle_for(item: &Summary) -> String {
        let category = item.category.as_deref().unwrap_or("app");
        let version = item.version.as_deref().unwrap_or("线上版本");
        format!("{} · {}", category, version)
    }

    fn color_for(item: &Summary, index: usize) -> rayui::ffi::Color {
        if let Some(value) = item.color.as_deref() {
            let hex = value.trim().trim_start_matches('#');
            if hex.len() == 6 {
                if let Ok(rgb_value) = u32::from_str_radix(hex, 16) {
                    return rgb(rgb_value);
                }
            }
        }
        const FALLBACKS: [u32; 8] = [
            0x1e7c80, 0x4d4a98, 0xb55d42, 0x376a9e, 0x967038, 0x3e765a, 0x75548c, 0x45627d,
        ];
        rgb(FALLBACKS[index % FALLBACKS.len()])
    }

    fn icon_for(item: &Summary) -> Icon {
        if item.kind == "service" {
            Icon::Network
        } else if item.category.as_deref() == Some("game") {
            Icon::Gamepad
        } else {
            Icon::Grid
        }
    }

    fn item_detail(&self, item: &Summary) -> String {
        let downloads = if item.downloads > 0 {
            format!("{} downloads", compact_number(item.downloads))
        } else {
            "线上 Store".into()
        };
        let rating = item.rating.average.map_or(String::new(), |value| {
            format!(" · ★ {value:.1} ({} ratings)", item.rating.count)
        });
        format!("{}{}", downloads, rating)
    }

    fn catalog_title(&self) -> String {
        match self.page {
            PageKind::Apps => match self.app_section {
                AppSection::Featured => "精选应用".into(),
                AppSection::Downloads => "下载排行".into(),
            },
            PageKind::NativeGames => "普通游戏".into(),
            PageKind::EmulatorGames => format!("{} 游戏", PLATFORMS[self.platform].label),
            PageKind::Runtimes => "模拟器工具".into(),
        }
    }

    fn current_count_label(&self) -> String {
        match self.state {
            LoadState::Loading => "正在读取线上 Store".into(),
            LoadState::Error => "线上 Store 暂时不可用".into(),
            LoadState::Ready => format!("{} 个结果 · gizlet.io", self.items.len()),
        }
    }

    fn loading_view(&self) -> Element<Msg> {
        surface([
            row([spinner(), text("正在读取 gizlet.io 的线上目录…")])
                .gap(16.0)
                .align(Align::Center),
            text(self.request_url.clone())
                .style(Type::Caption)
                .role(Role::OnSurfaceVariant)
                .wrap(),
        ])
        .gap(18.0)
        .pad(28.0)
        .fill_width()
    }

    fn error_view(&self) -> Element<Msg> {
        let message = self.error.clone().unwrap_or_else(|| "请求失败".into());
        surface([
            text("线上目录读取失败").style(Type::Title),
            text(message).role(Role::Error).wrap(),
            button("重新加载").icon(Icon::Restart).on_press(Msg::Retry),
        ])
        .gap(16.0)
        .pad(28.0)
        .fill_width()
    }

    fn tile_view(&self) -> Element<Msg> {
        if self.items.is_empty() {
            return surface([
                icon(Icon::Grid, 42.0).color(rgb(0x83a5a1)),
                text("这个平台暂时没有公开条目").style(Type::Title),
                text("可以切换左侧平台，或回到全部查看线上目录。").role(Role::OnSurfaceVariant),
            ])
            .gap(14.0)
            .pad(28.0)
            .center()
            .fill_width();
        }
        let columns = ((viewport().0 - 360.0) / 235.0).floor().clamp(2.0, 5.0) as usize;
        let cards = self
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let title = Self::title_for(item);
                let mut card = tile(title, Self::color_for(item, index))
                    .detail(Self::subtitle_for(item))
                    .icon(Self::icon_for(item))
                    .on_press_hint(Msg::Open(index), "详情")
                    .on_secondary(Msg::Install(index), "安装");
                if item.hero || item.awesome {
                    card = card.badge("精选");
                }
                card
            })
            .collect();
        grid(columns, cards).gap(18.0).fill_width()
    }

    fn list_view(&self) -> Element<Msg> {
        if self.items.is_empty() {
            return self.tile_view();
        }
        let rows = self
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let title = Self::title_for(item);
                list_row(title)
                    .icon(Self::icon_for(item))
                    .detail(format!(
                        "{} · {}",
                        Self::subtitle_for(item),
                        self.item_detail(item)
                    ))
                    .badge(if item.awesome || item.hero {
                        "精选"
                    } else {
                        ""
                    })
                    .chevron()
                    .on_press_hint(Msg::Open(index), "详情")
                    .on_secondary(Msg::Install(index), "安装")
            })
            .collect::<Vec<_>>();
        column(rows).gap(5.0).fill_width()
    }

    fn app_body(&self) -> Element<Msg> {
        let section_tabs = row([
            button("精选")
                .button_style(if self.app_section == AppSection::Featured {
                    ButtonStyle::Tonal
                } else {
                    ButtonStyle::Text
                })
                .autofocus()
                .on_press(Msg::AppSection(0)),
            button("下载排行")
                .button_style(if self.app_section == AppSection::Downloads {
                    ButtonStyle::Tonal
                } else {
                    ButtonStyle::Text
                })
                .on_press(Msg::AppSection(1)),
        ])
        .gap(8.0);
        let header = row([
            column([
                text(self.catalog_title()).style(Type::Headline),
                text(self.current_count_label()).role(Role::OnSurfaceVariant),
            ])
            .gap(5.0)
            .width(Size::Fill(1.0)),
            section_tabs,
        ])
        .gap(16.0)
        .align(Align::Center)
        .fill_width();
        let content = match self.state {
            LoadState::Loading => self.loading_view(),
            LoadState::Error => self.error_view(),
            LoadState::Ready => {
                let body = if self.app_section == AppSection::Downloads {
                    self.list_view()
                } else {
                    self.tile_view()
                };
                surface([body]).pad(18.0).fill_width()
            }
        };
        scrolling(column([header, content]).gap(18.0), 1380.0)
    }

    fn platform_panel(&self) -> Element<Msg> {
        let rows = PLATFORMS
            .iter()
            .enumerate()
            .map(|(index, platform)| {
                let count = if platform.key == PLATFORMS[self.platform].key
                    && self.state == LoadState::Ready
                {
                    self.items.len().to_string()
                } else {
                    "·".into()
                };
                let mut row = list_row(platform.label)
                    .icon(platform.icon)
                    .detail(platform.name)
                    .badge(count)
                    .on_press(Msg::Platform(index));
                if index == self.platform {
                    row = row.role(Role::Primary);
                }
                row
            })
            .collect::<Vec<_>>();
        surface([
            row([
                column([
                    text("平台").style(Type::Title),
                    text("直接选择运行平台").role(Role::OnSurfaceVariant),
                ])
                .gap(4.0)
                .width(Size::Fill(1.0)),
                text("14").role(Role::Primary),
            ])
            .align(Align::Center)
            .fill_width(),
            divider(),
            column(rows).gap(3.0).scroll().fill(),
        ])
        .gap(12.0)
        .pad(16.0)
        .width(Size::Fixed(270.0))
        .fill_height()
    }

    fn emulator_body(&self) -> Element<Msg> {
        let header = row([
            column([
                text(self.catalog_title()).style(Type::Headline),
                text(self.current_count_label()).role(Role::OnSurfaceVariant),
            ])
            .gap(5.0)
            .width(Size::Fill(1.0)),
            segmented(
                vec!["网格".to_string(), "列表".to_string()],
                self.layout.index(),
                Msg::Layout,
            ),
        ])
        .gap(16.0)
        .align(Align::Center)
        .fill_width();
        let content = match self.state {
            LoadState::Loading => self.loading_view(),
            LoadState::Error => self.error_view(),
            LoadState::Ready => {
                let body = if self.layout == LayoutKind::List {
                    self.list_view()
                } else {
                    self.tile_view()
                };
                surface([body]).pad(18.0).fill_width()
            }
        };
        let right = column([header, content])
            .gap(18.0)
            .width(Size::Fill(1.0))
            .fill_height();
        row([self.platform_panel(), right]).gap(18.0).fill()
    }

    fn placeholder_body(&self) -> Element<Msg> {
        let text_body = match self.page {
            PageKind::NativeGames => "原生游戏会在这里独立浏览，和模拟器游戏分开。",
            PageKind::Runtimes => "模拟器本身单独放在这里，游戏详情页只提示所需运行环境。",
            _ => "",
        };
        surface([
            icon(
                if self.page == PageKind::NativeGames {
                    Icon::Gamepad
                } else {
                    Icon::Grid
                },
                54.0,
            )
            .color(rgb(0x7adfba)),
            text(self.page.label()).style(Type::Display),
            text(text_body).role(Role::OnSurfaceVariant).wrap(),
            button("浏览模拟器游戏").on_press(Msg::Page(PageKind::EmulatorGames.index())),
        ])
        .gap(18.0)
        .pad(44.0)
        .center()
        .fill()
    }

    fn body(&self) -> Element<Msg> {
        let page_index = self.page.index();
        let content = match self.page {
            PageKind::Apps => self.app_body(),
            PageKind::EmulatorGames => self.emulator_body(),
            PageKind::NativeGames | PageKind::Runtimes => self.placeholder_body(),
        };
        column([self.top_navigation(), content])
            .gap(14.0)
            .fill()
            .on_page(move |delta| {
                let next = (page_index as i8 + delta).rem_euclid(4) as usize;
                Msg::Page(next)
            })
            .key((
                "store-body",
                self.page.index(),
                self.platform,
                self.app_section.index(),
            ))
    }

    fn top_navigation(&self) -> Element<Msg> {
        row([
            PageKind::Apps,
            PageKind::NativeGames,
            PageKind::EmulatorGames,
            PageKind::Runtimes,
        ]
        .into_iter()
        .map(|page| {
            button(page.label())
                .button_style(if page == self.page {
                    ButtonStyle::Tonal
                } else {
                    ButtonStyle::Text
                })
                .on_press(Msg::Page(page.index()))
        }))
        .gap(4.0)
        .fill_width()
    }
}

impl App for StoreApp {
    type Msg = Msg;

    fn title(&self) -> String {
        "Gizlet Launcher Store".into()
    }

    fn theme(&self) -> Theme {
        Theme::with_colors(ColorScheme::dark().with_primary(rgb(0x80e3bb)))
            .with_density(Density::comfortable())
    }

    fn seed_text(&self) -> Vec<String> {
        [
            "商店",
            "应用",
            "普通游戏",
            "模拟器游戏",
            "模拟器工具",
            "精选",
            "下载排行",
            "网格",
            "列表",
            "正在读取 gizlet.io 的线上目录…",
            "重新加载",
            "直接选择运行平台",
            "全部",
            "PortMaster",
            "Nintendo",
            "Game Boy Advance",
            "PlayStation Portable",
            "没有公开条目",
            "详情",
            "安装",
            "已加入下载队列",
        ]
        .into_iter()
        .map(String::from)
        .collect()
    }

    fn tick(&mut self, _cx: &mut Cx) -> bool {
        if self.request_finished {
            return false;
        }
        if !self.request_started {
            let Ok(url) = CString::new(self.request_url.clone()) else {
                self.state = LoadState::Error;
                self.error = Some("Store URL 无效".into());
                self.request_finished = true;
                return true;
            };
            unsafe { launcher_store_start(url.as_ptr()) };
            self.request_started = true;
            return true;
        }
        if let Some(error) = bridge_string(launcher_store_error_len, launcher_store_error_copy) {
            self.state = LoadState::Error;
            self.error = Some(error);
            self.request_finished = true;
            return true;
        }
        if let Some(json) = bridge_string(launcher_store_json_len, launcher_store_json_copy) {
            match serde_json::from_str::<CatalogResponse>(&json) {
                Ok(response) => {
                    self.items = response.gizlets;
                    self.state = LoadState::Ready;
                }
                Err(error) => {
                    self.state = LoadState::Error;
                    self.error = Some(format!("目录 JSON 无法解析：{error}"));
                }
            }
            self.request_finished = true;
            return true;
        }
        false
    }

    fn view(&self) -> Element<Msg> {
        page("商店")
            .brand()
            .key((
                "store",
                self.page.index(),
                self.platform,
                self.app_section.index(),
                self.layout.index(),
            ))
            .body(self.body())
            .overlay(
                self.toast
                    .as_ref()
                    .map(|(text, serial)| toast(text.clone(), *serial)),
            )
            .into()
    }

    fn update(&mut self, msg: Msg, _cx: &mut Cx) {
        match msg {
            Msg::Page(index) => {
                let page = PageKind::from_index(index);
                if page != self.page {
                    self.page = page;
                    self.layout = LayoutKind::Grid;
                    self.begin_request();
                }
            }
            Msg::AppSection(index) => {
                let next = if index == 0 {
                    AppSection::Featured
                } else {
                    AppSection::Downloads
                };
                if next != self.app_section {
                    self.app_section = next;
                    self.layout = if next == AppSection::Downloads {
                        LayoutKind::List
                    } else {
                        LayoutKind::Grid
                    };
                    self.begin_request();
                }
            }
            Msg::Platform(index) => {
                if index < PLATFORMS.len() && index != self.platform {
                    self.platform = index;
                    self.begin_request();
                }
            }
            Msg::Layout(index) => {
                self.layout = if index == 0 {
                    LayoutKind::Grid
                } else {
                    LayoutKind::List
                };
            }
            Msg::Install(index) => {
                if let Some(item) = self.items.get(index) {
                    self.queue_count += 1;
                    self.show(format!(
                        "已将「{}」加入下载队列 · {}",
                        Self::title_for(item),
                        self.queue_count
                    ));
                }
            }
            Msg::Open(index) => {
                if let Some(item) = self.items.get(index) {
                    let title = Self::title_for(item);
                    let repo = if item.repo.is_empty() {
                        item.id.clone()
                    } else {
                        item.repo.clone()
                    };
                    self.show(format!("{} · {}", title, repo));
                }
            }
            Msg::Retry => self.begin_request(),
        }
    }
}

fn compact_number(value: u64) -> String {
    if value >= 1_000_000 {
        format!("{:.1}M", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}K", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}

fn bridge_string(
    len_fn: unsafe extern "C" fn() -> i32,
    copy_fn: unsafe extern "C" fn(*mut c_char, i32) -> i32,
) -> Option<String> {
    let len = unsafe { len_fn() };
    if len <= 0 {
        return None;
    }
    let mut bytes = vec![0u8; len as usize];
    let ok = unsafe { copy_fn(bytes.as_mut_ptr() as *mut c_char, len) };
    if ok == 0 {
        return None;
    }
    let value = CStr::from_bytes_until_nul(&bytes)
        .ok()?
        .to_string_lossy()
        .into_owned();
    (!value.is_empty()).then_some(value)
}

fn scrolling(content: Element<Msg>, max: f32) -> Element<Msg> {
    column([content.fill_width().max_width(max)])
        .align(Align::Center)
        .fill_width()
        .scroll()
        .fill()
        .padding(Insets::xy(14.0, 10.0))
}

fn main() {
    rayui::run(StoreApp::new());
}
