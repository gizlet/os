//! Interface strings in Simplified Chinese and English.

use crate::settings::Language;

macro_rules! strings {
    ($($key:ident => $zh:literal, $en:literal;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum T { $($key),* }

        impl T {
            pub const ALL: &'static [T] = &[$(T::$key),*];

            /// The string in `lang`, which must already be resolved.
            pub fn get(self, lang: Language) -> &'static str {
                match (self, lang) {
                    $((T::$key, Language::ZhCn) => $zh, (T::$key, _) => $en,)*
                }
            }
        }
    };
}

strings! {
    Back => "返回", "Back";
    Ok => "确定", "OK";
    Select => "选择", "Select";
    Refresh => "刷新", "Refresh";
    Change => "调整", "Adjust";
    Delete => "删除", "Delete";
    Close => "关闭", "Close";

    Apps => "应用", "Apps";
    Games => "游戏", "Games";
    Library => "应用库", "Library";
    Recent => "最近使用", "Recent";
    ViewAll => "查看全部", "View All";
    AllLibrary => "全部 · {}", "All · {}";
    ViewAllCaption => "共 {} 款应用与游戏", "{} games & apps installed";
    NoInstalledApps => "还没有安装应用", "No apps installed yet";
    NoInstalledAppsBody => "前往商店浏览和安装游戏与应用。", "Browse and install games and apps in the Store.";
    FilterPlatform => "平台", "Platform";
    PlatformAll => "全部", "All";
    PlatformNative => "原生", "Native";
    PlatformPortMaster => "PortMaster", "PortMaster";
    PlatformNes => "NES", "NES";
    PlatformSnes => "SNES", "SNES";
    PlatformGb => "GB", "GB";
    PlatformGba => "GBA", "GBA";
    PlatformPce => "PCE", "PCE";
    PlatformWSwan => "WSwan", "WSwan";
    PlatformPsp => "PSP", "PSP";
    Tags => "标签", "Tags";
    FilterByTag => "按标签筛选", "Filter by Tag";
    ClearFilter => "清除", "Clear";
    SyncingTags => "正在同步标签…", "Syncing tags…";
    NoTagsAvailable => "当前暂无可用标签", "No tags available";
    TagScopePlatform => "当前平台：{}", "Platform: {}";
    TagScopeServices => "全部已装服务", "All installed services";
    TagAction => "动作", "Action";
    TagAdventure => "冒险", "Adventure";
    TagArcade => "街机与复古", "Arcade & retro";
    TagPuzzle => "益智", "Puzzle";
    TagPlatformer => "平台跳跃", "Platformer";
    TagRpg => "角色扮演与肉鸽", "RPG & roguelike";
    TagRacing => "竞速", "Racing";
    TagShooter => "射击", "Shooter";
    TagStrategy => "策略与卡牌", "Strategy & cards";
    TagSports => "体育", "Sports";
    TagSimulation => "模拟经营", "Simulation";
    TagCasual => "休闲与亲子", "Casual & family";
    TagEmulator => "模拟器", "Emulators";
    TagMedia => "音乐与影音", "Music & media";
    TagReading => "阅读", "Reading";
    TagProductivity => "效率", "Productivity";
    TagLearning => "学习", "Learning";
    TagUtility => "实用工具", "Utilities";
    TagDeveloper => "开发者工具", "Developer tools";
    TagNetwork => "网络与远程", "Network & remote";
    TagSync => "同步与备份", "Sync & backup";
    TagServer => "服务器", "Servers";
    Open => "打开", "Open";
    ChangePage => "翻页", "Page";
    Store => "商店", "Store";
    Settings => "设置", "Settings";
    Power => "电源", "Power";
    EmptyTitle => "还没有安装程序", "No apps installed yet";
    EmptyBody => "用 gizlet install 安装的程序会出现在这里。", "Apps you install with gizlet install appear here.";
    Starting => "正在启动 {}", "Starting {}";
    Cancel => "取消", "Cancel";

    NowPlaying => "正在播放", "Now Playing";
    NowPlayingPlaying => "播放中", "Playing";
    NowPlayingPaused => "已暂停", "Paused";
    NowPlayingLive => "直播", "Live";
    NowPlayingVolume => "音乐音量", "Music Volume";
    NowPlayingOpen => "打开 {}", "Open {}";
    NowPlayingSource => "切换来源", "Source";
    NowPlayingSeek => "快退 / 快进 10 秒", "Back / Ahead 10 s";
    NowPlayingSkipTo => "播放这一项", "Play This";
    BackgroundStopped => "已停止后台播放：{}", "Background audio stopped: {}";

    StoreUpdates => "更新", "Updates";
    StoreUpdateAll => "全部更新", "Update All";
    StoreUpToDate => "已是最新版本", "Everything is up to date";
    StoreUpToDateBody => "从商店安装的程序有新版本时会显示在这里。", "Apps and services from the Store show here when a new version is out.";
    StoreEmptyTab => "这里暂时还没有内容", "Nothing here yet";
    StoreEmptyTabBody => "按 Y 搜索，或按 X 用 GitHub 仓库或短 ID 查找。", "Press Y to search, or X to find a gizlet by GitHub repository or Short ID.";
    StoreEmptyGamesPlatform => "该平台下还没有收录游戏", "No games on this platform yet";
    StoreEmptyAppsPlatform => "该平台下还没有收录应用", "No apps on this platform yet";
    StoreEmptyPlatformBody => "按 L2 / R2 或方向键切换其他平台，也可按 Y 搜索。", "Press L2 / R2 or D-pad to switch platforms, or Y to search.";
    StoreBrowse => "浏览", "Browse";
    StoreLoadingList => "正在加载列表…", "Loading list…";

    ParentalControls => "家长控制", "Parental Controls";
    KidsHello => "{}，玩点什么？", "Hi {}, what's next?";
    KidsEmptyTitle => "还没有可以玩的应用", "No apps yet";
    KidsEmptyBody => "请家长在你的档案里选择允许使用的应用。", "Ask a parent to choose apps in your profile.";
    KidsNotAllowed => "{} 需要家长允许才能打开", "{} needs a parent's permission";
    KidsDone => "完成", "Done";
    PinSwitch => "输入家长 PIN 以切换到 {}", "Enter the parent PIN to switch to {}";
    PinUnlock => "输入家长 PIN", "Enter the parent PIN";
    PinNew => "设置 4 到 8 位数字的家长 PIN", "Choose a parent PIN of 4 to 8 digits";
    PinConfirm => "再输入一次新的 PIN", "Enter the new PIN again";
    PinInvalid => "PIN 须为 4 到 8 位数字", "The PIN must be 4 to 8 digits";
    PinMismatch => "两次输入的 PIN 不一致", "The PINs don't match";
    PinWrong => "PIN 不正确", "Wrong PIN";
    PinWait => "请 {} 秒后再试", "Try again in {} seconds";
    PinSaved => "已保存家长 PIN", "Parent PIN saved";
    ParentalChangePin => "更改家长 PIN", "Change Parent PIN";
    ParentalAllowedApps => "允许使用的应用", "Allowed Apps";
    ParentalEditApps => "管理允许使用的应用", "Manage Allowed Apps";
    ParentalNoApps => "还没有安装应用", "No apps installed yet";
    ParentalNewApps => "新安装的应用需要在这里单独允许。", "Apps installed later must be allowed here first.";
    ProfileChild => "儿童模式", "Kids mode";
    StoreDetails => "详情", "Details";
    StoreUpdatesAvailable => "{} 个可更新", "{} updates available";
    StoreUpdate => "更新", "Update";
    StoreWait => "请等待商店完成安装。", "Wait for the Store to finish installing.";
    StoreUpdateQueued => "已开始更新", "Update queued";
    StoreUpdatesQueued => "已排队 {} 个更新", "{} updates queued";
    Search => "搜索", "Search";
    StoreLink => "直接查找", "Direct Lookup";
    StoreSearchTitle => "搜索商店", "Search the Store";
    StoreLinkTitle => "选择查找方式", "Choose a Lookup Method";
    StoreLinkGithub => "GitHub 仓库", "GitHub Repository";
    StoreLinkShortId => "短 ID", "Short ID";
    StoreLinkGithubPrompt => "输入 GitHub 仓库名，例如 gizlet/overeaten", "Enter owner/repo, e.g. gizlet/overeaten";
    StoreLinkShortIdPrompt => "输入短 ID，例如 rocket", "Enter a Short ID, e.g. rocket";
    StoreResults => "“{}”的结果", "Results for \"{}\"";
    StoreAll => "全部应用", "All Apps";
    StoreNoResults => "没有找到", "Nothing found";
    StoreNoResultsBody => "换个词试试，或按 X 用 GitHub 仓库或短 ID 查找。", "Try other words, or press X to find it by GitHub repository or Short ID.";
    StoreOffline => "没有连接网络", "You're offline";
    StoreOfflineBody => "连接 Wi-Fi 后就能浏览和安装。", "Connect to Wi-Fi to browse and install.";
    StoreUnreachable => "商店暂时打不开", "The Store can't be reached";
    StoreWifi => "Wi-Fi 设置", "Wi-Fi Settings";
    StoreRetry => "重试", "Try Again";
    StoreSaved => "离线中，显示的是上次保存的列表", "Offline: showing the lists saved last time";
    StoreLoading => "正在打开商店", "Opening the Store";
    StoreOpening => "正在打开链接", "Opening the link";
    StoreInstall => "安装", "Install";
    StoreUpdateTo => "更新到 {}", "Update to {}";
    StoreManage => "管理", "Manage";
    StoreUninstall => "卸载", "Uninstall";
    StoreQueued => "排队中", "Queued";
    StoreDownloadCenter => "下载中心", "Download Center";
    StoreNoDownloads => "没有下载任务", "No downloads";
    StoreAccount => "Gizlet 账号", "Gizlet Account";
    StoreSignInWhy => "登录后，下载计入你的 Fame", "Sign in so downloads earn you Fame";
    StoreSignInWhyBody => "这台设备登录前的下载也会计入。浏览和安装不需要登录。打开 AI 后，app 用这个账号的 AI。", "Downloads this device made before you sign in count too. Browsing and installing work without an account. With AI on, apps use this account's AI.";
    AiSection => "AI", "AI";
    AiAllow => "允许 app 使用 AI", "Allow Apps to Use AI";
    AiProvider => "AI 提供商", "AI Provider";
    AiProviderChecking => "正在检查 AI 提供商", "Checking the AI provider";
    AiProviderConnected => "已连接 OpenRouter", "OpenRouter connected";
    AiProviderUnlinked => "未连接", "Not connected";
    AiProviderSignedOut => "先登录 Gizlet 账号", "Sign in first";
    AiProviderUnknown => "暂时无法检查", "Can't check now";
    AiConnect => "连接 AI 提供商", "Connect an AI provider";
    AiConnectBody => "在手机或电脑上打开 {}，登录同一个账号，连接 OpenRouter。", "On a phone or computer, open {}, sign in to the same account and connect OpenRouter.";
    AiTest => "测试对话和语音", "Test Chat and Speech";
    AiTesting => "正在测试对话和语音", "Testing chat and speech";
    AiTestPassed => "AI 正常：对话和语音都通过了", "AI works: chat and speech passed";
    AiTestFailed => "测试没有通过", "The test failed";
    AiSpeakerBusy => "扬声器正被占用，没能播放测试语音", "The speaker is busy, so the test speech didn't play";
    AiGateway => "app 用的地址", "Address for Apps";
    StoreSignIn => "登录 gizlet.io", "Sign In to gizlet.io";
    StoreSignInStarting => "正在获取登录码", "Getting a sign-in code";
    StoreSignInOpen => "用手机或电脑打开", "On a phone or computer, open";
    StoreSignInCode => "输入登录码", "Enter the code";
    StoreSignInWaiting => "等待确认", "Waiting for approval";
    StoreSignInCancel => "取消登录", "Cancel Sign-In";
    StoreSignedInAs => "已登录", "Signed in as";
    StoreAccountEmail => "邮箱", "Email";
    StoreSignOut => "退出登录", "Sign Out";
    StoreSignedIn => "已登录：{}", "Signed in as {}";
    StoreSignedOut => "已退出登录", "Signed out";
    StoreSignInExpired => "登录码已过期，请重新登录", "The code expired; sign in again";
    StoreSignInDenied => "登录请求被拒绝了", "The sign-in was declined";
    SettingsConnection => "连接", "Connection";
    SettingsDevice => "设备", "Device";
    SettingsGeneral => "通用", "General";
    SettingsFamily => "家庭", "Family";
    StoreFeatured => "精选", "Featured";
    StoreCancelDownload => "取消下载", "Cancel download";
    StoreCancelling => "正在取消", "Cancelling";
    StoreCancelled => "已取消 {}", "Cancelled {}";
    StorePreparing => "正在准备下载", "Preparing download";
    StoreDownloading => "下载中 {}%", "Downloading {}%";
    StoreInstalling => "正在安装", "Installing";
    StoreRemoving => "正在卸载", "Removing";
    StoreInstalled => "已安装 {}", "Installed {}";
    StoreInstalledChip => "已安装", "Installed";
    StoreServiceInstalled => "已安装服务 {}，正在运行", "Installed the service {}; it's running";
    StoreUpdated => "已更新 {}", "Updated {}";
    StoreRemoved => "已卸载 {}", "Removed {}";
    StoreUnlisted => "仅链接", "Link Only";
    StoreUnlistedNote => "通过链接打开，尚未被选进商店。", "Opened by link; not picked for the Store yet.";
    StoreService => "后台服务", "Background Service";
    StoreRuntime => "运行时", "Runtime";
    StoreGame => "游戏", "Game";
    StoreApp => "应用", "App";
    StoreServiceConfirm => "{} 是后台服务：现在启动，并在开机时自动启动。{}", "{} is a background service: it starts now and at every boot.{}";
    StoreServiceCapabilities => "它需要的权限：{}。", " It needs permission to {}.";
    StoreServiceNoCapabilities => "它不需要特殊权限。", " It needs no special permissions.";
    CapNetAdmin => "设置网络（CAP_NET_ADMIN）", "configure the network (CAP_NET_ADMIN)";
    CapNetBindService => "使用 1024 以下的端口（CAP_NET_BIND_SERVICE）", "listen on ports below 1024 (CAP_NET_BIND_SERVICE)";
    CapNetRaw => "收发原始网络数据包（CAP_NET_RAW）", "send and receive raw network packets (CAP_NET_RAW)";
    StoreUninstallConfirm => "卸载 {}？它的存档会保留。", "Uninstall {}? Its saves are kept.";
    StoreUninstallServiceConfirm => "卸载服务 {}？它会停止运行，状态和设置会保留。", "Uninstall the service {}? It stops; its state and settings are kept.";
    StoreNoPackage => "没有适合这台掌机的版本", "No version for this handheld";
    StoreOtherSource => "这台掌机上的版本不是从这里安装的。从这里安装会替换它，存档保留。", "The copy on this handheld wasn't installed from here. Installing from here replaces it and keeps its saves.";
    StoreVersion => "版本", "Version";
    StoreSize => "大小", "Size";
    StoreRating => "评分", "Rating";
    StoreNoRating => "暂无", "None yet";
    StoreDownloads => "下载", "Downloads";
    StoreLicense => "许可", "License";
    StoreScreenshots => "截图", "Screenshots";
    StoreControls => "按键", "Controls";
    StoreAbout => "简介", "About";
    StoreFullScreen => "全屏", "Full Screen";
    StoreMore => "更多", "More";
    StorePageFailed => "打不开这个页面", "This page can't be opened";
    StoreTakenDown => "这个 gizlet 已被下架。", "This gizlet was taken down.";
    StoreBlocked => "这个 gizlet 含有恶意软件，已被删除。", "This gizlet was removed because it contained malware.";
    StoreFame => "声望", "Fame";
    StoreLikes => "点赞", "Likes";
    StoreComments => "评论", "Comments";
    StoreDeveloper => "开发者", "Developer";
    StoreOrganization => "组织", "Organization";
    StoreFollowers => "{} 位关注者", "{} followers";
    StoreLikeComment => "点赞和评论", "Like & Comment";
    StoreWebsite => "网站", "Website";
    StoreFollowNote => "喜欢的话，用手机扫码去网页点赞、评论，或关注开发者。", "Like it? Scan with your phone to like it and comment on the web, or follow its developer.";
    StoreScanPhone => "用手机扫码打开", "Scan with your phone";
    StoreShowQr => "放大二维码", "Show QR Code";

    PowerTitle => "电源选项", "Power Options";
    Sleep => "睡眠", "Sleep";
    Reboot => "重新启动", "Restart";
    PowerOff => "关机", "Power Off";

    CatNetwork => "网络", "Network";
    CatSsh => "远程连接", "Remote Connection";
    RemoteSection => "远程访问", "Remote Access";
    SshSection => "SSH", "SSH";
    RemoteWeb => "远程访问", "Remote Access";
    RemoteAbout => "登录 Gizlet 账号后，同一账号的电脑和浏览器可通过 Wi-Fi 或 USB 连接管理这台掌机：应用、文件、系统和日志。", "Sign in so computers and browsers using the same Gizlet account can manage this handheld over Wi-Fi or USB: apps, files, system and logs.";
    RemoteNeedsSignIn => "需要先登录", "Sign in first";
    RemoteBrowsers => "浏览器访问", "Browser Access";
    RemoteBrowsersOff => "macOS 和 Windows 版 Gizlet 会自己找到这台掌机。要在网页浏览器里打开它，先打开「浏览器访问」。", "The macOS and Windows Gizlet apps find this handheld on their own. To open it in a web browser, turn on Browser Access.";
    RemoteBrowsersRisk => "浏览器经未加密的 HTTP 连接：在不信任的网络里，别人可能篡改浏览器的连接。用完请关掉。", "Browsers connect over unencrypted HTTP: on a network you don't trust, someone could tamper with a browser's connection. Turn it off when you're done.";
    RemoteAccount => "账号", "Account";
    RemoteConnected => "已连接", "Connected";
    RemoteComputer => "桌面端", "Computer";
    RemoteBrowser => "浏览器", "Browser";
    RemoteJustNow => "刚刚", "just now";
    RemoteMinutesAgo => "{} 分钟前", "{} min ago";
    RemoteHoursAgo => "{} 小时前", "{} h ago";
    RemoteDisconnect => "断开", "Disconnect";
    RemoteDisconnectAsk => "断开 {}？它要重新向 gizlet.io 确认身份才能再连上。", "Disconnect {}? It has to confirm with gizlet.io again to reconnect.";
    RemoteClientConnected => "{} 已连接", "{} connected";
    RemoteSignedOutOnSite => "Gizlet 账号已在网页上退出，远程访问已关闭", "Signed out on gizlet.io; Remote Access is off";
    RemoteStarting => "正在启动…", "Starting…";
    RemoteNoNetwork => "等待网络连接", "Waiting for network";
    UsbDeviceSection => "USB 连接电脑", "USB Computer Mode";
    UsbDeviceToggle => "USB 连接电脑", "Connect to Computer (USB)";
    UsbDeviceAbout => "开启后将 OTG 切为设备模式，用 USB 线连电脑共享网络、传文件与 SSH。R36S V30 / R36MAX2 会暂时停用板载 Wi-Fi，重启后恢复主机模式。", "Switches OTG to device mode to share a computer's internet, manage files and use SSH over USB. Temporarily pauses onboard Wi-Fi on R36S V30 / R36MAX2; resets to host mode on reboot.";
    UsbDeviceWaiting => "等待插入电脑…", "Waiting for computer…";
    UsbDeviceWaitingBody => "板载 Wi-Fi 已暂停以释放 OTG 口。用数据线连接装有 Gizlet 的电脑即可共享网络并管理文件。", "Onboard Wi-Fi is paused to free OTG. Connect to a computer running Gizlet to share internet and manage files.";
    UsbDeviceConnected => "已连接电脑", "Connected to computer";
    UsbDeviceConnectedTo => "已连接 · {}", "Connected · {}";
    UsbDeviceSharingLabel => "网络共享", "Internet Sharing";
    UsbDeviceSharingActive => "已通过电脑上网", "Online via computer";
    UsbDeviceSharingDirect => "仅直连（未共享网络）", "Direct link only";
    UsbDeviceAwaitingUnplug => "待拔线后切回主机", "Unplug cable to return to host";
    UsbDeviceAwaitingUnplugBody => "已断开 USB 会话并关闭 5V 供电。拔掉 USB 线后将自动切回主机模式。", "USB session stopped and 5V VBUS kept off. Unplug the cable to return to host mode automatically.";
    UsbDeviceUnplugModal => "请先拔掉连接电脑的 USB 线，再切回主机模式（防止 5V 供电冲突）。", "Unplug the USB cable from your computer before returning to host mode (prevents 5V VBUS backfeed).";
    UsbDeviceExtBusy => "请先拔出外部 USB 设备（{}）再开启 USB 连接电脑", "Unplug the USB peripheral ({}) before enabling USB Computer Mode";
    UsbDeviceWifiBlocked => "请先关闭「远程连接 → USB 连接电脑」再开启 Wi-Fi", "Turn off Remote Connection → USB Computer Mode before turning on Wi-Fi";
    UsbDeviceActiveInUsbPage => "当前处于「USB 连接电脑」模式，OTG 已切为设备并关闭 5V 供电。关闭远程连接中的该开关后可接外部 USB 外设。", "USB Computer Mode is active (OTG in device mode with 5V VBUS off). Turn it off in Remote Connection to use external USB peripherals.";
    RemoteAddress => "地址", "Address";
    RemoteQr => "手机扫码", "Scan with a Phone";
    RemoteQrHint => "按 A 显示二维码", "A shows a QR code";
    RemoteScan => "用同一网络里的手机扫一扫", "Scan with a phone on the same network";
    RemoteWarning => "只有登录 {} 账号的电脑和浏览器能打开这些地址。", "Only computers and browsers signed in as {} can open these addresses.";
    RemoteWebOn => "网页已开", "Web on";
    RemoteWebOff => "网页关", "Web off";
    RemoteSshOn => "SSH 开", "SSH on";
    RemoteSshOff => "SSH 关", "SSH off";
    RemoteUpdated => "已更新 {}", "Updated {}";
    RemoteUninstalled => "已卸载 {}", "Uninstalled {}";
    RemoteRuntime => "Runtime 已更新，之后打开的 app 用它", "The runtime is updated for apps opened from now";
    RemoteLauncher => "Launcher {} 已安装，重启掌机后使用", "Launcher {} is installed; restart the handheld to use it";
    CatDisplay => "显示", "Display";
    CatSound => "声音", "Sound";
    CatBattery => "电池", "Battery";
    CatControls => "控制器", "Controls";
    CatLanguage => "语言", "Language";
    CatTime => "日期与时间", "Date & Time";
    CatSystem => "系统", "System";
    CatProfiles => "档案", "Profiles";
    CatPrinters => "打印机", "Printers";
    PrintersAdded => "打印机", "Printers";
    PrintersNone => "还没有打印机", "No printers yet";
    PrintersNoneBody => "添加附近找到的打印机，或输入打印机地址。", "Add a printer found nearby, or enter its address.";
    PrintPaper => "默认纸张", "Default paper";
    PrintQueue => "打印队列", "Print queue";
    PrintNearby => "附近的打印机", "Nearby printers";
    PrintSearching => "正在查找打印机…", "Looking for printers…";
    PrintSearch => "重新查找", "Search again";
    PrintNoneNearby => "附近没有找到打印机", "No printers found nearby";
    PrintNoneNearbyBody => "确认打印机已开机，并与掌机连在同一个 Wi-Fi 网络。", "Make sure the printer is on and on the same Wi-Fi network as the handheld.";
    PrintAddAddress => "按地址添加", "Add by address";
    PrintAddressTitle => "打印机地址（ipp:// 或 ipps://）", "Printer address (ipp:// or ipps://)";
    PrintAddressInvalid => "地址需以 ipp:// 或 ipps:// 开头", "The address starts with ipp:// or ipps://";
    PrintAdd => "添加", "Add";
    PrintAdding => "正在添加 {}…", "Adding {}…";
    PrintAdded => "已添加 {}", "Added {}";
    PrintRemoved => "已移除 {}", "Removed {}";
    PrintRemove => "移除打印机", "Remove printer";
    PrintRemoveConfirm => "移除 {}？等待中的打印任务会被取消。", "Remove {}? Its waiting jobs are canceled.";
    PrintTestPage => "打印测试页", "Print a test page";
    PrintTestPageSent => "测试页已发送", "Test page sent";
    PrintMakeDefault => "设为默认打印机", "Make default";
    PrintDefault => "默认", "Default";
    PrintChecking => "正在检查…", "Checking…";
    PrintCancelJob => "取消打印", "Cancel job";
    PrintCancelConfirm => "取消“{}”？", "Cancel \"{}\"?";
    PrintCanceled => "已取消打印", "Job canceled";
    PrintBusy => "请等待当前操作完成", "Wait for the current change to finish";
    PrinterReady => "就绪", "Ready";
    PrinterPrinting => "正在打印", "Printing";
    PrinterOffline => "离线", "Offline";
    PrinterOutOfPaper => "缺纸", "Out of paper";
    PrinterJam => "卡纸", "Paper jam";
    PrinterDoorOpen => "盖板未关", "Cover open";
    PrinterOutOfInk => "墨粉或墨水用完", "Out of ink or toner";
    PrinterStopped => "已停止", "Stopped";
    JobPending => "等待中", "Waiting";
    JobPrintingPages => "正在打印 {}/{}", "Printing {}/{}";
    JobCompleted => "已完成", "Printed";
    JobCanceled => "已取消", "Canceled";
    JobAborted => "失败", "Failed";
    JobWaitingFor => "等待：{}", "Waiting: {}";
    ProfileDefault => "默认", "Default";
    ProfileCurrent => "当前", "Current";
    ProfileNextBoot => "下次开机", "Next boot";
    ProfileCreate => "新建档案", "New Profile";
    ProfileAbout => "每个档案的数据各自独立", "Each profile keeps its own data";
    ProfileAboutBody => "设置、最近游玩记录、存档和服务数据按档案分开，安装的应用和服务所有档案共用。切换档案会先停止当前档案的服务，再重启掌机。", "Settings, recent history, saves and service data are kept per profile; installed apps and services are shared. Switching stops this profile's services, then restarts the handheld.";
    ProfileSwitch => "切换到此档案", "Switch to This Profile";
    ProfileRename => "重命名", "Rename";
    ProfileSwitchConfirm => "切换到 {}？掌机将重新启动", "Switch to {}? The handheld restarts";
    ProfileSwitchRestart => "切换并重启", "Switch and Restart";
    ProfileSwitching => "正在切换到 {}…", "Switching to {}…";
    ProfileSwitched => "已切换到 {}", "Switched to {}";
    ProfileDeleteConfirm => "删除 {} 及其全部数据？此操作无法撤销", "Delete {} and all its data? This can't be undone";
    ProfileDeleted => "已删除 {}", "Deleted {}";
    ProfileCreated => "已创建 {}", "Created {}";
    ProfileRenamed => "已重命名为 {}", "Renamed to {}";
    ProfileNameTitle => "档案名称（最多 24 个字符）", "Profile name (up to 24 characters)";
    ProfileNameTaken => "已有同名档案", "Another profile has this name";
    ProfileNameInvalid => "名称不能为空，最多 24 个字符，首尾不能是空格", "Use 1 to 24 characters, not starting or ending with a space";
    Services => "服务", "Services";

    OtaTitle => "系统更新", "System updates";
    OtaRuntime => "运行时", "Runtime";
    OtaLauncher => "启动器和 CLI", "Launcher and CLI";
    NetworkOffline => "未连接到网络", "Not connected";
    NetworkOfflineBody => "连接 Wi-Fi、有线网络或移动网络后即可上网。", "Join a Wi-Fi network, or connect an Ethernet adapter or a cellular modem.";
    NetworkConnections => "连接", "Connections";
    NetworkInternet => "互联网", "Internet";
    LinkEthernet => "有线网络", "Ethernet";
    LinkUsbSharing => "USB 共享网络", "USB Internet";
    LinkCellular => "移动网络", "Cellular";
    LinkOther => "其他网络", "Other";
    PublicIp => "公网 IP", "Public IP";
    IpRegion => "IP 地区", "IP region";
    PublicIpRefresh => "刷新网络检测和站点列表", "Refresh detection and site list";
    PublicIpRefreshing => "正在查询网络和站点…", "Looking up network and sites…";
    SiteSection => "Gizlet 服务", "Gizlet services";
    SiteRegion => "地区", "Region";
    SiteRegionAutomatic => "自动（按公网 IP）", "Automatic (by public IP)";
    SiteRegionJump => "跳过 10 项", "Jump 10";
    SiteEffectiveRegion => "生效地区", "Effective region";
    SiteMirror => "官方镜像", "Official mirror";
    SiteMirrorAutomatic => "自动（按地区）", "Automatic (by region)";
    SiteEffective => "生效站点", "Effective site";
    OtaMirror => "下载站点", "Download site";
    SourceDetecting => "检测中…", "Detecting…";
    SourceUnavailable => "无法获取", "Unavailable";
    OtaBoth => "运行时、启动器和 CLI", "Runtime, Launcher and CLI";
    OtaReading => "正在读取版本…", "Reading versions…";
    OtaCheck => "检查更新", "Check for updates";
    OtaChecking => "正在检查更新…", "Checking for updates…";
    OtaCurrent => "没有可用更新", "No update available";
    OtaAvailable => "可更新到 {}", "{} available";
    OtaConfirm => "在后台下载更新？下载完成后可手动重启。", "Download the update in the background? Restart when it is ready.";
    OtaDownload => "后台下载", "Download in background";
    OtaPreparingRuntime => "正在准备运行时…", "Preparing Runtime…";
    OtaDownloadingLauncher => "正在下载启动器…", "Downloading Launcher…";
    OtaVerifying => "正在验证并暂存…", "Verifying and staging…";
    OtaWait => "请等待系统更新完成。", "Wait for the system update to finish.";
    OtaCancel => "取消下载", "Cancel download";
    OtaCancelling => "正在取消系统更新…", "Cancelling the system update…";
    OtaPowerCancels => "重启或关机会取消正在下载的系统更新", "Restarting or powering off cancels the system update download";
    OtaStaged => "{} 已准备就绪", "{} ready to install";
    OtaRestart => "重启以完成更新", "Restart to finish the update";
    OtaRolledBack => "已回退更新 {}", "{} rolled back";
    OtaRunningPrevious => "当前运行上一个可用版本。", "Running the previous working version.";
    OtaCheckFailed => "无法检查更新", "Couldn't check for updates";
    OtaInstallFailed => "无法安装更新", "Couldn't install the update";
    OtaRetry => "请检查网络和存储空间，然后重试。", "Check your connection and free space, then try again.";

    Wifi => "Wi-Fi", "Wi-Fi";
    WifiOffBody => "打开 Wi-Fi 后可以搜索和连接网络。", "Turn on Wi-Fi to find and join networks.";
    WifiStarting => "正在打开 Wi-Fi…", "Turning on Wi-Fi…";
    WifiCurrent => "当前网络", "Current Network";
    WifiNotConnected => "未连接", "Not connected";
    WifiAvailable => "可用网络", "Available Networks";
    WifiScanning => "正在搜索网络…", "Searching for networks…";
    WifiScan => "重新搜索", "Search Again";
    WifiNone => "没有找到网络", "No networks found";
    WifiConnecting => "正在连接…", "Connecting…";
    WifiConnected => "已连接", "Connected";
    WifiSaved => "已保存", "Saved";
    WifiConnectedTo => "已连接到“{}”", "Connected to \"{}\"";
    WifiConnectFailed => "无法连接到“{}”：{}", "Couldn't connect to \"{}\": {}";
    WifiDisconnect => "断开连接", "Disconnect";
    WifiForget => "忘记此网络", "Forget Network";
    WifiPassphrase => "输入“{}”的密码", "Password for \"{}\"";
    WifiNoHardware => "未检测到无线网卡", "No Wi-Fi adapter detected";
    WifiNoHardwareBody => "插入受支持的 USB 无线网卡后会自动识别。", "Plug in a supported USB Wi-Fi adapter and it will be detected.";

    CatBluetooth => "蓝牙", "Bluetooth";
    CatUsb => "USB 外设", "USB Devices";
    UsbNoDevices => "没有检测到 USB 外设", "No USB devices detected";
    UsbNoDevicesBody => "把外设插到 OTG 口。R36S V30 和 R36MAX2 需先关掉 Wi-Fi 释放 OTG 总线。", "Plug a peripheral into the OTG port. On R36S V30 and R36MAX2, turn Wi-Fi off first to free the OTG bus.";
    UsbCount => "{} 个设备", "{} devices";
    UsbId => "设备 ID", "Device ID";
    UsbDriver => "驱动", "Driver";
    UsbNoDriver => "未绑定驱动", "No driver";
    UsbInterfaces => "接口", "Interfaces";
    UsbRoute => "USB 路由", "USB Route";
    UsbVbus => "OTG 供电", "OTG VBUS";
    BtNoAdapter => "没有插蓝牙适配器", "No Bluetooth adapter detected";
    BtNoAdapterBody => "把 USB 蓝牙适配器插到 OTG 口。连音箱要用支持经典蓝牙的适配器，比如 Realtek 双模适配器或 ESP32-S31。", "Plug a USB Bluetooth adapter into the OTG port. Speakers need a dual-mode adapter such as a Realtek dongle or ESP32-S31.";
    BtLeOnly => "这个适配器只支持低功耗蓝牙", "This adapter supports Bluetooth LE only";
    BtLeOnlyBody => "能连手柄和键盘，连不了音箱。", "Works with gamepads and keyboards, not speakers.";
    BtMax2LeOnly => "板载蓝牙只支持低功耗", "Onboard Bluetooth is LE-only";
    BtMax2LeOnlyBody => "能连手柄和键盘，连不了音箱。连音箱要先关掉 Wi-Fi，再在 OTG 口插双模适配器。", "Works with gamepads and keyboards, not speakers. To use a speaker, turn off Wi-Fi and plug a dual-mode adapter into OTG.";
    BtNeedsReflash => "这张卡的系统还不支持蓝牙音箱", "This card's system doesn't support Bluetooth speakers yet";
    BtNeedsReflashBody => "用 Gizlet 桌面应用写卡更新（保留数据）后就能用。手柄和键盘现在就能连。", "Reflash with the Gizlet desktop app (keeping data) to enable speakers. Gamepads and keyboards already work.";
    BtMyDevices => "我的设备", "My Devices";
    BtNearby => "附近设备", "Nearby Devices";
    BtAdapter => "适配器", "Adapter";
    BtOnboard => "板载", "Onboard";
    BtDualMode => "经典蓝牙 + 低功耗", "Classic + LE";
    BtLeMode => "仅低功耗", "LE only";
    BtScan => "搜索附近设备", "Search Nearby Devices";
    BtScanAgain => "重新搜索", "Search Again";
    BtScanning => "正在搜索附近设备…", "Searching for nearby devices…";
    BtNoneNearby => "附近没有找到新设备", "No new devices found nearby";
    BtConnectedAudio => "已连接 · 声音输出", "Connected · Audio output";
    BtPairedReflash => "已配对 · 需要写卡更新", "Paired · Reflash needed";
    BtConnect => "连接", "Connect";
    BtPair => "配对", "Pair";
    BtForget => "忘记这个设备", "Forget Device";
    BtKindSpeaker => "音箱", "Speaker";
    BtKindRemote => "电视遥控器", "TV Remote";
    BtKindGamepad => "手柄", "Gamepad";
    BtKindKeyboard => "键盘", "Keyboard";
    BtKindMouse => "鼠标", "Mouse";
    BtKindUnknown => "未知设备", "Unknown device";
    BtMicOnline => "无线麦", "Mic";
    BtPairRemote => "+ 配对蓝牙电视遥控器", "+ Pair Bluetooth TV Remote";
    BtConfigureRemote => "配置遥控器按键 / 语音", "Configure Remote & Voice";
    BtGuidedTitle => "配对蓝牙电视遥控器", "Pair Bluetooth TV Remote";
    BtGuidedHint => "请同时按住遥控器「主页 + 返回」键约 5 秒，直到指示灯快闪。", "Hold Home + Back on the remote for 5 seconds until its LED blinks.";
    BtGuidedScanning => "正在搜索可配对遥控器（最多 30 秒）…", "Searching for remotes (up to 30s)…";
    BtGuidedNone => "暂未发现新遥控器，请保持配对模式", "No remote detected yet — keep it in pairing mode";
    BtGuidedScanAgain => "重新搜索", "Scan Again";
    BtPasskeyTitle => "请在蓝牙键盘上输入配对码", "Enter Passkey on Keyboard";
    BtPasskeyBody => "在 {} 上依次输入下方 6 位数字并按回车键确认", "Type these 6 digits on {} and press Enter";
    BtPasskeyWaiting => "等待在键盘上键入…", "Waiting for keyboard entry…";
    BtRemoteTitle => "遥控器与语音配置", "Remote & Voice Settings";
    BtRemoteEnable => "作为电视遥控器桥接游戏手柄", "Use as Virtual Gamepad Remote";
    BtRemotePreset => "按键预设", "Button Preset";
    BtRemotePresetStandard => "标准遥控器", "Standard Remote";
    BtRemotePresetLive => "直播 / 频道模式", "Live / Channel";
    BtRemotePresetCustom => "自定义映射", "Custom";
    BtRemotePowerAction => "电源键动作", "Power Button Action";
    BtRemotePowerScreen => "开关屏幕（保持蓝牙在线）", "Toggle Screen (Keep BT Awake)";
    BtRemotePowerIgnore => "忽略", "Ignore";
    BtRemotePowerSleep => "整机休眠", "Sleep Handheld";
    BtRemoteVoiceMode => "语音键模式", "Voice Button Mode";
    BtRemoteVoiceDictate => "ATVV 无线麦 + AI 听写", "ATVV Mic + AI Dictation";
    BtRemoteVoiceMicOnly => "仅无线麦克风", "ATVV Mic Only";
    BtRemoteVoiceKeyOnly => "仅发送普通按键", "Key Press Only";
    BtRemoteKeysSection => "逐键学习（按 A 开始捕获）", "Key Mapping (Press A to Learn)";
    BtRemoteResetOverrides => "恢复默认预设（清除全部学习绑定）", "Reset to Preset (Clear Overrides)";
    BtRemoteResetDone => "已恢复默认按键映射", "Remote mappings reset";
    BtRemotePresetTag => "预设", "Preset";
    BtLearnTitle => "按键学习 · 绑定到「{}」", "Learn Key · Bind to \"{}\"";
    BtLearnBody => "请直接按下遥控器上的实体按键，实时捕获 evdev 键码与扫描码。", "Press any button on the remote to capture its raw evdev key and HID scan code.";
    BtLearnWaiting => "等待按下遥控器按键…", "Waiting for remote key press…";
    BtLearnSave => "确认保存", "Save Binding";
    BtLearnClear => "清除绑定", "Clear Binding";
    BtLearnSaved => "已绑定 {} → {}", "Bound {} to {}";
    BtLearnCleared => "已清除自定义绑定", "Cleared custom binding";
    BtSlotDpadUp => "方向上 (D-Pad ↑)", "D-Pad Up";
    BtSlotDpadDown => "方向下 (D-Pad ↓)", "D-Pad Down";
    BtSlotDpadLeft => "方向左 (D-Pad ←)", "D-Pad Left";
    BtSlotDpadRight => "方向右 (D-Pad →)", "D-Pad Right";
    BtSlotA => "A 键（确认 / OK）", "Button A (Confirm / OK)";
    BtSlotB => "B 键（返回 / Back）", "Button B (Back)";
    BtSlotX => "X 键", "Button X";
    BtSlotY => "Y 键", "Button Y";
    BtSlotStart => "Start（菜单）", "Start (Menu)";
    BtSlotSelect => "Select", "Select";
    BtSlotHome => "主页（BTN_MODE 回桌面）", "Home (Return to Launcher)";
    BtSlotL1 => "L1 肩键", "L1 Shoulder";
    BtSlotR1 => "R1 肩键", "R1 Shoulder";
    SoundMicInput => "麦克风", "Microphone";
    KbVoiceHold => "按住遥控器语音键可语音输入", "Hold remote Voice key to dictate";
    KbVoiceRecording => "正在聆听，松开转写…", "Listening, release to transcribe…";
    KbVoiceTranscribing => "正在转写语音…", "Transcribing speech…";
    AudioOutput => "声音输出", "Audio Output";
    AudioOutputHeadphones => "3.5mm 耳机", "3.5mm Headphones";
    AudioOutputSpeaker => "机身扬声器", "Built-in Speaker";

    Ssh => "SSH 远程登录", "SSH Remote Login";
    SshRunning => "正在运行", "Running";
    SshStopped => "未运行", "Not running";
    SshLogin => "登录地址", "Log In With";
    SshNeedsNetwork => "连接网络后显示", "Shown once connected";
    SshKeys => "公钥", "Public Keys";
    SshKeyCount => "{} 个", "{}";
    SshNoKeys => "没有公钥，无法登录", "None, logins are refused";
    SshPassword => "密码", "Password";
    SshPasswordUnset => "未设置，按 A 设置", "Not set, press A to set";
    SshPasswordTitle => "SSH 密码（用户 root）", "SSH password (user root)";
    SshPasswordSaved => "SSH 密码已更新", "SSH password updated";

    MissingService => "缺少系统组件 {}", "The {} system component is missing";
    MissingServiceBody => "这台设备的系统没有提供它，相关功能暂不可用。", "This device's system doesn't provide it, so this feature is unavailable.";
    ManagedBySystem => "由系统管理", "Managed by the system";
    ManagedBySystemBody => "在这台电脑上，请在系统设置中调整。", "On this computer, change it in the system settings.";
    DeviceError => "设备出错：{}", "Device error: {}";

    Brightness => "屏幕亮度", "Brightness";
    NoBacklight => "未检测到可调节的背光", "No adjustable backlight detected";
    ThemeLabel => "主题", "Theme";
    ThemeDark => "深色", "Dark";
    ThemeLight => "浅色", "Light";
    DisplayTestOpen => "屏幕测试", "Screen Test";
    DisplayTestPatRed => "纯红", "Pure Red";
    DisplayTestPatGreen => "纯绿", "Pure Green";
    DisplayTestPatBlue => "纯蓝", "Pure Blue";
    DisplayTestPatWhite => "纯白", "Pure White";
    DisplayTestPatBlack => "纯黑", "Pure Black";
    DisplayTestPatDarkGray => "暗灰 (15%)", "Dark Gray (15%)";
    DisplayTestPatMidGray => "中灰 (50%)", "Mid Gray (50%)";
    DisplayTestPatGray16 => "16 级灰阶", "16-Level Grayscale";
    DisplayTestPatColorBars => "彩条", "Color Bars";
    DisplayTestPatGrid => "1px 像素网格", "1px Pixel Grid";
    DisplayTestHudBrightness => "亮度", "Brightness";
    DisplayTestHintPattern => "A/左右 切换", "A/L-R Pattern";
    DisplayTestHintBrightness => "L/R 亮度", "L/R Brightness";
    DisplayTestHintHud => "X 隐藏信息", "X Hide HUD";
    DisplayTestHintBack => "B 返回", "B Back";
    SleepAfter => "用电池时自动睡眠", "Sleep on Battery";
    SleepAfterCharging => "充电时自动睡眠", "Sleep While Charging";
    Never => "永不", "Never";
    Minutes => "{} 分钟", "{} min";
    Volume => "音量", "Volume";
    UiSounds => "界面音效", "Interface Sounds";
    NoAudio => "未检测到音频设备", "No audio device detected";
    NoAudioBody => "这台设备的系统还没有声卡驱动。", "This device's system has no sound driver yet.";

    BatteryLevel => "电量", "Charge";
    BatteryState => "状态", "Status";
    Charging => "正在充电", "Charging";
    Discharging => "使用电池", "On battery";
    Full => "已充满", "Fully charged";
    Plugged => "已接电源，未充电", "Plugged in, not charging";
    PowerDraw => "功耗", "Power Draw";
    ChargePower => "充电功率", "Charging Power";
    TimeLeft => "预计可用", "Time Left";
    HoursMinutes => "{} 小时 {} 分钟", "{} h {} min";
    Performance => "性能", "Performance";
    CpuClock => "处理器", "CPU";
    GpuClock => "图形处理器", "GPU";
    CpuBusy => "{} MHz · 占用 {}%", "{} MHz · {}% busy";
    NoBattery => "未检测到电池", "No battery detected";
    NoBatteryBody => "这台设备的系统还没有电池驱动，暂时无法显示电量。", "This device's system has no battery driver yet, so the charge can't be shown.";
    BatteryPercent => "在状态栏显示电量百分比", "Show Percentage in the Status Bar";

    ButtonTestOpen => "打开按键测试", "Open Button Test";
    SwapAb => "交换 A/B 键", "Swap A/B";
    SwapAbBody => "用下方按键确认，右侧按键返回", "Confirm with the bottom button, go back with the right one";
    Gamepads => "已连接的控制器", "Connected Controllers";
    NoGamepads => "未检测到手柄，可使用键盘", "No gamepad detected. The keyboard works too";

    LangAuto => "跟随系统", "System Default";

    Clock24 => "24 小时制", "24-Hour Clock";
    TimeNow => "当前时间", "Current Time";
    NetworkTime => "网络对时", "Network Time";
    TimeSynced => "已同步", "Synchronized";
    TimeNotSynced => "未同步，联网后自动校准", "Not yet, sets itself once online";
    TimeZone => "时区", "Time Zone";
    TimeZoneAuto => "自动（按 IP 地区）", "Automatic (IP Region)";
    TimeZoneCurrent => "当前时区", "Current Time Zone";
    TimeZoneLookup => "IP 地区时区", "IP Region Time Zone";
    TimeZoneApplyFailed => "无法应用自动时区", "Could not apply the automatic time zone";
    About => "关于本机", "About";
    Version => "Launcher 版本", "Launcher Version";
    DevelopmentBuild => "开发构建", "Development build";
    Device => "设备", "Device";
    OperatingSystem => "操作系统", "Operating System";
    Kernel => "内核", "Kernel";
    Arch => "架构", "Architecture";
    Memory => "内存", "Memory";
    Cpus => "处理器核心", "CPU Cores";
    Hostname => "主机名", "Hostname";
    HostnameTitle => "主机名（字母、数字和连字符，留空恢复默认）", "Hostname (letters, digits and hyphens; empty for the default)";
    HostnameInvalid => "主机名最多 63 个字母、数字或连字符，不能以连字符开头或结尾", "Use up to 63 letters, digits and hyphens, not starting or ending with a hyphen";
    HostnameSaved => "主机名已改为 {}", "Hostname changed to {}";
    HostnameDefault => "已恢复默认主机名", "Hostname reset to the default";
    LocalAddress => "局域网地址", "Local Address";
    Storage => "存储空间", "Storage";
    StorageTf1 => "TF1 数据分区", "TF1 Data Partition";
    StorageUsed => "已用 / 总容量", "Used / Total";
    StorageAvailable => "可用空间", "Available";
    StorageRuntimes => "运行时", "Runtimes";
    StorageRuntimesNone => "无", "None";
    StorageShared => "所有用户共享的内容", "Content shared by all profiles";
    SharedClear => "清空", "Clear";
    SharedConfirm => "停止此应用的共享下载，清空所有用户的公共内容？个人存档会保留。", "Stop shared downloads and clear this app’s content for all profiles? Personal saves stay.";
    StorageUnavailable => "无法读取容量", "Capacity unavailable";
    Simulated => "模拟设备", "Simulated Devices";
    SimulatedOn => "已开启（GIZLET_FAKE_DEVICES）", "On (GIZLET_FAKE_DEVICES)";
    Unknown => "未知", "Unknown";

    KbDone => "完成", "Done";
    KbSelectOrHold => "选择 · 长按 {} 秒完成", "Select · Hold {}s to finish";
    KbSpace => "空格", "Space";
    KbShow => "显示", "Show";
    KbHide => "隐藏", "Hide";

    TestTitle => "按键测试", "Button Test";
    TestHint => "按下任意按键或推动摇杆查看反馈", "Press any button or move a stick to see it light up";
    TestExit => "按住 {} 退出", "Hold {} to exit";
    TestNoPad => "未检测到手柄 · 键盘按键同样会显示", "No gamepad · keyboard keys are shown too";
    LeftStick => "左摇杆", "Left Stick";
    RightStick => "右摇杆", "Right Stick";
    VolumeKeys => "音量键", "Volume Keys";

    Failed => "操作失败：{}", "Failed: {}";

    ServicesReading => "正在读取服务", "Reading services";
    ServicesUnavailable => "无法读取服务", "Can't read services";
    NoServices => "还没有安装服务", "No services installed yet";
    NoServicesBody => "用 gizlet install 安装的后台服务会出现在这里。", "Services you install with gizlet install appear here.";
    ServiceRunning => "运行", "Running";
    ServiceAtBoot => "开机启动", "Start at boot";
    ServiceSettings => "打开设置", "Open settings";
    ServiceNeedsUpdate => "需要更新", "Needs an update";
    ServiceNeedsUpdateBody => "这个版本没有设置程序，与当前质子 OS 不兼容。请在商店里更新它。", "This version has no settings program, so it does not work with this Gizlet OS. Update it from the Store.";

    NeedsUpdate => "需要更新", "Needs update";
    NeedsUpdateOne => "{} 需要更新", "{} needs an update";
    NeedsUpdateMany => "{} 个程序需要更新：{}", "{} need an update: {}";
    NeedsUpdateLater => "稍后", "Later";
    NeedsUpdateBody => "这个版本需要 root 权限，而质子 OS 已不再以 root 运行应用和服务。请更新到 {} 或更高版本。", "This version needs root, which apps and services no longer get on Gizlet OS. Update to {} or later.";
    NeedsUpdateNoneYet => "{} 还没有新版本，请稍后再试", "{} has no new version yet; try again later";

    ConfirmInstallTitle => "{} 请求安装「{}」{} · {}", "{} wants to install {} {} · {}";
    ConfirmInstallPrompt => "依次按 {}，再按 A 安装 · B 取消", "Press {}, then A to install · B to cancel";
    ConfirmInstallWrong => "按键顺序不对，没有安装。{} 在重启前不能再请求安装。", "Wrong sequence: nothing was installed. {} cannot ask to install again until the handheld restarts.";
    ConfirmInstallQueued => "正在安装 {}", "Installing {}";
    ConfirmInstallService => "{} 是服务，应用只能请求安装应用", "{} is a service; apps can only ask for apps";
    ServiceStarting => "正在启动", "Starting";
    ServiceStopping => "正在停止", "Stopping";
    ServiceStopped => "已停止", "Stopped";
    ServiceRestarting => "正在重启（{}）", "Restarting ({})";
    ServiceFailed => "出错（{}）", "Failed ({})";

    StorePage => "商店页面", "Store page";
    PackageAbout => "关于", "About";
    PackageKind => "类型", "Type";
    PackageSource => "来源", "Source";
    PackageFromFile => "从文件安装", "Installed from a file";
    PackageId => "ID", "ID";

    UpdateChannel => "更新通道", "Update channel";
    ChannelStable => "稳定版", "Stable";
    ChannelDev => "开发版", "Dev";
    ChannelStableVersion => "稳定版 {}", "Stable {}";
    ChannelDevVersion => "开发版 {}", "Dev {}";
    ChannelNoStable => "还没有稳定版", "No stable release yet";
    ChannelDevOnly => "只有开发版", "Dev only";
    ChannelNowStable => "{} 已切换到稳定版", "{} now follows stable releases";
    ChannelNowDev => "{} 已切换到开发版", "{} now follows dev releases";
    ChannelLatest => "已是最新", "Up to date";
    ChannelKeepsDev => "还没有稳定版，保留已装的开发版", "No stable release yet: the dev version stays";
    StoreInstallDev => "安装开发版", "Install Dev";
    StoreBackToStable => "切回稳定版", "Back to Stable";
    StoreBackToStableTo => "切回稳定版 {}", "Back to Stable {}";
    SystemChannel => "系统更新通道", "System update channel";
    SystemChannelRestart => "重启后使用已安装的稳定版", "Restart to use the installed stable release";

    InboxBannerApplying => "正在完成电脑上的更改 {} / {}", "Finishing changes from your computer {} / {}";
    InboxBannerDone => "电脑上的更改都已完成 · 记录在 设置 → 商店", "Changes from your computer are done · see Settings → Store";
    InboxBannerSome => "完成 {} 项，{} 项没完成 · 详见 设置 → 商店", "{} done, {} not done · see Settings → Store";
    InboxBannerUnstarred => "完成 {} 项，{} 项没能标星 · 详见 设置 → 商店", "{} done, {} not starred · see Settings → Store";
    InboxSection => "电脑上的更改", "Changes from Your Computer";
    InboxApplying => "正在完成 {} / {}", "Finishing {} of {}";
    InboxSummaryDone => "已完成 {} 项更改", "Changes made: {}";
    InboxSummarySome => "完成 {} 项，{} 项没完成", "Done: {} · Not done: {}";
    InboxSummaryUnstarred => "完成 {} 项，{} 项没能标星", "Done: {} · Not starred: {}";
    InboxFrom => "来自 {}", "From {}";
    InboxNeedsUpdate => "需要更新系统", "System update needed";
    InboxNeedsUpdateBody => "电脑写入的更改需要更新版本的质子 OS 才能完成。", "The changes from your computer need a newer Gizlet OS.";
    InboxInstall => "安装 {}", "Install {}";
    InboxUninstall => "卸载 {}", "Uninstall {}";
    InboxSystem => "系统更新 {}", "System update {}";
    InboxStatusDone => "已完成", "Done";
    InboxStatusNotStarred => "已安装，没能标星", "Installed, not starred";
    InboxStatusRestart => "重启后生效", "After a restart";
    InboxStatusCurrent => "已是最新", "Up to date";
    InboxStatusDeferred => "下次开机再做", "At the next start";
    InboxStatusWaiting => "等待中", "Waiting";
    InboxCodeChecksum => "文件不完整", "Damaged file";
    InboxCodeTarget => "这台掌机装不了", "Not for this handheld";
    InboxCodeTier => "需要 full 档的设备", "Needs a full-tier device";
    InboxCodeId => "包里不是这个应用", "Wrong package";
    InboxCodeOrigin => "已从别的来源安装", "Installed from elsewhere";
    InboxCodeSignature => "签名无效", "Invalid signature";
    InboxCodeSpace => "空间不够", "Not enough space";
    InboxCodeRunning => "正在使用", "In use";
    InboxCodeInvalid => "无法执行", "Not possible";
    InboxCodeMissing => "文件缺失", "File missing";
    InboxCodeFailed => "失败", "Failed";

    CastSection => "投屏", "Screen Cast";
    CastScanning => "正在扫描附近屏幕…", "Looking for screens…";
    CastScan => "重新扫描", "Scan Again";
    CastEmpty => "附近没有找到可投屏的大屏", "No AirPlay screens found nearby";
    CastEmptyBody => "请确认大屏与掌机连接在同一 Wi-Fi，按 X 重新扫描。", "Make sure the TV and handheld are on the same Wi-Fi, then press X to scan again.";
    CastDirect => "免密码直连", "Direct connect";
    CastPinNeeded => "需要 4 位验证码", "4-digit PIN";
    CastConnecting => "正在连接 {}", "Connecting to {}";
    CastConnectingShort => "连接中…", "Connecting…";
    CastCasting => "投屏中", "Casting";
    CastReconnecting => "重连中…", "Reconnecting…";
    CastConnected => "已投屏到 {}", "Casting to {}";
    CastDisconnected => "已断开投屏", "Stopped casting";
    CastDisconnect => "断开投屏", "Stop Casting";
    CastCancelConnect => "取消连接", "Cancel";
    CastQuality => "画质档位", "Quality";
    CastQualitySmooth => "流畅 (512×384)", "Smooth (512×384)";
    CastQualityStandard => "标准 (640×480)", "Standard (640×480)";
    CastAudioMode => "声音输出", "Audio Output";
    CastAudioTvOnly => "仅大屏", "TV Only";
    CastAudioBoth => "掌机 + 大屏", "Handheld + TV";
    CastVideoOnly => "仅画面", "Video only";
    CastVideoOnlyHint => "更新系统卡镜像后支持声音同步", "Update card image for audio";
    CastPinTitle => "输入屏幕上的验证码", "Enter the Code on Screen";
    CastPinBody => "请在 {} 上查看 4 位数字", "Enter the 4-digit code shown on {}";
    CastPinSubmitting => "正在验证…", "Verifying…";
    CastPinWrong => "验证码不正确，请重新输入", "Wrong code, try again";
    CastPinDigitHint => "调数字", "Digit";
    CastPinMoveHint => "切换位", "Move";

    ButtonTestRumble => "震动马达", "Rumble";
    ButtonTestLed => "手柄灯效", "Gamepad RGB";
    ButtonTestSupportedCount => "支持 · {} 个", "Supported · {}";
    ButtonTestUnsupported => "不支持", "Unsupported";
    ButtonTestModeShort => "短震", "Short";
    ButtonTestModePulse => "脉冲", "Pulse";
    ButtonTestModeDual => "强+弱", "Strong+Weak";
    ButtonTestOff => "关", "Off";
    ButtonTestLedRed => "红", "Red";
    ButtonTestLedGreen => "绿", "Green";
    ButtonTestLedBlue => "蓝", "Blue";
    ButtonTestLedYellow => "黄", "Yellow";
    ButtonTestLedCyan => "青", "Cyan";
    ButtonTestLedMagenta => "紫", "Magenta";
    ButtonTestLedWhite => "白", "White";
    ButtonTestLedZones => "逐区", "Zones";
    ButtonTestLedMarquee => "跑马灯", "Marquee";
    ButtonTestRumbleHint => "A 测试 · Y 模式 · L2/R2 扳机", "A Test · Y Mode · L2/R2 Triggers";
    ButtonTestLedHint => "X 切换灯效", "X Cycle LED";
    ButtonTestZoneLeft => "左", "L";
    ButtonTestZoneRight => "右", "R";
    ButtonTestZoneCenter => "中", "C";
    ButtonTestZoneAll => "全", "All";
    ButtonTestReadOnly => "只读", "RO";

    AudioTestOpen => "音频诊断", "Audio Diagnostics";
    AudioTestTitle => "音频与 RK817 诊断", "Audio & RK817 Diagnostics";
    AudioTestPlay => "播放测试音", "Play Test Tone";
    AudioTestStop => "停止播放", "Stop Playback";
    AudioTestRoute => "音频通路", "Output Route";
    AudioTestIntSpk => "内置功放 (Max2)", "Internal Speakers";
    AudioTestPlaybackMux => "Playback Mux", "Playback Mux";
    AudioTestGpioOverride => "GPIO3_PA7 覆盖", "GPIO3_PA7 Override";
    AudioTestGpioDefault => "默认", "Default";
    AudioTestGpioForceLo => "强制低 (LO)", "Force LO";
    AudioTestGpioForceHi => "强制高 (HI)", "Force HI";
    AudioTestMaster => "Master 音量", "Master";
    AudioTestPattern => "测试波形", "Test Pattern";
    AudioTestSampleRate => "采样率", "Sample Rate";
    AudioTestAlsaDevice => "ALSA 设备", "ALSA Device";
    AudioTestPrewarm => "静音预热", "Pre-warm Silence";
    AudioTestPmdown => "pmdown_time", "pmdown_time";
    AudioTestJackService => "插拔监听服务", "Audio Jack Service";
    AudioTestRegmapToggle => "RK817 寄存器 (0x12..0x4f)", "RK817 Regmap (0x12..0x4f)";
    AudioTestRunning => "运行中", "Running";
    AudioTestPaused => "已暂停", "Paused";
    AudioTestOn => "开 (ON)", "ON";
    AudioTestOff => "关 (OFF)", "OFF";
    AudioTestPat1k => "1 kHz", "1 kHz";
    AudioTestPat440 => "440 Hz", "440 Hz";
    AudioTestPatDoReMi => "Do-Re-Mi", "Do-Re-Mi";
    AudioTestPatConfirm => "Confirm 提示音", "Confirm";
    AudioTestPatCutClicks => "5x Cut Clicks", "5x Cut Clicks";
    AudioTestPatMax2Pop => "Max2 POP Repro", "Max2 POP Repro";
    AudioTestPatSilence5s => "5s Pure Silence", "5s Pure Silence";
    AudioTestPatLeft => "左声道 (Left)", "Left";
    AudioTestPatRight => "右声道 (Right)", "Right";
    AudioTestPatContinuous => "连续长音 (Continuous)", "Continuous";
    AudioTestJackInserted => "已插入", "Inserted";
    AudioTestJackRemoved => "已拔出", "Removed";
    AudioTestTransitions => "插拔计数", "Transitions";
    AudioTestSnapshotSaved => "已保存快照到 {}", "Snapshot saved: {}";
    AudioTestResetDone => "已恢复硬件基线参数", "Restored baseline hardware params";
    AudioTestHintSnapshot => "写入快照", "Snapshot";
    AudioTestHintReset => "恢复基线", "Reset";
    AudioTestHintStop => "停止", "Stop";
    AudioTestHintPlay => "播放/切换", "Play / Toggle";
    AudioTestRegPage => "寄存器页", "Regs Page";
    AudioTestViewCompact => "分页查看", "Paged";
    AudioTestViewExpanded => "展开全部", "Expanded";

    HardwareDiagnosticsOpen => "硬件诊断", "Hardware Diagnostics";
    HardwareDiagnosticsTitle => "硬件诊断", "Hardware Diagnostics";
    DiagSectionBoard => "硬件状态概览", "Hardware Telemetry";
    DiagSectionQuick => "专项诊断工具", "Diagnostic Tools";
    DiagSectionLeds => "系统指示灯 (/sys/class/leds)", "System LEDs (/sys/class/leds)";
    DiagJumpGamepad => "手柄 / 震动 / 手柄灯测试", "Gamepad / Rumble / LED Test";
    DiagJumpAudio => "音频 / RK817 / POP 诊断", "Audio / RK817 / POP Diagnostics";
    DiagJumpDisplay => "屏幕坏点与 1px 网格测试", "Display Pixel & Grid Test";
    DiagJumpUsb => "USB 外设与 VBUS 路由", "USB Devices & VBUS Route";
    DiagNoLeds => "未检测到 /sys/class/leds 节点", "No /sys/class/leds devices found";
    DiagLedsTestAll => "全部点亮/熄灭", "Test All LEDs";
    DiagLedsRestore => "恢复 LED", "Restore LEDs";
    DiagLedsRestored => "已恢复所有 LED 原始触发器与亮度", "Restored original LED triggers and brightness";
    DiagToggleLed => "打开/切换", "Open / Toggle";
    DiagThermal => "温度", "Thermal";
    DiagBatteryDetail => "电池", "Battery";
    DiagDtCompat => "兼容节点", "DT Compatible";
}

impl T {
    /// The string with each `{}` replaced by the next argument.
    pub fn fmt(self, lang: Language, args: &[&str]) -> String {
        let mut out = String::new();
        let mut args = args.iter();
        let mut parts = self.get(lang).split("{}").peekable();
        while let Some(part) = parts.next() {
            out.push_str(part);
            if parts.peek().is_some() {
                out.push_str(args.next().copied().unwrap_or(""));
            }
        }
        out
    }
}

/// What the Store's confirmation says of the capabilities a service declares:
/// nothing when gizlet.io does not say, else each, or that it needs none.
pub fn capabilities_text(lang: Language, capabilities: Option<&[String]>) -> String {
    let Some(capabilities) = capabilities else { return String::new() };
    if capabilities.is_empty() {
        return T::StoreServiceNoCapabilities.get(lang).into();
    }
    let named: Vec<&str> = capabilities
        .iter()
        .map(|c| match c.as_str() {
            "CAP_NET_ADMIN" => T::CapNetAdmin.get(lang),
            "CAP_NET_BIND_SERVICE" => T::CapNetBindService.get(lang),
            "CAP_NET_RAW" => T::CapNetRaw.get(lang),
            other => other,
        })
        .collect();
    let joined = named.join(if lang == Language::ZhCn { "、" } else { ", " });
    T::StoreServiceCapabilities.fmt(lang, &[&joined])
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 || v >= 100.0 {
        format!("{:.0} {}", v, UNITS[unit])
    } else {
        format!("{:.1} {}", v, UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_sizes() {
        assert_eq!(T::WifiPassphrase.fmt(Language::En, &["Home"]), "Password for \"Home\"");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(300 << 20), "300 MB");
    }
}
