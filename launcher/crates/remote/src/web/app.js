/* Gizlet Remote Connection: the browser side of `gizlet remote serve`.
   Plain JavaScript for iOS Safari 14+ and Chrome 80+; no dependencies, no build step. */
(() => {
'use strict';

const KB = 1024, MB = KB * KB, CHUNK = 8 * MB, PARALLEL = 2, LOG_KEEP = 5000, LOG_SHOW = 2000;
const NAVLANG = navigator.language || 'en';
const ZH = /^zh/i.test(NAVLANG);
const LOC = ZH || /^en/i.test(NAVLANG) ? NAVLANG : 'en-US';
const pl = (n, w) => n + ' ' + (n === 1 ? w : w + 's');
const rid = () => Array.from(crypto.getRandomValues(new Uint8Array(6)), b => (b < 16 ? '0' : '') + b.toString(16)).join('');
/* Which uploads are this page's; each upload also has a token, so asking again after a lost answer finds it. */
const CLIENT = rid();

/* ---------- every string on the page ---------- */
const STR = {
  zh: {
    title: '远程连接', tabFiles: '文件', tabShots: '截图', tabApps: '程序', tabSystem: '系统', tabLogs: '日志',
    home: '主文件夹', screenshots: '系统截图', tf1: 'TF1 卡', tf2: 'TF2 卡', profile: '当前 profile', device: '设备数据', root: '根目录',
    shCapture: '立即截屏', shZipAll: '打包下载全部', shRefresh: '刷新', shAll: '全部', shSys: '系统截屏', shApp: '应用截图',
    shEmpty: '还没有截图。在游戏里双击 FN 即可快速截屏。', shCaptured: '已截取当前画面', shMeta: '{n} 张截图 · 共 {size}',
    shCapErr: '截屏失败：{msg}',
    tf1Note: 'ROM 放 roms/，应用在 apps/', tf2Note: '放 ROM（如 roms/）', profileNote: '各 app 的存档在 apps/ 里',
    gTf1Root: '**放游戏 ROM：**放到 `roms/<平台名>/`（如 `gba`、`nes`、`sfc`、`psp`，或避开 `apps/`、`shared/` 的任意目录），传完回掌机「我的 ROM」扫盘。**装 .gzl 程序：**建议切到「程序」页直接安装，或放进 `apps/` 开机自动解压。',
    gTf2Root: '**TF2 卡任意目录都会被扫描：**建议把复古游戏 ROM 放到 `roms/<平台名>/`（如 `gba`、`nes`、`sfc`、`psp`）或任意文件夹，传完回掌机「我的 ROM」扫盘即可游玩。',
    gRomsDir: '按平台建子目录更易自动识别，例如 `gba`、`nes`、`sfc`、`md`、`psx`、`psp`、`nds`、`arcade`（也可直接放 ROM）；传完回掌机打开「我的 ROM」执行扫描。',
    gTf1Apps: '**注意：**这里存放已安装程序与待解压的 `.gzl` 包，**不会被「我的 ROM」扫描**。游戏 ROM 请放回上一级 `roms/`；安装 `.gzl` 推荐用「程序」页。',
    gTf1Shared: '各应用共享数据目录（`shared/launcher/` 可放自定义启动器音乐与音效），**不会被「我的 ROM」扫描**。游戏 ROM 请放回上一级 `roms/`。',
    gOpenRoms: '打开 roms/', gCreateRoms: '新建并进入 roms/', gGoApps: '去「程序」页装 .gzl', gGoAppsShort: '去「程序」页', gBackTf1: '返回 TF1 根目录',
    sideHint: '远程连接以 root 运行，整个文件系统都能看到；只读的地方写不进去。在掌机的 设置 → 远程连接 里关掉后，这里就连不上了。',
    newFolder: '新建文件夹', uploadFolder: '上传文件夹', upload: '上传', up: '上一级', goTo: '输入路径', showHidden: '显示隐藏文件', selectAll: '全选',
    count: v => (v.d || v.f ? v.d + ' 个文件夹，' + v.f + ' 个文件' : '') + (v.h ? (v.d || v.f ? '，另有 ' : '') + v.h + ' 个隐藏项' : ''),
    space: '{fs} · 剩余 {free}，共 {total}', readonly: '只读', items: '{n} 项', empty: '这个文件夹是空的', emptyDrop: '点「上传」，或者把文件、文件夹拖进来。', emptyTap: '点「上传」把文件传到这里。',
    onlyHidden: '这里只有隐藏文件，勾选「显示隐藏文件」可以看到。', today: '今天', yesterday: '昨天', special: '特殊文件',
    open: '在浏览器里打开', download: '下载', rename: '重命名', delete: '删除', cancel: '取消', more: '更多操作', select: '选择 {name}', newName: '新名字',
    selected: '已选 {n} 项', clearSel: '取消选择',
    install: '安装', installing: '安装中…', installed: '已安装', setRuntime: '设为 Runtime', updateLauncher: '更新 Launcher', working: '处理中…', doneShort: '完成', failedShort: '失败',
    insDone: v => '已' + (v.updated ? '更新' : '安装') + ' ' + v.name + (v.version ? ' ' + v.version : ''),
    created: '已新建 {name}', renamed: '已改名为 {name}', deleted: '已删除 {n} 项',
    delOne: '删除「{name}」？', delMany: '删除 {n} 项？', delBody: '会直接从掌机上删除，不进回收站，不能撤销。文件夹连同里面的东西一起删。',
    nameBad: '名字里不能有 /，也不能是 . 或 ..', pathBad: '路径要从 / 开始',
    dupTitle: '已经有「{name}」', dupBody: '「{dest}」里已经有同名文件。替换会覆盖掌机上的那个文件。', dupAll: '其余同名文件也这样处理', replace: '替换', skip: '跳过',
    upActive: '正在上传 {n} 个文件', upDone: '上传完成', upFail: '上传结束，{n} 个没有传上去', clearDone: '清除已完成', cancelUp: '取消上传',
    qQueued: '排队中', qStarting: '正在开始…', qAsking: '等你选择替换还是跳过', qTo: '传到 {dest}', qSpeed: '{s}/s · 还要约 {eta}',
    qResume: '连接断了 · {n} 秒后从 {at} 继续', qChecking: '连接断了 · 正在问掌机收到了多少…',
    qDone: '已传到 {dest}', qResumed: '（断线后续传）', qSkipped: '已跳过：同名文件已存在', qNotStarted: '没有开始：{r}', qFailed: '失败：{r}',
    qGone: '掌机上的远程连接重启过，这次上传已经失效，请重新上传', qCanceled: '已取消', qThen: '传完后{what}',
    thenInstall: '安装', thenRuntime: '设为 Runtime', thenLauncher: '更新 Launcher',
    sec: '{n} 秒', min: '{n} 分钟', hr: v => v.h + ' 小时' + (v.m ? ' ' + v.m + ' 分' : ''),
    drop: '松手上传到 {dest}', dropHint: '文件和文件夹都可以', dropInstall: '松手安装', dropInstallHint: '把 .gzl 传到掌机，然后直接安装', reading: '正在读取文件夹…',
    dropGzl: '把 .gzl 拖到这里，直接安装', dropGzlSub: '和 gizlet install 一样检查；不用在掌机上确认，装好后掌机上会提示', pickGzl: '选择 .gzl',
    gGames: '游戏和应用', gServices: '后台服务', kGame: '游戏', kApp: '应用', kService: '服务', fromFile: '文件',
    openOn: '在掌机上打开', uninstall: '卸载', run: '运行', boot: '开机自启', logs: '日志', noPrograms: '还没有安装程序',
    unOne: '卸载「{name}」？', unBody: '每个 profile 的存档都会保留，和 gizlet uninstall 一样。', unBodySvc: '先停止它；每个 profile 的状态和设置都会保留。',
    removed: '已卸载 {name}', opened: '掌机正在打开 {name}', started: '{name} 已启动', stopped: '{name} 已停止', bootOn: '{name} 开机自启', bootOff: '{name} 开机不再启动',
    notGzl: '{name} 不是 .gzl 包',
    sVersions: '版本', sBase: '基础系统', sLauncher: 'Launcher', sRuntime: 'Runtime', sChannel: '系统更新通道', sHost: '主机名', sModel: '型号', sKernel: '内核',
    rLocal: '本地镜像', sStorage: '存储', sData: '数据分区', sTf1: 'TF1 卡', sTf2: 'TF2 卡', sFree: '{free} 可用 / {total}',
    sRuntimeT: '更新 Runtime', sRuntimeB: '上传 runtime 1 镜像（.sqfs），执行 gizlet system reload-runtime。之后打开的 app 用它，正在运行的不受影响，重启后保持。', pickSqfs: '选择 .sqfs',
    sLauncherT: '更新 Launcher', sLauncherB: '上传签过名的 Launcher 包（.gizlet），执行 gizlet update。掌机每次开机时选 Launcher 版本，所以重启掌机后用新版本。', pickGizlet: '选择 .gizlet',
    sPowerT: '电源', sPowerB: '都先确认。重启掌机时网页会断开，掌机回来后自动重新连上。', restartL: '重启 Launcher', reboot: '重启掌机',
    sDiagT: '硬件与休眠诊断', sDiagB: '一次性采集 U-Boot 选板指纹、全量硬件信息（SoC、屏幕 ID、PMIC、USB、Wi-Fi、SDIO/MMC）及休眠唤醒统计（suspend_stats、wakeup_sources、gizlet-power 日志），已自动脱敏密码、MAC 和 IP。复现休眠问题后点「采集 / 刷新」即可查看或复制。',
    diagCollect: '采集 / 刷新', diagLoading: '正在采集…', diagCopy: '复制全文', diagCopied: '已复制诊断报告', diagCopyFail: '复制失败，请点「下载 .txt」或手动选中文本',
    diagDownload: '下载 .txt', diagSaveCard: '保存到 TF 卡', diagSaving: '正在保存…', diagSaved: '已保存到 {path}',
    diagBoard: '主板', diagUboot: 'U-Boot 选板', diagPanel: '屏幕 DSI', diagPmic: 'PMIC', diagSleep: '休眠统计', diagTime: '采集时间',
    rlTitle: '重启 Launcher？', rlBody: '掌机上正在运行的 app 会被关掉。', rbTitle: '重启掌机？', rbBody: '网页会断开一会儿，掌机回来后自动重新连上。', restart: '重启',
    rlDone: 'Launcher 正在重启', onlyOs: '只有在掌机上才能这样做', uploading: '正在上传 {name}…', running: '正在执行…',
    rebooting: '掌机正在重启', rebootingBody: '它回来后网页会自动重新连上。', back: '已重新连上 {name}',
    lAll: '全部（本次开机）', lSession: 'Launcher 和 app（控制台）', lPower: '电源与休眠', lRemote: '远程连接', lAi: 'AI 网关', lSvc: '服务 · {name}',
    search: '搜索', pause: '暂停', resume: '继续', lLive: '实时', lPaused: '已暂停', lNone: '没有匹配的行。', lWait: '正在读取日志…', lNoJournal: '读不到日志：{msg}',
    offTitle: '连不上掌机', offBody: '掌机上的远程连接可能已经关掉，或者这台设备和掌机不在同一个网络。',
    offUploads: '没传完的文件会在连上后接着传。', offAuto: '连上后这里会自动消失。', retry: '重试', retrying: '正在重试…',
    folderGone: '这个文件夹不在了',
    e_forbidden: '不允许：{msg}', e_not_found: '找不到了，可能已经被移动或删除', e_exists: '已经有同名的文件或文件夹', e_space: '空间不够',
    e_spaceNeed: '空间不够：需要 {need}，剩余 {free}', e_too_large: '这里是 {fs}，单个文件不能超过 {max}',
    e_name: '名字里有这个文件系统不允许的字符', e_nameFat: '名字里有 {fs} 不允许的字符：\\ : * ? " < > |',
    e_offset: '上传位置对不上', e_invalid: '请求无效：{msg}', e_generic: '出错了（{status}）',
    acctTitle: '账号', acctLeft: v => '这个浏览器已连接，' + (v.h >= 1 ? v.h + ' 小时' : v.m + ' 分钟') + '后需要重新登录',
    disconnectBrowser: '断开这个浏览器', goneTitle: '这个浏览器已断开',
    goneBody: '掌机在设置里断开了它，或者 12 小时到期、掌机重启、掌机退出了 Gizlet 账号。', signInAgain: '重新登录'
  },
  en: {
    title: 'Remote Connection', tabFiles: 'Files', tabShots: 'Screenshots', tabApps: 'Programs', tabSystem: 'System', tabLogs: 'Logs',
    home: 'Home folder', screenshots: 'Screenshots', tf1: 'TF1 card', tf2: 'TF2 card', profile: 'Current profile', device: 'Device data', root: 'Root',
    shCapture: 'Capture Now', shZipAll: 'Download All ZIP', shRefresh: 'Refresh', shAll: 'All', shSys: 'System', shApp: 'In-App',
    shEmpty: 'No screenshots yet. Double-tap FN in any game to capture.', shCaptured: 'Captured screen', shMeta: '{n} screenshots · {size}',
    shCapErr: 'Capture failed: {msg}',
    tf1Note: 'ROMs: roms/ · Apps: apps/', tf2Note: 'ROMs in roms/ or any folder', profileNote: 'Apps keep their saves in apps/',
    gTf1Root: '**ROMs & local game data:** put them in `roms/<platform>/` (such as `gba`, `nes`, `sfc`, `psp`, or any folder outside `apps/` and `shared/`), then scan in My ROMs on the handheld. **.gzl packages:** install directly in Programs, or drop into `apps/` to unpack at boot.',
    gTf2Root: '**Every folder on the TF2 card is scanned:** put ROMs in `roms/<platform>/` (such as `gba`, `nes`, `sfc`, `psp`) or any folder, then scan in My ROMs on the handheld.',
    gRomsDir: 'Organize by platform folder for automatic recognition — such as `gba`, `nes`, `sfc`, `md`, `psx`, `psp`, `nds`, `arcade` (or drop ROMs directly). Then scan in My ROMs on the handheld.',
    gTf1Apps: '**Heads up:** this folder holds installed apps and queued `.gzl` packages and is **skipped by My ROMs scans**. Put ROMs in `roms/` one level up, or install `.gzl` packages in Programs.',
    gTf1Shared: 'Cross-profile shared app data (put custom launcher BGM/SFX in `shared/launcher/`). **Skipped by My ROMs scans** — put ROMs in `roms/` one level up.',
    gOpenRoms: 'Open roms/', gCreateRoms: 'Create & open roms/', gGoApps: 'Install .gzl in Programs', gGoAppsShort: 'Open Programs', gBackTf1: 'Back to TF1 root',
    sideHint: 'Remote Connection runs as root and sees the whole file system; read-only places can’t be written. Turning it off in Settings → Remote Connection on the handheld ends this page.',
    newFolder: 'New folder', uploadFolder: 'Upload folder', upload: 'Upload', up: 'Up one level', goTo: 'Type a path', showHidden: 'Show hidden files', selectAll: 'Select all',
    count: v => [v.d || v.f ? pl(v.d, 'folder') + ', ' + pl(v.f, 'file') : '', v.h ? v.h + ' hidden' : ''].filter(Boolean).join(', '),
    space: '{fs} · {free} free of {total}', readonly: 'Read-only', items: v => pl(v.n, 'item'), empty: 'This folder is empty', emptyDrop: 'Click Upload, or drag files and folders here.', emptyTap: 'Tap Upload to put files here.',
    onlyHidden: 'Only hidden files here. Turn on “Show hidden files” to see them.', today: 'Today', yesterday: 'Yesterday', special: 'Special file',
    open: 'Open in browser', download: 'Download', rename: 'Rename', delete: 'Delete', cancel: 'Cancel', more: 'More actions', select: 'Select {name}', newName: 'New name',
    selected: '{n} selected', clearSel: 'Clear selection',
    install: 'Install', installing: 'Installing…', installed: 'Installed', setRuntime: 'Use as runtime', updateLauncher: 'Update Launcher', working: 'Working…', doneShort: 'Done', failedShort: 'Failed',
    insDone: v => (v.updated ? 'Updated ' : 'Installed ') + v.name + (v.version ? ' ' + v.version : ''),
    created: 'Created {name}', renamed: 'Renamed to {name}', deleted: v => 'Deleted ' + pl(v.n, 'item'),
    delOne: 'Delete “{name}”?', delMany: 'Delete {n} items?', delBody: 'This deletes from the handheld right away: there is no trash and it can’t be undone. Folders are deleted with everything inside.',
    nameBad: 'Names can’t contain / or be . or ..', pathBad: 'Paths start with /',
    dupTitle: '“{name}” already exists', dupBody: '{dest} already has a file with this name. Replacing overwrites the file on the handheld.', dupAll: 'Do the same for the other files with the same name', replace: 'Replace', skip: 'Skip',
    upActive: v => 'Uploading ' + pl(v.n, 'file'), upDone: 'Uploads finished', upFail: v => 'Uploads finished, ' + v.n + ' not uploaded', clearDone: 'Clear finished', cancelUp: 'Cancel upload',
    qQueued: 'Queued', qStarting: 'Starting…', qAsking: 'Waiting for you: replace or skip', qTo: 'To {dest}', qSpeed: '{s}/s · about {eta} left',
    qResume: 'Connection lost · resuming from {at} in {n} s', qChecking: 'Connection lost · asking the handheld how much arrived…',
    qDone: 'Uploaded to {dest}', qResumed: ' (resumed after a dropout)', qSkipped: 'Skipped: a file with this name exists', qNotStarted: 'Not started: {r}', qFailed: 'Failed: {r}',
    qGone: 'Remote Connection restarted on the handheld, so this upload is gone. Upload it again.', qCanceled: 'Canceled', qThen: 'Then {what}',
    thenInstall: 'install it', thenRuntime: 'use it as the runtime', thenLauncher: 'update the Launcher',
    sec: '{n} s', min: '{n} min', hr: v => v.h + ' h' + (v.m ? ' ' + v.m + ' min' : ''),
    drop: 'Drop to upload to {dest}', dropHint: 'Files and folders both work', dropInstall: 'Drop to install', dropInstallHint: 'The .gzl goes to the handheld and installs', reading: 'Reading folders…',
    dropGzl: 'Drop a .gzl here to install it', dropGzlSub: 'Checked as gizlet install checks it; nothing to confirm on the handheld, which says when it’s installed', pickGzl: 'Choose .gzl',
    gGames: 'Games and apps', gServices: 'Background services', kGame: 'Game', kApp: 'App', kService: 'Service', fromFile: 'file',
    openOn: 'Open on handheld', uninstall: 'Uninstall', run: 'Running', boot: 'At boot', logs: 'Logs', noPrograms: 'Nothing is installed yet',
    unOne: 'Uninstall “{name}”?', unBody: 'Each profile keeps its saves, as with gizlet uninstall.', unBodySvc: 'It stops first; each profile keeps its state and settings.',
    removed: 'Uninstalled {name}', opened: 'The handheld is opening {name}', started: '{name} started', stopped: '{name} stopped', bootOn: '{name} starts at boot', bootOff: '{name} no longer starts at boot',
    notGzl: '{name} isn’t a .gzl package',
    sVersions: 'Versions', sBase: 'Base system', sLauncher: 'Launcher', sRuntime: 'Runtime', sChannel: 'Update channel', sHost: 'Host name', sModel: 'Model', sKernel: 'Kernel',
    rLocal: 'local image', sStorage: 'Storage', sData: 'Data partition', sTf1: 'TF1 card', sTf2: 'TF2 card', sFree: '{free} free of {total}',
    sRuntimeT: 'Update the runtime', sRuntimeB: 'Uploads a runtime 1 image (.sqfs) and runs gizlet system reload-runtime. Apps opened afterwards use it; running ones are unaffected. It stays after a restart.', pickSqfs: 'Choose .sqfs',
    sLauncherT: 'Update the Launcher', sLauncherB: 'Uploads a signed Launcher bundle (.gizlet) and runs gizlet update. The handheld chooses its Launcher when it starts, so the new version runs after the handheld restarts.', pickGizlet: 'Choose .gizlet',
    sPowerT: 'Power', sPowerB: 'Both ask first. While the handheld restarts this page waits, then reconnects by itself.', restartL: 'Restart Launcher', reboot: 'Restart handheld',
    sDiagT: 'Hardware & Sleep Diagnostics', sDiagB: 'Collects U-Boot board signals, full live hardware inventory (SoC, panel ID, PMIC, USB, Wi-Fi, SDIO/MMC), and sleep/wakeup counters (suspend_stats, wakeup_sources, gizlet-power log) with secrets, MACs, and IPs redacted. Trigger a sleep attempt, then click Collect / Refresh.',
    diagCollect: 'Collect / Refresh', diagLoading: 'Collecting…', diagCopy: 'Copy full report', diagCopied: 'Diagnostics copied to clipboard', diagCopyFail: 'Could not copy automatically — use Download .txt or select the text below',
    diagDownload: 'Download .txt', diagSaveCard: 'Save to card', diagSaving: 'Saving…', diagSaved: 'Saved to {path}',
    diagBoard: 'Board', diagUboot: 'U-Boot', diagPanel: 'Panel DSI', diagPmic: 'PMIC', diagSleep: 'Sleep', diagTime: 'Captured',
    rlTitle: 'Restart the Launcher?', rlBody: 'Any app running on the handheld closes.', rbTitle: 'Restart the handheld?', rbBody: 'This page loses the connection for a while and reconnects when the handheld is back.', restart: 'Restart',
    rlDone: 'The Launcher is restarting', onlyOs: 'This works only on the handheld', uploading: 'Uploading {name}…', running: 'Running…',
    rebooting: 'The handheld is restarting', rebootingBody: 'This page reconnects by itself when it’s back.', back: 'Reconnected to {name}',
    lAll: 'Everything (this boot)', lSession: 'Launcher and apps (console)', lPower: 'Power & sleep', lRemote: 'Remote Connection', lAi: 'AI gateway', lSvc: 'Service · {name}',
    search: 'Search', pause: 'Pause', resume: 'Resume', lLive: 'Live', lPaused: 'Paused', lNone: 'No matching lines.', lWait: 'Reading the log…', lNoJournal: 'Can’t read the log: {msg}',
    offTitle: 'Can’t reach the handheld', offBody: 'Remote Connection may be off on the handheld, or this device isn’t on the same network.',
    offUploads: 'Unfinished uploads continue once it’s reachable.', offAuto: 'This goes away by itself once the handheld is reachable.', retry: 'Retry', retrying: 'Retrying…',
    folderGone: 'This folder no longer exists',
    e_forbidden: 'Not allowed: {msg}', e_not_found: 'Not found: it may have been moved or deleted', e_exists: 'Something with that name already exists', e_space: 'Not enough free space',
    e_spaceNeed: 'Not enough space: needs {need}, {free} free', e_too_large: 'This is {fs}: single files can be at most {max}',
    e_name: 'The name has characters this file system doesn’t allow', e_nameFat: 'The name has characters {fs} doesn’t allow: \\ : * ? " < > |',
    e_offset: 'Upload position mismatch', e_invalid: 'Invalid request: {msg}', e_generic: 'Something went wrong ({status})',
    acctTitle: 'Account', acctLeft: v => 'This browser is connected; sign in again in ' + (v.h >= 1 ? pl(v.h, 'hour') : pl(v.m, 'minute')),
    disconnectBrowser: 'Disconnect This Browser', goneTitle: 'This browser was disconnected',
    goneBody: 'The handheld disconnected it in Settings, or 12 hours passed, or the handheld restarted or signed out of its Gizlet account.', signInAgain: 'Sign In Again'
  }
};
const L = ZH ? STR.zh : STR.en;
function t(k, v) {
  const s = L[k];
  if (typeof s === 'function') return s(v || {});
  if (s == null) return k;
  return v ? s.replace(/\{(\w+)\}/g, (m, n) => (v[n] != null ? v[n] : m)) : s;
}

/* ---------- icons ---------- */
const ICON = {
  globe: '<circle cx="12" cy="12" r="8.5"/><path d="M3.5 12h17M12 3.5c2.4 2.4 3.5 5.2 3.5 8.5s-1.1 6.1-3.5 8.5c-2.4-2.4-3.5-5.2-3.5-8.5s1.1-6.1 3.5-8.5z"/>',
  globeoff: '<circle cx="12" cy="12" r="8.5"/><path d="M3.5 12h17M12 3.5c2.4 2.4 3.5 5.2 3.5 8.5s-1.1 6.1-3.5 8.5c-2.4-2.4-3.5-5.2-3.5-8.5s1.1-6.1 3.5-8.5zM4 4l16 16"/>',
  up: '<path d="M12 15V4M7.5 8.5 12 4l4.5 4.5M5 20h14"/>',
  down: '<path d="M12 4v11M7.5 10.5 12 15l4.5-4.5M5 20h14"/>',
  fnew: '<path d="M3.5 6.5h5.5l2 2h9.5v10h-17z"/><path d="M12 11.5v5M9.5 14h5"/>',
  fup: '<path d="M3.5 6.5h5.5l2 2h9.5v10h-17z"/><path d="M12 16.5v-5M9.8 13.7 12 11.5l2.2 2.2"/>',
  cursor: '<path d="M4 6.5h16M4 12h9M4 17.5h6M15.5 14.5l4 4M19.5 14.5l-4 4"/>',
  open: '<path d="M14 4h6v6M20 4l-8.5 8.5M18 14v5H5V6h5"/>',
  edit: '<path d="M4 20h4.5L19 9.5 14.5 5 4 15.5z"/><path d="M12.5 7l4.5 4.5"/>',
  trash: '<path d="M4.5 7h15M10 11v6M14 11v6M6.5 7l1 13h9l1-13M9.5 7V4h5v3"/>',
  more: '<path d="M5.5 12h.01M12 12h.01M18.5 12h.01" stroke-width="3.2"/>',
  x: '<path d="M6.5 6.5l11 11M17.5 6.5l-11 11"/>',
  chev: '<path d="M6 9.5l6 6 6-6"/>',
  back: '<path d="M14.5 5.5 8 12l6.5 6.5"/>',
  home: '<path d="M4 10.5 12 4l8 6.5V20h-5.5v-5.5h-5V20H4z"/>',
  card: '<path d="M8 3h8.5L19 5.5V20a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1V6z"/><path d="M9.5 6.5v3M12 6.5v3M14.5 6.5v3"/>',
  person: '<circle cx="12" cy="8" r="3.8"/><path d="M4.5 20.5c.8-4 3.7-6 7.5-6s6.7 2 7.5 6"/>',
  hh: '<rect x="5" y="2.5" width="14" height="19" rx="3"/><rect x="8" y="5.5" width="8" height="6" rx="1"/><path d="M9.5 15v3M8 16.5h3M15.5 16.5h.01"/>',
  drive: '<rect x="3" y="13" width="18" height="7" rx="2"/><path d="M5.5 13 8 4.5h8l2.5 8.5M7 16.5h.01M10 16.5h.01"/>',
  link: '<path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1"/>',
  check: '<path d="M5 12.5l4.5 4.5L19 7.5"/>',
  pkg: '<path d="M12 3 20 7.5v9L12 21l-8-4.5v-9z"/><path d="M4 7.5 12 12l8-4.5M12 12v9"/>',
  play: '<path d="M8 5.5v13l10.5-6.5z"/>',
  camera: '<path d="M4 8.5A2 2 0 0 1 6 6.5h2.2l1.3-2h5l1.3 2H18a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2z"/><circle cx="12" cy="13" r="3.2"/>',
  log: '<path d="M5 4.5h14v15H5zM8.5 9h7M8.5 12h7M8.5 15h4.5"/>'
};
const FD = (b, f, x) => '<path d="M6 2.5h8l4.5 4.5v14.5H6z" fill="' + b + '"/><path d="M14 2.5V7h4.5z" fill="' + f + '"/>' + (x || '');
const FILE = {
  dir: '<path d="M3 6.5A1.5 1.5 0 0 1 4.5 5h4.6l2 2h8.4A1.5 1.5 0 0 1 21 8.5v9a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z" fill="#7aa2ff"/><path d="M3 9h18v8.5a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z" fill="#94b5ff"/>',
  file: FD('#e2e6ee', '#c6ccd8'),
  special: FD('#e9e2f5', '#cfc3e6', '<circle cx="12" cy="14.5" r="2.4" fill="#7a5ce0"/>'),
  gzl: '<rect x="3.5" y="3.5" width="17" height="17" rx="5" fill="#c8553d"/><path d="M8.5 12h7M12 8.5v7" stroke="#fff3e8" stroke-width="2.2" stroke-linecap="round"/>',
  sqfs: '<path d="M12 2.8 20.2 7.4v9.2L12 21.2l-8.2-4.6V7.4z" fill="#f0a020"/><path d="M3.8 7.4 12 12l8.2-4.6M12 12v9.2" stroke="#7a4f00" stroke-width="1.4" fill="none"/>',
  gizlet: '<rect x="3.5" y="3.5" width="17" height="17" rx="5" fill="#2b3040"/><path d="M12 16V8.2M8.6 11.4 12 8l3.4 3.4" stroke="#9ee3ff" stroke-width="2" fill="none" stroke-linecap="round" stroke-linejoin="round"/>',
  av: FD('#e6defe', '#cbbdf5', '<path d="M10 11v6l5-3z" fill="#7a5ce0"/>'),
  img: FD('#d8f0e2', '#b5e0c8', '<circle cx="10" cy="11.2" r="1.4" fill="#2f9e66"/><path d="M7.8 18.5l3-3.8 2 2.3 1.5-1.5 3 3z" fill="#2f9e66"/>'),
  txt: FD('#e7ebf2', '#cad0dc', '<path d="M8.8 11.5h6.4M8.8 14.5h6.4M8.8 17.5h3.8" stroke="#8a93a6" stroke-width="1.4" stroke-linecap="round"/>'),
  pdf: FD('#fde1dd', '#f4c0b9', '<path d="M8.8 13h6.4M8.8 16.2h4.4" stroke="#c4473a" stroke-width="1.6" stroke-linecap="round"/>'),
  zip: FD('#efe5d3', '#d9c9ac', '<path d="M11 4h2M11 6.5h2M11 9h2M11 11.5h2" stroke="#9a7a45" stroke-width="1.3"/><rect x="10.4" y="13" width="3.2" height="4.2" rx="1" fill="#9a7a45"/>'),
  rom: '<rect x="2.5" y="6.5" width="19" height="11.5" rx="5.6" fill="#ffdfc2"/><path d="M8 10.2v4.4M5.8 12.4h4.4" stroke="#c0661d" stroke-width="1.7" stroke-linecap="round"/><circle cx="15.3" cy="11.2" r="1.2" fill="#c0661d"/><circle cx="17.7" cy="13.6" r="1.2" fill="#c0661d"/>'
};
function svgStr(n, s) {
  const f = FILE[n];
  return '<svg viewBox="0 0 24 24" width="' + s + '" height="' + s + '" aria-hidden="true" focusable="false"' +
    (f ? '>' + f : ' fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">' + (ICON[n] || '')) + '</svg>';
}
function I(n, s) { const e = document.createElement('span'); e.className = 'i'; e.innerHTML = svgStr(n, s || 18); return e; }

const KIND = {};
[['av', 'mp3 m4a aac flac wav ogg oga opus wma mp4 m4v mov webm mkv avi'], ['img', 'jpg jpeg png gif webp bmp heic avif svg'],
  ['txt', 'txt md log json ini cfg conf xml csv yaml yml toml sh service'], ['pdf', 'pdf'], ['zip', 'zip 7z rar gz tgz xz bz2 tar zst'],
  ['gzl', 'gzl'], ['sqfs', 'sqfs'], ['gizlet', 'gizlet'],
  ['rom', 'gba gb gbc nes fds sfc smc md gen smd sms gg 32x n64 z64 v64 nds iso cso pbp chd cue m3u pce ws wsc ngp ngc lnx a26 a78 psx vb rom mx1 mx2 mgw p8 jar jad pak dosz']
].forEach(([k, l]) => l.split(' ').forEach(x => { KIND[x] = k; }));
const extOf = n => { const i = n.lastIndexOf('.'); return i > 0 ? n.slice(i + 1).toLowerCase() : ''; };
const kindOf = n => KIND[extOf(n)] || 'file';
/* Opened inline in a new tab. Never html or svg: they would run as this origin. */
const INLINE = /^(mp3|m4a|aac|flac|wav|ogg|oga|opus|mp4|m4v|mov|webm|jpe?g|png|gif|webp|bmp|avif|heic|pdf|txt|log|md|json|ini|cfg|conf|csv|toml|yaml|yml)$/;

/* ---------- helpers ---------- */
const $ = id => document.getElementById(id);
const enc = encodeURIComponent;
const noop = () => {};
const sleep = ms => new Promise(r => setTimeout(r, ms));
const abs = (segs, name) => '/' + segs.concat(name == null ? [] : [name]).join('/');
const segsOf = p => String(p || '').split('/').filter(Boolean);
const coll = new Intl.Collator(ZH ? 'zh' : LOC, {numeric: true, sensitivity: 'base'});
const plainClick = ev => !(ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey || ev.button);
const touchMode = () => !matchMedia('(hover: hover) and (min-width: 601px)').matches;
function store(k, v) { try { if (v == null) return localStorage.getItem(k); localStorage.setItem(k, v); } catch (e) {} return null; }

function h(tag, attrs) {
  const el = document.createElement(tag);
  if (attrs) for (const k in attrs) {
    const v = attrs[k];
    if (v == null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k.slice(0, 2) === 'on') el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? '' : v);
  }
  const add = c => { if (Array.isArray(c)) c.forEach(add); else if (c != null && c !== false) el.append(c.nodeType ? c : String(c)); };
  for (let i = 2; i < arguments.length; i++) add(arguments[i]);
  return el;
}

function fmt(b, fine) {
  if (typeof b !== 'number' || !isFinite(b)) return '';
  if (b < KB) return b + ' B';
  const u = ['KB', 'MB', 'GB', 'TB'];
  let i = 0; b /= KB;
  while (b >= 1000 && i < 3) { b /= KB; i++; }
  return b.toFixed(b >= 100 ? 0 : fine && i >= 2 ? 2 : 1) + ' ' + u[i];
}
const maxFmt = m => fmt(m + 1).replace(/\.0 /, ' ');
const p2 = x => (x < 10 ? '0' : '') + x;
function when(iso) {
  const d = iso ? new Date(iso) : null;
  if (!d || isNaN(d.getTime())) return ['', ''];
  const now = new Date(), day0 = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime(), ts = d.getTime();
  const hm = p2(d.getHours()) + ':' + p2(d.getMinutes());
  const full = d.toLocaleDateString(LOC, {year: 'numeric', month: 'long', day: 'numeric', weekday: 'short'}) + ' ' + hm + ':' + p2(d.getSeconds());
  let s;
  if (ts >= day0 && ts < day0 + 864e5) s = t('today') + ' ' + hm;
  else if (ts >= day0 - 864e5 && ts < day0) s = t('yesterday') + ' ' + hm;
  else if (d.getFullYear() === now.getFullYear()) s = d.toLocaleDateString(LOC, {month: 'short', day: 'numeric'}) + ' ' + hm;
  else s = d.toLocaleDateString(LOC, {year: 'numeric', month: 'short', day: 'numeric'});
  return [s, full];
}
function eta(sec) {
  sec = Math.max(1, Math.round(sec));
  if (sec < 60) return t('sec', {n: sec});
  const m = Math.round(sec / 60);
  return m < 60 ? t('min', {n: m}) : t('hr', {h: Math.floor(m / 60), m: m % 60});
}

/* ---------- state ---------- */
const S = {
  me: null, ready: false, tab: 'files', device: '', places: [], uploads: '/data/device/remote-uploads', sys: null,
  path: [], entries: [], info: {}, loaded: false, seq: 0,
  sel: new Set(), hidden: store('gz.hidden') !== '0',
  editing: null, creating: false, editValue: null, focusEd: null, dirty: false,
  open: null, acts: {}, flash: new Set()
};
const placeLabel = id => t(id);
const PLACE_META = {
  home: {icon: 'home'},
  screenshots: {icon: 'camera'},
  tf1: {icon: 'card', note: 'tf1Note'},
  tf2: {icon: 'card', note: 'tf2Note'},
  profile: {icon: 'person', note: 'profileNote'},
  device: {icon: 'hh'},
  root: {icon: 'drive'}
};
const STORAGE_LABEL = {data: 'sData', tf1: 'sTf1', tf2: 'sTf2'};
const DIR_GUIDES = {
  'tf1:': {key: 'gTf1Root', roms: true, apps: 'gGoApps'},
  'tf2:': {key: 'gTf2Root', roms: true},
  'tf1:roms': {key: 'gRomsDir'},
  'tf2:roms': {key: 'gRomsDir'},
  'tf1:apps': {key: 'gTf1Apps', warn: true, back: 'gBackTf1', apps: 'gGoAppsShort'},
  'tf1:shared': {key: 'gTf1Shared', warn: true, back: 'gBackTf1'}
};
const fileUrl = name => '/api/file?path=' + enc(abs(S.path, name));
const zipUrl = (names, zip) => '/api/zip?' + names.map(n => 'p=' + enc(abs(S.path, n))).join('&') + '&name=' + enc(zip);
const hashFor = path => '#/files/' + path.map(enc).join('/');

/* ---------- talking to the handheld ---------- */
class HttpError extends Error {
  constructor(status, body) { super((body && body.message) || 'HTTP ' + status); this.status = status; this.body = body || {}; this.code = this.body.code; }
}
class NetError extends Error {}
const handled = e => e instanceof NetError;

async function api(method, url, body, o) {
  o = o || {};
  const init = {method, credentials: 'same-origin', headers: {'X-Gizlet-Client': CLIENT}};
  if (body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body); }
  let res, text;
  try { res = await fetch(url, init); text = await res.text(); }
  catch (e) { if (!o.quiet) setOffline(true); throw new NetError((e && e.message) || 'network'); }
  if (!o.keepOffline) setOffline(false);
  // The session ended: the handheld disconnected this browser, or it ran out.
  if (res.status === 401) { setGone(); throw new NetError('unauthorized'); }
  let data = null;
  if (text) try { data = JSON.parse(text); } catch (e) { /* not JSON */ }
  if (!res.ok) throw new HttpError(res.status, data);
  return data || {};
}

const FATLIKE = /^(fat|vfat|fat12|fat16|fat32|exfat|msdos|ntfs)$/i;
function errText(e, size) {
  if (!e) return '';
  const c = e.code, p = S.info || {}, msg = (e.body && e.body.message) || '';
  if (c === 'too_large') return t('e_too_large', {fs: p.fs || 'FAT32', max: maxFmt(p.max_file || 4294967295)});
  if (c === 'space' && size != null && p.free != null && size > p.free) return t('e_spaceNeed', {need: fmt(size), free: fmt(p.free)});
  if (c === 'name' && FATLIKE.test(p.fs || '')) return t('e_nameFat', {fs: p.fs});
  if (c === 'failed' && msg) return msg;
  if (c && L['e_' + c]) return t('e_' + c, {msg});
  if (msg) return msg;
  if (e instanceof NetError) return t('offTitle');
  return t('e_generic', {status: e.status || '?'});
}

let toastT = 0;
function toast(msg, err) {
  const el = $('toast');
  el.textContent = msg;
  el.className = 'toast on' + (err ? ' err' : '');
  clearTimeout(toastT);
  toastT = setTimeout(() => { el.className = 'toast' + (err ? ' err' : ''); }, err ? 6000 : 2800);
}

function modal(o) {
  return new Promise(res => {
    const m = $('modal'), bx = $('mBtns'), back = document.activeElement;
    $('mTitle').textContent = o.title;
    $('mBody').textContent = o.body || '';
    $('mAllWrap').hidden = !o.all;
    $('mAll').checked = false;
    bx.textContent = '';
    const close = val => {
      m.hidden = true; m.onclick = null;
      document.removeEventListener('keydown', key, true);
      if (back && back.focus && document.contains(back)) back.focus();
      res({val, all: $('mAll').checked});
    };
    const key = ev => { if (ev.key === 'Escape') { ev.preventDefault(); ev.stopPropagation(); close(o.cancel); } };
    o.buttons.forEach(b => bx.append(h('button', {type: 'button', class: 'fbtn' + (b[2] ? ' ' + b[2] : ''), onclick: () => close(b[1])}, b[0])));
    m.onclick = ev => { if (ev.target === m) close(o.cancel); };
    document.addEventListener('keydown', key, true);
    m.hidden = false;
    bx.lastChild.focus();
  });
}
const confirm2 = (title, body, ok, cls) => modal({title, body, cancel: false, buttons: [[t('cancel'), false], [ok, true, cls || 'pri']]}).then(r => r.val);

/* ---------- the account this browser is signed in as ---------- */
let gone = false;
function setGone() {
  if (gone) return;
  gone = true;
  setOffline(false);
  logsClose();
  $('amenu').hidden = true;
  $('boot').hidden = true;
  $('gone').hidden = false;
  $('goneAgain').focus();
}
async function loadMe() {
  try { S.me = await api('GET', '/lan/v1/me', undefined, {quiet: true}); } catch (e) { return; }
  const name = (S.me && S.me.account) || '';
  $('acct').hidden = !name;
  $('acctAv').textContent = name ? Array.from(name)[0].toUpperCase() : '';
  $('acctName').textContent = name;
  $('amWho').textContent = name;
  const left = Math.max(0, +S.me.expires_in || 0);
  $('amWhen').textContent = t('acctLeft', {h: left >= 3600 ? Math.round(left / 3600) : 0, m: Math.max(1, Math.round(left / 60))});
}
function toggleMenu(open) {
  const m = $('amenu');
  m.hidden = open == null ? !m.hidden : !open;
  $('acct').setAttribute('aria-expanded', String(!m.hidden));
  if (!m.hidden) { loadMe(); $('amOut').focus(); }
}
async function disconnectBrowser() {
  toggleMenu(false);
  try { await api('DELETE', '/lan/v1/session'); } catch (e) { if (gone) return; }
  setGone();
}

/* ---------- reaching the handheld ---------- */
let offT = 0, retrying = false, rebooting = false;

async function start() {
  const d = await api('GET', '/api/info', undefined, {quiet: S.ready});
  S.device = d.device || S.device;
  S.places = Array.isArray(d.places) ? d.places : [];
  S.uploads = d.uploads || S.uploads;
  S.sys = d.system || S.sys;
  renderHead();
  if (!S.ready) {
    S.ready = true;
    $('boot').hidden = true; $('app').hidden = false;
    loadMe();
    route('replace');
    renderTray();
    pump();
  } else {
    renderPlaces();
    if (S.tab === 'system') renderSystem();
  }
  return d;
}

function renderHead() {
  $('devName').textContent = S.device || 'Gizlet';
  $('devSub').textContent = location.host;
  document.title = (S.device ? S.device + ' · ' : '') + t('title');
  const s = S.sys || {};
  $('vers').textContent = [s.launcher ? 'Launcher ' + s.launcher : '', s.runtime && s.runtime !== '-' ? 'Runtime ' + (s.runtime === 'local' ? t('rLocal') : s.runtime) : ''].filter(Boolean).join(' · ');
}

function setOffline(on, reboot) {
  const el = $('offline');
  if (gone) on = false;
  if (on) {
    $('offUp').hidden = !ups.some(isActive);
    $('offTitle').textContent = t(reboot || rebooting ? 'rebooting' : 'offTitle');
    $('offBody').textContent = t(reboot || rebooting ? 'rebootingBody' : 'offBody');
  }
  if (on === !el.hidden) return;
  el.hidden = !on;
  if (on) $('boot').hidden = true;
  clearInterval(offT);
  offT = on ? setInterval(() => retry(true), 3000) : 0;
  if (!on && rebooting) { rebooting = false; toast(t('back', {name: S.device || 'Gizlet'})); }
  if (!on && S.tab === 'logs') logsConnect();
}
async function retry(auto) {
  if (retrying) return;
  retrying = true;
  const b = $('retry');
  if (!auto) { b.disabled = true; b.textContent = t('retrying'); }
  try { await start(); if (S.tab === 'files') loadList(true); await sleep(auto ? 0 : 400); }
  catch (e) { /* still away */ }
  finally { retrying = false; b.disabled = false; b.textContent = t('retry'); }
}

/* ---------- tabs and addresses ---------- */
function route(how) {
  const raw = location.hash.replace(/^#\/?/, '');
  const m = /^(files|screenshots|apps|system|logs)(\/.*)?$/.exec(raw.split('?')[0]);
  const tab = m ? m[1] : 'files';
  if (tab === 'files') {
    const rest = m && m[2] ? m[2] : null;
    let segs = rest ? rest.split('/').map(s => { try { return decodeURIComponent(s); } catch (e) { return s; } }).filter(Boolean) : null;
    if (!segs) segs = segsOf((S.places[0] || {}).path || '/');
    showTab('files', true);
    go(segs, how || 'none', true);
  } else {
    const q = /\?unit=([^&]*)/.exec(raw);
    if (tab === 'logs' && q) { try { L_.unit = decodeURIComponent(q[1]); } catch (e) { L_.unit = q[1]; } }
    showTab(tab, true);
    if (how === 'replace') history.replaceState(null, '', '#/' + tab);
  }
}

function showTab(tab, fromRoute) {
  const was = S.tab;
  S.tab = tab;
  document.querySelectorAll('#tabs button').forEach(b => { const on = b.getAttribute('data-tab') === tab; b.setAttribute('aria-selected', String(on)); b.classList.toggle('on', on); });
  document.querySelectorAll('.pane').forEach(p => { p.hidden = p.getAttribute('data-pane') !== tab; });
  document.body.setAttribute('data-tab', tab);
  if (!fromRoute) {
    const url = tab === 'files' ? hashFor(S.path) : '#/' + tab;
    if (location.hash !== url) history.pushState(null, '', url);
  }
  if (was === 'logs' && tab !== 'logs') logsClose();
  if (tab === 'screenshots') loadShots();
  if (tab === 'apps') loadApps();
  if (tab === 'system') { renderSystem(); start().catch(noop); }
  if (tab === 'logs') logsOpen();
  if (tab === 'files' && was !== 'files' && S.loaded) loadList(true);
  renderSelbar();
}

/* ---------- places ---------- */
function activePlace() {
  const here = abs(S.path);
  let best = null;
  S.places.forEach(p => {
    const pp = String(p.path).replace(/\/+$/, '') || '/';
    if (here === pp || pp === '/' || here.indexOf(pp + '/') === 0) { if (!best || pp.length > (best.path.replace(/\/+$/, '') || '/').length) best = p; }
  });
  return best;
}

function renderPlaces() {
  const side = $('side'), pills = $('pills'), act = activePlace();
  side.textContent = ''; pills.textContent = '';
  S.places.forEach(p => {
    const on = p === act, lab = placeLabel(p.id), segs = segsOf(p.path), meta = PLACE_META[p.id] || {};
    const icon = meta.icon || 'drive', note = meta.note ? t(meta.note) : null;
    const pick = () => go(segs);
    side.append(h('button', {type: 'button', class: 'place' + (on ? ' on' : ''), 'aria-current': on ? 'true' : null, onclick: pick},
      I(icon, 20), h('span', {class: 'pl'}, h('b', null, lab), h('small', {class: 'mono'}, p.path), note ? h('small', {title: note}, note) : null)));
    pills.append(h('button', {type: 'button', class: on ? 'on' : null, 'aria-pressed': String(on), onclick: pick}, I(icon, 16), lab));
  });
}

function activePlaceGuide() {
  const p = activePlace();
  if (!p) return null;
  const base = segsOf(p.path);
  const rel = S.path.slice(base.length);
  const key = rel.length === 0 ? p.id + ':' : rel.length === 1 ? p.id + ':' + rel[0].toLowerCase() : '';
  const spec = DIR_GUIDES[key];
  return spec ? {place: p, base, spec} : null;
}

function guideNodes(s) {
  return s.split(/(`[^`]+`|\*\*[^*]+\*\*)/).filter(Boolean).map(p => {
    if (p.charAt(0) === '`') return h('code', null, p.slice(1, -1));
    if (p.slice(0, 2) === '**') return h('b', null, p.slice(2, -2));
    return p;
  });
}

function renderGuide() {
  const el = $('guide'), g = activePlaceGuide();
  if (!g) { el.hidden = true; el.textContent = ''; return; }
  el.hidden = false;
  el.className = 'guide' + (g.spec.warn ? ' warn' : '');
  el.textContent = '';
  el.append(h('div', {class: 'gtext'}, guideNodes(t(g.spec.key))));
  const acts = [];
  if (g.spec.roms && S.loaded) {
    const romsDir = S.entries.find(e => e.dir && e.name.toLowerCase() === 'roms');
    if (romsDir) {
      acts.push(h('button', {type: 'button', class: 'fbtn sm gpri', onclick: () => go(S.path.concat(romsDir.name))}, t('gOpenRoms')));
    } else if (!S.info.readonly && !S.entries.some(e => e.name.toLowerCase() === 'roms')) {
      acts.push(h('button', {type: 'button', class: 'fbtn sm gpri', onclick: ev => ensureRomsDir(ev.currentTarget)}, t('gCreateRoms')));
    }
  }
  if (g.spec.back) acts.push(h('button', {type: 'button', class: 'fbtn sm', onclick: () => go(g.base)}, t(g.spec.back)));
  if (g.spec.apps) acts.push(h('button', {type: 'button', class: 'fbtn sm' + (g.spec.warn ? ' gpri' : ''), onclick: () => showTab('apps')}, t(g.spec.apps)));
  if (acts.length) el.append(h('div', {class: 'gacts'}, acts));
}

async function ensureRomsDir(btn) {
  if (btn && btn.disabled) return;
  const base = S.path.slice();
  if (btn) btn.disabled = true;
  try {
    await api('POST', '/api/mkdir', {path: abs(base, 'roms')});
    toast(t('created', {name: 'roms'}));
  } catch (e) {
    if (handled(e)) return;
    if (e.code !== 'exists') { toast(errText(e), true); return; }
  } finally {
    if (btn) btn.disabled = false;
  }
  if (here(base)) go(base.concat('roms'));
}

/* ---------- navigation ---------- */
function go(path, how, force) {
  const same = abs(path) === abs(S.path) && S.loaded;
  if (!same) {
    S.sel.clear(); S.editing = null; S.creating = false; S.editValue = null; S.open = null;
    S.entries = []; S.loaded = false; S.info = {};
  }
  S.path = path.slice();
  const url = hashFor(path);
  if (how === 'replace') history.replaceState(null, '', url);
  else if (how !== 'none' && !same) history.pushState(null, '', url);
  renderPlaces(); renderCrumbs(); renderGuide();
  if (!same) { renderList(true); window.scrollTo(0, 0); }
  if (!same || force) loadList();
}

function renderCrumbs() {
  const c = $('crumbs');
  c.textContent = '';
  c.append(h('a', {href: hashFor([]), class: S.path.length ? null : 'cur', onclick: ev => { if (plainClick(ev)) { ev.preventDefault(); if (S.path.length) go([]); } }}, '/'));
  S.path.forEach((s, i) => {
    const last = i === S.path.length - 1;
    if (i) c.append(h('span', {class: 'sep', 'aria-hidden': 'true'}, '/'));
    c.append(h('a', {href: hashFor(S.path.slice(0, i + 1)), class: last ? 'cur' : null, 'aria-current': last ? 'page' : null,
      onclick: ev => { if (plainClick(ev)) { ev.preventDefault(); if (!last) go(S.path.slice(0, i + 1)); } }}, s));
  });
  c.scrollLeft = c.scrollWidth;
  requestAnimationFrame(() => { c.scrollLeft = c.scrollWidth; });
  $('tools').classList.toggle('deep', S.path.length > 0);
  $('dropTo').textContent = t('drop', {dest: abs(S.path)});
}

function editPath(on) {
  const inp = $('pathIn');
  inp.hidden = !on; $('crumbs').hidden = on;
  if (on) { inp.value = abs(S.path); inp.focus(); inp.select(); }
}
function submitPath() {
  const v = $('pathIn').value.trim();
  if (v.charAt(0) !== '/') { toast(t('pathBad'), true); return; }
  const out = [];
  v.split('/').forEach(s => { if (!s || s === '.') return; if (s === '..') out.pop(); else out.push(s); });
  editPath(false);
  go(out);
}

/* ---------- listing ---------- */
async function loadList(quiet) {
  const seq = ++S.seq, path = S.path.slice();
  const slow = setTimeout(() => { if (seq === S.seq) $('app').classList.add('loading'); }, 250);
  try {
    const d = await api('GET', '/api/list?path=' + enc(abs(path)), undefined, {quiet});
    if (seq !== S.seq) return;
    S.entries = Array.isArray(d.entries) ? d.entries : [];
    S.info = {fs: d.fs, free: d.free, total: d.total, max_file: d.max_file, readonly: d.readonly};
    S.loaded = true;
    S.sel.forEach(n => { if (!S.entries.some(e => e.name === n)) S.sel.delete(n); });
    renderList();
  } catch (e) {
    if (seq !== S.seq || handled(e)) return;
    if (e.code === 'not_found' || e.code === 'forbidden') {
      toast(e.code === 'not_found' ? t('folderGone') : errText(e), true);
      if (path.length) return go(path.slice(0, -1), 'replace');
    } else toast(errText(e), true);
    S.loaded = true;
    renderList();
  } finally {
    clearTimeout(slow);
    if (seq === S.seq) $('app').classList.remove('loading');
  }
}

let soonT = 0;
const reloadSoon = () => { clearTimeout(soonT); soonT = setTimeout(() => { if (S.tab === 'files') loadList(true); }, 350); };
function flash(name) { S.flash.add(name); setTimeout(() => S.flash.delete(name), 3000); }

function visible() {
  return S.entries.filter(e => S.hidden || e.name.charAt(0) !== '.')
    .sort((a, b) => (b.dir ? 1 : 0) - (a.dir ? 1 : 0) || coll.compare(a.name, b.name) || (a.name < b.name ? -1 : 1));
}

let rowEls = new Map();
function renderList(force) {
  if ((S.editing != null || S.creating) && !force) { S.dirty = true; return; }
  S.dirty = false;
  const list = $('list'), items = visible();
  rowEls = new Map();
  list.textContent = '';
  if (S.creating) list.append(createRow());
  items.forEach(e => { const r = row(e); rowEls.set(e.name, r); list.append(r); });
  if (!items.length && !S.creating && S.loaded) {
    const onlyHidden = S.entries.length > 0;
    list.append(h('div', {class: 'empty'}, I('dir', 56), h('b', null, t('empty')),
      h('span', null, onlyHidden ? t('onlyHidden') : t(touchMode() ? 'emptyTap' : 'emptyDrop'))));
  }
  renderGuide();
  renderCount(items);
  renderSelbar();
  if (S.focusEd) {
    const f = S.focusEd, v = f.inp.value, dot = f.stem ? v.lastIndexOf('.') : -1;
    S.focusEd = null;
    f.inp.focus();
    try { f.inp.setSelectionRange(0, dot > 0 ? dot : v.length); } catch (e) { /* ignore */ }
  }
}

function renderCount(items) {
  const nd = items.filter(e => e.dir).length, hid = S.hidden ? 0 : S.entries.length - items.length, i = S.info;
  const parts = [S.loaded ? t('count', {d: nd, f: items.length - nd, h: hid}) : ''];
  if (i.fs && i.total) parts.push(t('space', {fs: i.fs, free: fmt(i.free), total: fmt(i.total)}));
  const c = $('count');
  c.textContent = parts.filter(Boolean).join(' · ');
  if (i.readonly) c.append(h('b', {class: 'ro'}, ' · ' + t('readonly')));
  const all = $('selAll'), n = items.filter(e => S.sel.has(e.name)).length;
  all.disabled = !items.length;
  all.checked = items.length > 0 && n === items.length;
  all.indeterminate = n > 0 && n < items.length;
}

function renderSelbar() {
  $('selbar').hidden = !S.sel.size || S.tab !== 'files';
  $('selCount').textContent = t('selected', {n: S.sel.size});
  layoutBottom();
}

const ab = (tag, icon, label, attrs) => h(tag, Object.assign({class: 'ab', title: label}, tag === 'button' ? {type: 'button'} : null, attrs),
  I(icon, 17), h('span', {class: 'al'}, label));

function row(e) {
  const name = e.name, sel = S.sel.has(name), kind = e.dir ? 'dir' : e.special ? 'special' : kindOf(name);
  const r = h('div', {role: 'listitem', class: 'row' + (e.dir ? ' dir' : '') + (sel ? ' sel' : '') + (S.open === name ? ' open' : '') +
    (S.flash.has(name) ? ' flash' : '') + (name.charAt(0) === '.' ? ' hide' : '')});
  const cb = h('input', {type: 'checkbox', 'aria-label': t('select', {name})});
  cb.checked = sel;
  cb.addEventListener('change', () => {
    if (cb.checked) S.sel.add(name); else S.sel.delete(name);
    r.classList.toggle('sel', cb.checked);
    renderCount(visible());
    renderSelbar();
  });
  const tm = when(e.modified);
  const size = e.dir ? (e.items != null ? t('items', {n: e.items}) : '') : e.special ? t('special') : fmt(e.size);
  let nm;
  if (S.editing === name) {
    nm = h('span', {class: 'nm'}, editor(S.editValue != null ? S.editValue : name, !e.dir, (ok, v) => {
      S.editing = null; S.editValue = null;
      renderList(true);
      if (ok && v && v !== name) doRename(name, v);
    }));
  } else {
    const label = e.dir
      ? h('a', {class: 'nt', href: hashFor(S.path.concat(name)), title: name,
        onclick: ev => { if (plainClick(ev)) { ev.preventDefault(); go(S.path.concat(name)); } }}, name)
      : h('span', {class: 'nt', title: name}, name);
    const link = e.link != null ? h('span', {class: 'lk', title: e.link}, I('link', 13), e.link) : null;
    nm = h('span', {class: 'nm'}, h('span', {class: 'nl'}, label, link), h('span', {class: 'meta'}, [size, tm[0]].filter(Boolean).join(' · ')), e.dir || e.special ? null : quick(name));
  }
  const acts = h('span', {class: 'acts'});
  if (!e.dir && !e.special && INLINE.test(extOf(name))) acts.append(ab('a', 'open', t('open'), {href: fileUrl(name) + '&inline=1', target: '_blank', rel: 'noopener'}));
  if (!e.special) acts.append(ab('a', 'down', t('download'), {href: e.dir ? zipUrl([name], name) : fileUrl(name), download: e.dir ? name + '.zip' : name}));
  acts.append(
    ab('button', 'edit', t('rename'), {onclick: () => startRename(name)}),
    ab('button', 'trash', t('delete'), {class: 'ab dg', onclick: () => confirmDelete([name])}));
  acts.addEventListener('click', ev => { if (ev.target.closest('a') && S.open === name) toggleOpen(name); });
  const more = h('button', {type: 'button', class: 'more', 'aria-label': t('more'), title: t('more'), 'aria-expanded': String(S.open === name), onclick: () => toggleOpen(name)}, I('more', 20));
  r.append(h('label', {class: 'ck'}, cb), h('span', {class: 'fi'}, I(kind, 22)), nm, h('span', {class: 'sz'}, size), h('span', {class: 'mt', title: tm[1]}, tm[0]), acts, more);
  r.addEventListener('click', ev => {
    if (S.editing === name || ev.target.closest('a,button,input,label')) return;
    if (e.dir) go(S.path.concat(name));
    else if (touchMode()) toggleOpen(name);
    else cb.click();
  });
  return r;
}

function toggleOpen(name) {
  const prev = S.open;
  S.open = prev === name ? null : name;
  [prev, S.open].forEach(n => {
    const r = n != null && rowEls.get(n);
    if (!r) return;
    r.classList.toggle('open', n === S.open);
    r.querySelector('.more').setAttribute('aria-expanded', String(n === S.open));
  });
}

/* ---------- a file's own action: install a .gzl, use a .sqfs, apply a .gizlet ---------- */
const QUICK = {gzl: ['install', 'installing'], sqfs: ['setRuntime', 'working'], gizlet: ['updateLauncher', 'working']};
function quick(name) {
  const k = kindOf(name), q = QUICK[k];
  if (!q) return null;
  const path = abs(S.path, name), st = S.acts[path];
  const busy = st === 'busy';
  return h('button', {type: 'button', class: 'ins' + (st === 'done' ? ' ok' : busy ? ' wait' : st === 'failed' ? ' err' : ''), disabled: busy,
    onclick: ev => { ev.stopPropagation(); useFile(k, path, name); }},
    busy ? h('span', {class: 'spin'}) : I(st === 'done' ? 'check' : k === 'gzl' ? 'pkg' : 'up', 15),
    busy ? t(q[1]) : st === 'done' ? t('doneShort') : st === 'failed' ? t('failedShort') : t(q[0]));
}

/* Installs a .gzl, or applies a runtime image or Launcher bundle, already on the handheld. */
async function useFile(kind, path, name) {
  if (S.acts[path] === 'busy') return;
  S.acts[path] = 'busy';
  renderList();
  try {
    const out = await act(kind, path, name);
    S.acts[path] = 'done';
    return out;
  } catch (e) {
    S.acts[path] = 'failed';
    if (!handled(e)) toast(errText(e), true);
  } finally {
    renderList();
  }
}

async function act(kind, path, name) {
  if (kind === 'gzl') {
    const d = await api('POST', '/api/install', {path});
    toast(t('insDone', {updated: d.updated, name: d.name || name, version: d.version}));
    if (S.tab === 'apps') loadApps();
    return d;
  }
  const what = kind === 'sqfs' ? 'runtime' : 'launcher';
  const d = await api('POST', '/api/system/' + what, {path});
  SY[what] = {ok: true, text: d.output || t('doneShort')};
  toast((d.output || t('doneShort')).split('\n').pop());
  start().catch(noop);
  if (S.tab === 'system') renderSystem();
  return d;
}

/* ---------- new folder, rename, delete ---------- */
let edTok = 0;
function editor(value, stem, done) {
  const tok = ++edTok;
  const inp = h('input', {type: 'text', class: 'ed', value, 'aria-label': t('newName'), autocomplete: 'off', autocapitalize: 'off',
    autocorrect: 'off', spellcheck: 'false', enterkeyhint: 'done', maxlength: '255'});
  let fin = false;
  const end = ok => { if (fin || tok !== edTok) return; fin = true; done(ok, inp.value.trim()); };
  inp.addEventListener('keydown', ev => {
    if (ev.key === 'Enter') { ev.preventDefault(); end(true); }
    else if (ev.key === 'Escape') { ev.preventDefault(); ev.stopPropagation(); end(false); }
  });
  inp.addEventListener('blur', () => { if (document.hasFocus()) end(true); });
  inp.addEventListener('input', () => { S.editValue = inp.value; });
  S.focusEd = {inp, stem};
  return inp;
}

function uniqueName(base) {
  const have = new Set(S.entries.map(e => e.name));
  if (!have.has(base)) return base;
  for (let i = 2; ; i++) if (!have.has(base + ' ' + i)) return base + ' ' + i;
}

function createRow() {
  const inp = editor(S.editValue != null ? S.editValue : uniqueName(t('newFolder')), false, (ok, v) => {
    S.creating = false; S.editValue = null;
    renderList(true);
    if (ok && v) doMkdir(v);
  });
  return h('div', {class: 'row dir edit'}, h('span', {class: 'ck'}), h('span', {class: 'fi'}, I('dir', 22)), h('span', {class: 'nm'}, inp), h('span', {class: 'sz'}), h('span', {class: 'mt'}));
}

function startCreate() {
  S.creating = true; S.editing = null; S.editValue = null; S.open = null;
  window.scrollTo(0, 0);
  renderList(true);
}
function startRename(name) {
  S.editing = name; S.creating = false; S.editValue = null; S.open = null;
  renderList(true);
}

const badName = n => n === '.' || n === '..' || /[/\0]/.test(n);
const here = path => abs(S.path) === abs(path);

async function doMkdir(name) {
  const path = S.path.slice();
  const reopen = () => { if (here(path)) { S.creating = true; S.editValue = name; renderList(true); } };
  if (badName(name)) { toast(t('nameBad'), true); return reopen(); }
  try {
    await api('POST', '/api/mkdir', {path: abs(path, name)});
    flash(name);
    toast(t('created', {name}));
    if (here(path)) loadList();
  } catch (e) {
    if (handled(e)) return;
    toast(errText(e), true);
    if (e.code === 'exists' || e.code === 'name' || e.code === 'invalid') reopen();
  }
}

async function doRename(old, name) {
  const path = S.path.slice();
  const reopen = () => { if (here(path)) { S.editing = old; S.editValue = name; renderList(true); } };
  if (badName(name)) { toast(t('nameBad'), true); return reopen(); }
  try {
    await api('POST', '/api/rename', {path: abs(path, old), name});
    if (S.sel.delete(old)) S.sel.add(name);
    flash(name);
    toast(t('renamed', {name}));
    if (here(path)) loadList();
  } catch (e) {
    if (handled(e)) return;
    toast(errText(e), true);
    if (e.code === 'exists' || e.code === 'name' || e.code === 'invalid') reopen();
  }
}

async function confirmDelete(names) {
  if (!names.length) return;
  const path = S.path.slice();
  const ok = await confirm2(names.length === 1 ? t('delOne', {name: names[0]}) : t('delMany', {n: names.length}), t('delBody'), t('delete'), 'danger');
  if (!ok) return;
  try {
    await api('POST', '/api/delete', {paths: names.map(n => abs(path, n))});
    names.forEach(n => S.sel.delete(n));
    renderSelbar();
    toast(t('deleted', {n: names.length}));
  } catch (e) {
    if (handled(e)) return;
    toast(errText(e), true);
  }
  if (here(path)) loadList();
}

/* ---------- downloads ---------- */
function clickLink(href, name) {
  const a = h('a', {href, download: name || ''});
  a.style.display = 'none';
  document.body.append(a);
  a.click();
  a.remove();
}
function downloadSel() {
  const items = visible().filter(e => S.sel.has(e.name) && !e.special);
  if (!items.length) return;
  if (items.length === 1 && !items[0].dir) return clickLink(fileUrl(items[0].name), items[0].name);
  const zip = items.length === 1 ? items[0].name : S.path.length ? S.path[S.path.length - 1] : 'gizlet';
  clickLink(zipUrl(items.map(e => e.name), zip), zip + '.zip');
}

/* ---------- uploads ---------- */
const ups = [];
let upSeq = 0, trayMin = false, tickT = 0, dupChain = Promise.resolve();
const ACTIVE = {queued: 1, starting: 1, asking: 1, uploading: 1, resuming: 1, using: 1};
const isActive = u => !!ACTIVE[u.state];
const isRunning = u => isActive(u) && u.state !== 'queued';
const destOf = u => abs(u.dir);

/* `then`: what to do with each file once it is on the handheld: 'gzl', 'sqfs' or 'gizlet'. */
function enqueue(list, base, then, replace) {
  list = list.filter(x => x.file && x.file.name !== '.DS_Store');
  if (!list.length) return;
  const batch = {dup: replace ? 'replace' : null, n: list.length};
  base = (base || S.path).slice();
  list.forEach(x => {
    const segs = base.concat(x.rel.split('/').filter(s => s && s !== '.' && s !== '..'));
    ups.push({id: ++upSeq, token: rid(), file: x.file, size: x.file.size, name: segs[segs.length - 1], dir: segs.slice(0, -1), path: abs(segs),
      state: 'queued', sent: 0, prog: 0, batch, samples: [], then});
  });
  trayMin = false;
  renderTray();
  pump();
}

function pump() {
  if (!S.ready) return;
  let n = ups.filter(u => isRunning(u) && u.state !== 'using').length;
  const next = [];
  for (const u of ups) {
    if (n >= PARALLEL) break;
    if (u.state === 'queued') { n++; u.state = 'starting'; next.push(u); }
  }
  next.forEach(run);
  if (ups.some(isActive) && !tickT) tickT = setInterval(tick, 400);
}

function askDup(u) {
  const p = dupChain.then(() => u.canceled ? {val: 'skip'} : u.batch.dup ? {val: u.batch.dup} : modal({
    title: t('dupTitle', {name: u.name}), body: t('dupBody', {dest: destOf(u)}), all: u.batch.n > 1, cancel: 'skip',
    buttons: [[t('skip'), 'skip'], [t('replace'), 'replace', 'pri']]
  }));
  dupChain = p.catch(noop);
  return p;
}

async function run(u) {
  u.state = 'starting';
  renderTray();
  try {
    let replace = u.batch.dup === 'replace', d;
    for (;;) {
      try {
        d = await api('POST', '/api/uploads', {path: u.path, size: u.size, replace, token: u.token});
        break;
      } catch (e) {
        if (u.canceled) return;
        if (handled(e)) { u.state = 'queued'; renderTray(); setTimeout(pump, 3000); return; }
        if (e.code === 'exists' && !replace) {
          u.state = 'asking'; renderTray();
          const r = await askDup(u);
          if (r.all) u.batch.dup = r.val;
          if (u.canceled) return;
          if (r.val === 'replace') { replace = true; u.state = 'starting'; renderTray(); continue; }
          u.state = 'skipped';
          return finish(u);
        }
        u.early = true;
        return fail(u, errText(e, u.size));
      }
    }
    if (u.canceled) { if (d.id) api('DELETE', '/api/uploads/' + enc(d.id), undefined, {quiet: true}).catch(noop); return; }
    u.sid = d.id;
    u.replace = replace;
    u.sent = u.prog = d.offset || 0;
    if (d.done) { u.sent = u.prog = u.size; return landedOk(u); }
    u.state = 'uploading'; u.samples = [];
    renderTray();
    await transfer(u);
  } catch (e) {
    if (!u.canceled && isActive(u)) fail(u, String((e && e.message) || e));
  }
}

async function transfer(u) {
  let stuck = 0;
  while (!u.canceled && u.sent < u.size) {
    const start = u.sent, end = Math.min(start + CHUNK, u.size);
    let r;
    try { r = await putChunk(u, start, end); }
    catch (e) {
      if (u.canceled) return;
      if (!(await recover(u))) return;
      continue;
    }
    if (u.canceled) return;
    const d = r.data || {};
    if (r.status >= 200 && r.status < 300) {
      u.sent = u.prog = typeof d.offset === 'number' ? d.offset : end;
      if (d.done) break;
      stuck = u.sent > start ? 0 : stuck + 1;
      if (stuck > 3) return fail(u, t('e_offset'));
    } else if (r.status === 409 && d.code === 'offset' && typeof d.offset === 'number') {
      u.sent = u.prog = d.offset;
      if (++stuck > 5) return fail(u, t('e_offset'));
    } else if (r.status === 404) {
      return fail(u, t('qGone'));
    } else {
      return fail(u, errText({status: r.status, code: d.code, body: d}, u.size));
    }
  }
  if (u.canceled) return;
  u.sent = u.prog = u.size;
  landedOk(u);
}

/* The file is on the handheld: done, or on to what it was uploaded for. */
async function landedOk(u) {
  if (!u.then) { u.state = 'done'; return finish(u); }
  u.state = 'using'; renderTray();
  try {
    const d = await act(u.then, u.path, u.name);
    u.state = 'done'; u.result = u.then === 'gzl' ? t('insDone', {updated: d.updated, name: d.name || u.name, version: d.version}) : (d.output || '').split('\n').pop();
  } catch (e) {
    u.state = 'failed'; u.reason = errText(e);
    if (u.then !== 'gzl') { SY[u.then === 'sqfs' ? 'runtime' : 'launcher'] = {ok: false, text: u.reason}; if (S.tab === 'system') renderSystem(); }
  }
  finish(u);
}

function putChunk(u, start, end) {
  return new Promise((resolve, reject) => {
    const x = new XMLHttpRequest();
    let timer = 0;
    const arm = ms => { clearTimeout(timer); timer = setTimeout(() => x.abort(), ms); };
    u.xhr = x;
    u.allSent = false;
    x.open('PUT', '/api/uploads/' + enc(u.sid));
    x.setRequestHeader('Content-Type', 'application/octet-stream');
    x.setRequestHeader('Content-Range', 'bytes ' + start + '-' + (end - 1) + '/' + u.size);
    x.setRequestHeader('X-Gizlet-Client', CLIENT);
    x.upload.onprogress = ev => { arm(30000); u.prog = start + ev.loaded; sample(u); };
    x.upload.onload = () => { arm(120000); if (end === u.size) u.allSent = true; };
    x.onload = () => {
      clearTimeout(timer); u.xhr = null;
      let data = null;
      try { data = JSON.parse(x.responseText); } catch (e) { /* not JSON */ }
      setOffline(false);
      resolve({status: x.status, data});
    };
    x.onerror = x.onabort = x.ontimeout = () => { clearTimeout(timer); u.xhr = null; reject(new NetError('upload')); };
    arm(30000);
    x.send(u.file.slice(start, end));
  });
}

/* After a dropped connection: wait 3 s, ask the handheld how much it has, go on from there. */
async function recover(u) {
  u.resumed = true;
  u.prog = u.sent;
  for (;;) {
    u.state = 'resuming'; u.checking = false; u.retryAt = Date.now() + 3000; u.samples = [];
    renderTray();
    await sleep(3000);
    if (u.canceled) return false;
    u.checking = true; renderTray();
    try {
      const d = await api('GET', '/api/uploads/' + enc(u.sid), undefined, {quiet: true});
      if (u.canceled) return false;
      u.sent = u.prog = typeof d.offset === 'number' ? d.offset : u.sent;
      u.state = 'uploading'; u.checking = false;
      renderTray();
      return true;
    } catch (e) {
      if (u.canceled) return false;
      if (e instanceof HttpError && e.status === 404) {
        /* A file of that name and size is this upload's only where none was there before: a replaced one may be the old file. */
        if (u.allSent && !u.replace && await landed(u)) { u.sent = u.prog = u.size; landedOk(u); }
        else fail(u, t('qGone'));
        return false;
      }
    }
  }
}

/* The last chunk went out but its answer was lost: did the file arrive? */
async function landed(u) {
  try {
    const d = await api('GET', '/api/list?path=' + enc(abs(u.dir)), undefined, {quiet: true});
    return (d.entries || []).some(e => e.name === u.name && !e.dir && e.size === u.size);
  } catch (e) { return false; }
}

function sample(u) {
  const now = Date.now(), s = u.samples;
  s.push([now, u.prog]);
  while (s.length > 2 && now - s[0][0] > 5000) s.shift();
}
function speedOf(u) {
  const s = u.samples;
  if (s.length < 2) return 0;
  const dt = (s[s.length - 1][0] - s[0][0]) / 1000;
  return dt >= 0.8 ? Math.max(0, (s[s.length - 1][1] - s[0][1]) / dt) : 0;
}

function fail(u, reason) { u.state = 'failed'; u.reason = reason; finish(u); }

function finish(u) {
  u.xhr = null;
  u.endAt = Date.now();
  if (u.state === 'done' && !u.then && S.tab === 'files') {
    const cur = abs(S.path), dir = abs(u.dir);
    if (dir === cur) { flash(u.name); reloadSoon(); }
    else if (cur === '/' || dir.indexOf(cur + '/') === 0) { flash(u.dir[S.path.length]); reloadSoon(); }
  }
  if (u.state === 'done' && u.result) toast(u.result);
  if (u.state === 'failed' && u.then) toast(u.name + ': ' + u.reason, true);
  renderTray();
  pump();
}

function cancelUp(u) {
  if (!isActive(u) || u.state === 'using') return;
  u.canceled = true;
  if (u.xhr) u.xhr.abort();
  u.state = 'canceled';
  if (u.sid) api('DELETE', '/api/uploads/' + enc(u.sid), undefined, {quiet: true}).catch(noop);
  finish(u);
}

/* ---------- the upload tray ---------- */
function tick() {
  if (!ups.some(isActive)) { clearInterval(tickT); tickT = 0; }
  ups.forEach(u => { if (u.el && (u.state === 'uploading' || u.state === 'resuming')) updItem(u); });
  updHead();
}

function trayItem(u) {
  const el = {cache: {}};
  el.right = h('span', {class: 'tr'});
  el.bar = h('i');
  el.msg = h('div', {class: 'msg'});
  el.x = h('button', {type: 'button', class: 'tx', title: t('cancelUp'), 'aria-label': t('cancelUp'), onclick: () => cancelUp(u)}, I('x', 15));
  el.li = h('li', null, h('div', {class: 'tn'}, h('b', {title: u.path}, u.name), el.right, el.x), h('div', {class: 'pb'}, el.bar), el.msg);
  return el;
}

function setOnce(el, key, prop, val) {
  if (el.cache[key] === val) return;
  el.cache[key] = val;
  prop(val);
}

const THEN = {gzl: 'thenInstall', sqfs: 'thenRuntime', gizlet: 'thenLauncher'};
function updItem(u) {
  const el = u.el, st = u.state, dest = destOf(u);
  let right = fmt(u.size), msg = '';
  const then = u.then ? ' · ' + t('qThen', {what: t(THEN[u.then])}) : '';
  if (st === 'queued') msg = t('qQueued') + ' · ' + t('qTo', {dest}) + then;
  else if (st === 'starting') msg = t('qStarting');
  else if (st === 'asking') msg = t('qAsking');
  else if (st === 'using') msg = t(u.then === 'gzl' ? 'installing' : 'working');
  else if (st === 'uploading' || st === 'resuming') {
    right = fmt(u.prog, true) + ' / ' + fmt(u.size, true);
    if (st === 'resuming') msg = u.checking ? t('qChecking') : t('qResume', {n: Math.max(1, Math.ceil((u.retryAt - Date.now()) / 1000)), at: fmt(u.sent, true)});
    else {
      const sp = speedOf(u);
      msg = (sp > 0 ? t('qSpeed', {s: fmt(Math.round(sp)), eta: eta((u.size - u.prog) / sp)}) + ' · ' : '') + t('qTo', {dest}) + then;
    }
  } else if (st === 'done') msg = u.result || t('qDone', {dest}) + (u.resumed ? t('qResumed') : '');
  else if (st === 'skipped') msg = t('qSkipped');
  else if (st === 'failed') msg = t(u.early ? 'qNotStarted' : 'qFailed', {r: u.reason});
  else if (st === 'canceled') msg = t('qCanceled');
  const pct = st === 'done' || st === 'using' ? 100 : u.size ? Math.min(100, u.prog / u.size * 100) : 0;
  setOnce(el, 'cls', v => { el.li.className = v; }, st);
  setOnce(el, 'right', v => { el.right.textContent = v; }, right);
  setOnce(el, 'msg', v => { el.msg.textContent = v; }, msg);
  setOnce(el, 'pct', v => { el.bar.style.width = v + '%'; }, pct.toFixed(1));
  setOnce(el, 'x', v => { el.x.hidden = v; }, !isActive(u) || st === 'using');
}

function updHead() {
  const act = ups.filter(isActive), failed = ups.filter(u => u.state === 'failed').length;
  let total = 0, done = 0;
  act.forEach(u => { total += u.size; done += u.prog; });
  const pct = total ? Math.min(100, done / total * 100) : 0;
  $('trayTitle').textContent = act.length ? t('upActive', {n: act.length}) + (total ? ' · ' + Math.floor(pct) + '%' : '')
    : failed ? t('upFail', {n: failed}) : t('upDone');
  $('trayPb').hidden = !act.length;
  $('trayPb').firstChild.style.width = pct.toFixed(1) + '%';
  $('trayClr').hidden = !ups.some(u => !isActive(u));
}

function renderTray() {
  const tray = $('tray'), ul = $('trayList');
  tray.hidden = !ups.length;
  if (ups.length) {
    const rank = u => (isRunning(u) ? 0 : u.state === 'queued' ? 1 : 2);
    const order = ups.slice().sort((a, b) => rank(a) - rank(b) || (rank(a) === 2 ? b.endAt - a.endAt : a.id - b.id));
    order.forEach((u, i) => {
      if (!u.el) u.el = trayItem(u);
      updItem(u);
      const at = ul.children[i];
      if (at !== u.el.li) ul.insertBefore(u.el.li, at || null);
    });
    while (ul.children.length > order.length) ul.removeChild(ul.lastChild);
    updHead();
    tray.classList.toggle('min', trayMin);
    $('trayTg').setAttribute('aria-expanded', String(!trayMin));
  }
  layoutBottom();
}

function layoutBottom() {
  const tray = $('tray'), sb = $('selbar'), st = document.documentElement.style;
  const th = tray.hidden ? 0 : tray.offsetHeight;
  const lift = th && innerWidth < 1340 ? th + 10 : 0;
  st.setProperty('--lift', lift + 'px');
  st.setProperty('--pad', Math.max(th, sb.hidden ? 0 : sb.offsetHeight + lift) + 'px');
}

/* ---------- programs ---------- */
const P = {list: null, problem: '', busy: {}, seq: 0};
const uploadsSegs = () => segsOf(S.uploads);

async function loadApps() {
  const seq = ++P.seq;
  if (!P.list) renderApps();
  try {
    const d = await api('GET', '/api/apps', undefined, {quiet: true});
    if (seq !== P.seq) return;
    P.list = Array.isArray(d.programs) ? d.programs : [];
    P.problem = d.services_problem || '';
    renderApps();
    if (S.tab === 'logs') renderUnits();
  } catch (e) {
    if (!handled(e)) toast(errText(e), true);
  }
}

function installFiles(files) {
  const good = [];
  files.forEach(f => { if (/\.gzl$/i.test(f.name)) good.push({file: f, rel: f.name}); else toast(t('notGzl', {name: f.name}), true); });
  /* Each in a folder of its own, so two packages of one name never take each other's place. */
  good.forEach(g => enqueue([g], uploadsSegs().concat([rid()]), 'gzl', true));
}

function tile(p) {
  const c = /^#[0-9a-f]{3,8}$/i.test(p.color || '') ? p.color : p.kind === 'service' ? '#5b4bb7' : '#3563e9';
  return h('span', {class: 'tile', style: 'background:' + c}, (p.name || p.id || '?').trim().charAt(0).toUpperCase());
}

function sw(label, on, busy, fn) {
  const inp = h('input', {type: 'checkbox', disabled: busy});
  inp.checked = !!on;
  inp.addEventListener('change', () => fn(inp.checked));
  return h('label', {class: 'sw' + (busy ? ' busy' : '')}, inp, h('span', {class: 'swt'}), label);
}

function renderApps() {
  const box = $('aList');
  box.textContent = '';
  if (!P.list) { box.append(h('div', {class: 'empty'}, h('span', {class: 'spin big'}))); return; }
  const games = P.list.filter(p => p.kind !== 'service'), svcs = P.list.filter(p => p.kind === 'service');
  if (!P.list.length) box.append(h('div', {class: 'empty'}, I('pkg', 48), h('b', null, t('noPrograms'))));
  const group = (title, list) => { if (list.length) box.append(h('h3', {class: 'agroup'}, title + ' · ' + list.length), ...list.map(prog)); };
  group(t('gGames'), games);
  group(t('gServices'), svcs);
  if (P.problem) box.append(h('p', {class: 'aprob'}, P.problem));
}

function prog(p) {
  const busy = P.busy[p.id];
  const kind = p.kind === 'game' ? t('kGame') : p.kind === 'service' ? t('kService') : t('kApp');
  const meta = [p.id, p.version, fmt(p.size), p.source ? p.source.replace(/^github\.com\//, '') : t('fromFile')].filter(Boolean).join(' · ');
  const ctl = h('div', {class: 'actl'});
  if (p.kind === 'service') {
    ctl.append(
      sw(t('run'), p.running, !!busy, on => svc(p, on ? 'start' : 'stop')),
      sw(t('boot'), p.boot, !!busy, on => svc(p, on ? 'enable' : 'disable')),
      h('button', {type: 'button', class: 'fbtn sm', onclick: () => { L_.unit = p.unit; showTab('logs'); }}, I('log', 15), t('logs')));
  } else {
    ctl.append(h('button', {type: 'button', class: 'fbtn sm', disabled: !!busy, onclick: () => openOn(p)}, I('play', 15), t('openOn')));
  }
  ctl.append(h('button', {type: 'button', class: 'fbtn sm dgo', disabled: !!busy, onclick: () => uninstall(p)}, busy === 'uninstall' ? h('span', {class: 'spin'}) : I('trash', 15), t('uninstall')));
  return h('div', {class: 'aprog'}, tile(p),
    h('div', {class: 'ainfo'}, h('div', {class: 'aname'}, h('b', null, p.name || p.id), h('span', {class: 'kind k-' + p.kind}, kind),
      p.kind === 'service' && p.state ? h('span', {class: 'astate' + (p.running ? ' on' : '')}, p.state) : null),
      h('div', {class: 'ameta', title: meta}, meta)),
    ctl);
}

async function svc(p, op) {
  P.busy[p.id] = op; renderApps();
  try {
    const d = await api('POST', '/api/services/' + enc(p.id) + '/' + op);
    Object.assign(p, {running: d.running, boot: d.boot, state: d.state});
    toast(t(op === 'start' ? 'started' : op === 'stop' ? 'stopped' : op === 'enable' ? 'bootOn' : 'bootOff', {name: p.name}));
  } catch (e) { if (!handled(e)) toast(errText(e), true); }
  delete P.busy[p.id];
  renderApps();
  loadApps();
}

async function openOn(p) {
  P.busy[p.id] = 'start'; renderApps();
  try { await api('POST', '/api/apps/' + enc(p.id) + '/start'); toast(t('opened', {name: p.name})); }
  catch (e) { if (!handled(e)) toast(errText(e), true); }
  delete P.busy[p.id];
  renderApps();
}

async function uninstall(p) {
  const ok = await confirm2(t('unOne', {name: p.name}), t(p.kind === 'service' ? 'unBodySvc' : 'unBody'), t('uninstall'), 'danger');
  if (!ok) return;
  P.busy[p.id] = 'uninstall'; renderApps();
  try { await api('POST', '/api/apps/' + enc(p.id) + '/uninstall'); toast(t('removed', {name: p.name})); }
  catch (e) { if (!handled(e)) toast(errText(e), true); }
  delete P.busy[p.id];
  loadApps();
}

/* ---------- system ---------- */
const SY = {runtime: null, launcher: null, diag: null, diagBusy: false, diagSaveBusy: false, diagErr: ''};

function card(title, ...kids) { return h('div', {class: 'scard'}, h('h3', null, title), kids); }
function wideCard(title, ...kids) { return h('div', {class: 'scard wide'}, h('h3', null, title), kids); }
function kv(rows) { return h('dl', {class: 'kv'}, rows.filter(r => r[1]).map(r => [h('dt', null, r[0]), h('dd', null, r[1])])); }
function stepBox(s) { return s ? h('pre', {class: 'steps' + (s.ok ? ' ok' : s.ok === false ? ' err' : '')}, s.text) : null; }

function renderSystem() {
  const box = $('sCards'), s = S.sys || {};
  box.textContent = '';
  const runtime = s.runtime === 'local' ? t('rLocal') : s.runtime;
  box.append(card(t('sVersions'), kv([[t('sBase'), s.base], [t('sLauncher'), s.launcher], [t('sRuntime'), runtime], [t('sChannel'), s.channel],
    [t('sHost'), S.device], [t('sModel'), s.model], [t('sKernel'), s.kernel]])));
  box.append(card(t('sStorage'), (s.storage || []).map(st => {
    const used = st.total ? Math.min(1, Math.max(0, (st.total - st.free) / st.total)) : 0;
    return h('div', {class: 'smeter'}, h('div', {class: 'smt'}, h('span', null, t(STORAGE_LABEL[st.id] || 'sData'), h('em', null, st.fs)), h('span', null, t('sFree', {free: fmt(st.free), total: fmt(st.total)}))),
      h('span', {class: 'meter' + (used > 0.9 ? ' hi' : '')}, h('i', {style: 'width:' + (used * 100).toFixed(1) + '%'})));
  })));
  const os = !!s.gizlet_os;
  const ds = SY.diag && SY.diag.summary;
  const ubootTxt = ds && ds.uboot_dtb ? (ds.uboot_dtb + ' (' + (ds.uboot_selection || '?') + ', hwrev=' + (ds.uboot_hwrev || '?') + ')') : null;
  box.append(wideCard(t('sDiagT'),
    h('p', null, t('sDiagB')),
    h('div', {class: 'sbtns'},
      h('button', {type: 'button', class: 'fbtn pri', disabled: SY.diagBusy, onclick: loadDiagnostics},
        SY.diagBusy ? h('span', {class: 'spin'}) : I('log', 16), SY.diagBusy ? t('diagLoading') : t('diagCollect')),
      h('button', {type: 'button', class: 'fbtn', disabled: !SY.diag || !SY.diag.text, onclick: copyDiagnostics}, t('diagCopy')),
      h('a', {class: 'fbtn', href: '/api/diagnostics?format=text&download=1', download: 'gizlet-diagnostics.txt'}, I('down', 16), t('diagDownload')),
      h('button', {type: 'button', class: 'fbtn', disabled: !os || SY.diagSaveBusy, title: os ? null : t('onlyOs'), onclick: saveDiagnosticsToCard},
        SY.diagSaveBusy ? h('span', {class: 'spin'}) : I('card', 16), SY.diagSaveBusy ? t('diagSaving') : t('diagSaveCard'))),
    SY.diagErr ? h('pre', {class: 'steps err'}, SY.diagErr) : null,
    ds ? h('div', {class: 'diag-sum'}, kv([
      [t('diagBoard'), (ds.dt_model || ds.board || '')],
      [t('diagUboot'), ubootTxt],
      [t('diagPanel'), ds.dsi_probe],
      [t('diagPmic'), ds.pmic_id],
      [t('diagSleep'), ds.sleep],
      [t('diagTime'), ds.captured_at_utc]
    ])) : null,
    SY.diag && SY.diag.text ? h('pre', {class: 'diag-pre'}, SY.diag.text) : null));
  box.append(card(t('sRuntimeT'), h('p', null, t('sRuntimeB')),
    h('button', {type: 'button', class: 'fbtn', disabled: !os, title: os ? null : t('onlyOs'), onclick: () => $('pickSqfs').click()}, I('up', 16), t('pickSqfs')), stepBox(SY.runtime)));
  box.append(card(t('sLauncherT'), h('p', null, t('sLauncherB')),
    h('button', {type: 'button', class: 'fbtn', disabled: !os, title: os ? null : t('onlyOs'), onclick: () => $('pickGizlet').click()}, I('up', 16), t('pickGizlet')), stepBox(SY.launcher)));
  box.append(card(t('sPowerT'), h('p', null, t('sPowerB')), h('div', {class: 'sbtns'},
    h('button', {type: 'button', class: 'fbtn', disabled: !os, onclick: restartLauncher}, t('restartL')),
    h('button', {type: 'button', class: 'fbtn dgo', disabled: !os, onclick: reboot}, t('reboot')))));
}

async function loadDiagnostics() {
  if (SY.diagBusy) return;
  SY.diagBusy = true; SY.diagErr = ''; renderSystem();
  try { SY.diag = await api('GET', '/api/diagnostics'); }
  catch (e) { if (!handled(e)) SY.diagErr = errText(e); }
  SY.diagBusy = false; renderSystem();
}

async function copyDiagnostics() {
  const text = SY.diag && SY.diag.text;
  if (!text) return;
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(text);
      toast(t('diagCopied'));
      return;
    }
  } catch (e) {}
  try {
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.setAttribute('readonly', '');
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand('copy');
    document.body.removeChild(ta);
    toast(t(ok ? 'diagCopied' : 'diagCopyFail'), !ok);
  } catch (e) {
    toast(t('diagCopyFail'), true);
  }
}

async function saveDiagnosticsToCard() {
  if (SY.diagSaveBusy) return;
  SY.diagSaveBusy = true; renderSystem();
  try {
    const res = await api('POST', '/api/diagnostics/save');
    const saved = res && res.saved;
    const p = (saved && (saved.boot_path || saved.data_path)) || 'diagnostics';
    toast(t('diagSaved', {path: p}));
  } catch (e) {
    if (!handled(e)) toast(errText(e), true);
  }
  SY.diagSaveBusy = false; renderSystem();
}

function systemFile(file, kind) {
  if (!file) return;
  const what = kind === 'sqfs' ? 'runtime' : 'launcher';
  SY[what] = {text: t('uploading', {name: file.name})};
  renderSystem();
  enqueue([{file, rel: file.name}], uploadsSegs().concat([rid()]), kind, true);
}

async function restartLauncher() {
  if (!(await confirm2(t('rlTitle'), t('rlBody'), t('restart')))) return;
  try { await api('POST', '/api/system/restart-launcher'); toast(t('rlDone')); setTimeout(() => start().catch(noop), 6000); }
  catch (e) { if (!handled(e)) toast(errText(e), true); }
}

async function reboot() {
  if (!(await confirm2(t('rbTitle'), t('rbBody'), t('restart'), 'danger'))) return;
  try {
    await api('POST', '/api/system/reboot');
    rebooting = true;
    setTimeout(() => setOffline(true, true), 1200);
  } catch (e) { if (!handled(e)) toast(errText(e), true); }
}

/* ---------- logs ---------- */
const L_ = {unit: '*', lines: [], paused: false, query: '', es: null, opened: 0, error: ''};

function units() {
  const list = [['*', t('lAll')], ['session', t('lSession')], ['gizlet-power.service', t('lPower')], ['gizlet-remote.service', t('lRemote')], ['gizlet-ai.service', t('lAi')]];
  (P.list || []).filter(p => p.kind === 'service' && p.unit).forEach(p => list.push([p.unit, t('lSvc', {name: p.name})]));
  if (!list.some(u => u[0] === L_.unit)) list.push([L_.unit, L_.unit]);
  return list;
}
function renderUnits() {
  const sel = $('lUnit');
  sel.textContent = '';
  units().forEach(u => sel.append(h('option', {value: u[0]}, u[1])));
  sel.value = L_.unit;
  $('lSave').href = '/api/logs?unit=' + enc(L_.unit) + '&download=1';
  $('lSave').setAttribute('download', (L_.unit === '*' ? 'journal' : L_.unit) + '.txt');
}

function logsOpen() {
  renderUnits();
  if (!P.list) loadApps();
  logsConnect();
  renderLogs();
}
function logsClose() { if (L_.es) { L_.es.close(); L_.es = null; } }
function logsConnect() {
  logsClose();
  L_.lines = []; L_.error = ''; L_.opened = 0;
  const es = new EventSource('/api/logs?unit=' + enc(L_.unit) + '&follow=1');
  L_.es = es;
  es.onopen = () => {
    /* A reconnect starts from the journal's last lines again. */
    if (L_.opened++) { L_.lines = []; renderLogs(); }
    renderLogState();
  };
  es.onmessage = ev => {
    let e;
    try { e = JSON.parse(ev.data); } catch (x) { return; }
    L_.lines.push(e);
    if (L_.lines.length > LOG_KEEP) L_.lines.splice(0, L_.lines.length - LOG_KEEP);
    if (!L_.paused) logsSoon();
  };
  es.onerror = () => {
    if (es.readyState === 2) {
      api('GET', '/api/logs?unit=' + enc(L_.unit) + '&lines=1', undefined, {quiet: true}).catch(e => { L_.error = errText(e); renderLogs(); });
    }
    renderLogState();
  };
  $('lOut').dataset.stick = '1';
}
let logT = 0;
function logsSoon() { if (!logT) logT = setTimeout(() => { logT = 0; renderLogs(); }, 120); }

function renderLogState() {
  const live = L_.es && L_.es.readyState === 1;
  $('lState').textContent = L_.paused ? t('lPaused') : live ? t('lLive') : '';
  $('lState').className = 'lstate' + (live && !L_.paused ? ' on' : '');
  $('lPause').textContent = L_.paused ? t('resume') : t('pause');
}

function renderLogs() {
  renderLogState();
  const out = $('lOut');
  const near = out.dataset.stick === '1' || out.scrollHeight - out.scrollTop - out.clientHeight < 60;
  const q = L_.query.toLowerCase();
  const shown = L_.lines.filter(l => !q || (l.m || '').toLowerCase().indexOf(q) >= 0 || (l.id || '').toLowerCase().indexOf(q) >= 0).slice(-LOG_SHOW);
  out.textContent = '';
  if (L_.error) { out.append(h('div', {class: 'lmsg err'}, t('lNoJournal', {msg: L_.error}))); return; }
  if (!shown.length) { out.append(h('div', {class: 'lmsg'}, L_.lines.length ? t('lNone') : t('lWait'))); return; }
  const frag = document.createDocumentFragment();
  shown.forEach(l => {
    const d = l.t ? new Date(l.t) : null;
    const msg = h('span', {class: 'm'});
    if (q) {
      let s = l.m || '', i;
      while ((i = s.toLowerCase().indexOf(q)) >= 0) { msg.append(s.slice(0, i), h('mark', null, s.slice(i, i + q.length))); s = s.slice(i + q.length); }
      msg.append(s);
    } else msg.textContent = l.m || '';
    frag.append(h('div', {class: 'll' + (l.p <= 3 ? ' e' : l.p === 4 ? ' w' : '')},
      h('span', {class: 't'}, d ? p2(d.getHours()) + ':' + p2(d.getMinutes()) + ':' + p2(d.getSeconds()) + ' ' : ''),
      h('span', {class: 'u'}, (l.id || '?') + (l.pid ? '[' + l.pid + ']' : '') + ' '), msg));
  });
  out.append(frag);
  if (near) { out.scrollTop = out.scrollHeight; out.dataset.stick = ''; }
}

/* ---------- drag and drop ---------- */
let dragDepth = 0;
const hasFiles = ev => { const ty = ev.dataTransfer && ev.dataTransfer.types; return !!ty && Array.prototype.indexOf.call(ty, 'Files') >= 0; };
const canDrop = () => S.ready && (S.tab === 'files' || S.tab === 'apps') && $('modal').hidden && $('offline').hidden;

function walk(entry, prefix, out) {
  if (entry.isFile) return new Promise(res => entry.file(f => { out.push({file: f, rel: prefix + entry.name}); res(); }, () => res()));
  if (!entry.isDirectory) return Promise.resolve();
  const reader = entry.createReader(), kids = [];
  return new Promise(res => {
    const next = () => reader.readEntries(async list => {
      if (list.length) { kids.push.apply(kids, list); return next(); }
      for (const k of kids) await walk(k, prefix + entry.name + '/', out);
      res();
    }, () => res());
    next();
  });
}

async function handleDrop(dt) {
  if (S.tab === 'apps') return installFiles(Array.from(dt.files || []));
  /* Where it was dropped, even if the page moves on while folders are read. */
  const base = S.path.slice();
  const out = [], entries = [], items = dt.items;
  if (items && items.length && typeof items[0].webkitGetAsEntry === 'function') {
    for (let i = 0; i < items.length; i++) {
      if (items[i].kind !== 'file') continue;
      const en = items[i].webkitGetAsEntry();
      if (en) entries.push(en);
      else { const f = items[i].getAsFile(); if (f) out.push({file: f, rel: f.name}); }
    }
  } else Array.prototype.forEach.call(dt.files || [], f => out.push({file: f, rel: f.name}));
  if (entries.some(e => e.isDirectory)) toast(t('reading'));
  for (const en of entries) await walk(en, '', out);
  enqueue(out, base);
}

/* ---------- screenshots ---------- */
const SH = { items: [], total: 0, filter: 'all', boxIdx: -1 };
const shotFileUrl = p => '/api/file?path=' + enc(p);

function filteredShots() {
  if (SH.filter === 'all') return SH.items;
  if (SH.filter === 'system') return SH.items.filter(x => x.source === 'system');
  return SH.items.filter(x => x.app_id === SH.filter);
}

async function loadShots() {
  try {
    const res = await api('GET', '/api/screenshots');
    SH.items = Array.isArray(res.items) ? res.items : [];
    SH.total = res.total_bytes || 0;
    renderShots();
  } catch (e) {
    if (!handled(e)) toast(errText(e), true);
  }
}

function renderShots() {
  const filters = $('shFilters'), grid = $('shGrid'), meta = $('shMeta');
  if (!filters || !grid) return;
  const appCounts = new Map();
  let sysCount = 0;
  SH.items.forEach(x => {
    if (x.source === 'system') sysCount++;
    const key = x.app_id || 'system';
    if (!appCounts.has(key)) appCounts.set(key, { id: key, name: x.app_name || key, n: 0 });
    appCounts.get(key).n++;
  });
  if (SH.filter !== 'all' && SH.filter !== 'system' && !appCounts.has(SH.filter)) SH.filter = 'all';

  filters.textContent = '';
  const addChip = (id, label) => filters.append(h('button', {
    type: 'button',
    class: 'shf' + (SH.filter === id ? ' on' : ''),
    onclick: () => { SH.filter = id; renderShots(); }
  }, label));
  addChip('all', t('shAll') + ' (' + SH.items.length + ')');
  if (sysCount) addChip('system', t('shSys') + ' (' + sysCount + ')');
  Array.from(appCounts.values()).sort((a, b) => b.n - a.n).forEach(a => {
    if (a.id !== 'system') addChip(a.id, a.name + ' (' + a.n + ')');
  });

  const shown = filteredShots();
  const shownBytes = shown.reduce((s, x) => s + (x.size || 0), 0);
  meta.textContent = shown.length ? t('shMeta', { n: shown.length, size: fmt(shownBytes, true) }) : '';
  $('shZip').disabled = shown.length === 0;

  grid.textContent = '';
  if (!shown.length) {
    grid.append(h('div', { class: 'empty' }, h('p', null, t('shEmpty'))));
    return;
  }
  shown.forEach((item, idx) => {
    const srcLabel = item.source === 'system' ? t('shSys') : t('shApp');
    const title = item.app_id === 'system' ? 'Gizlet OS' : (item.app_name || item.app_id);
    const info = item.width + '×' + item.height + ' · ' + fmt(item.size);
    grid.append(h('div', { class: 'shcard', onclick: () => openShotBox(idx) },
      h('img', { src: shotFileUrl(item.path), loading: 'lazy', alt: title }),
      h('span', { class: 'shbadge' }, srcLabel),
      h('div', { class: 'shcap' }, h('b', null, title), h('small', null, info))));
  });
}

function openShotBox(idx) {
  const shown = filteredShots();
  if (!shown.length) return;
  SH.boxIdx = ((idx % shown.length) + shown.length) % shown.length;
  const item = shown[SH.boxIdx];
  const title = item.app_id === 'system' ? 'Gizlet OS' : (item.app_name || item.app_id);
  const url = shotFileUrl(item.path);
  $('shBoxName').textContent = title;
  $('shBoxInfo').textContent = item.width + '×' + item.height + ' · ' + fmt(item.size) + ' · ' + (SH.boxIdx + 1) + ' / ' + shown.length;
  $('shBoxImg').src = url;
  $('shBoxDl').href = url;
  $('shBoxDl').download = item.path.split('/').pop() || 'screenshot.png';
  $('shPrev').hidden = shown.length <= 1;
  $('shNext').hidden = shown.length <= 1;
  $('shBox').hidden = false;
}

function closeShotBox() {
  SH.boxIdx = -1;
  $('shBox').hidden = true;
  $('shBoxImg').removeAttribute('src');
}

async function captureShotNow() {
  const btn = $('shCap');
  btn.disabled = true;
  try {
    await api('POST', '/api/screenshots/capture', {});
    toast(t('shCaptured'));
    await loadShots();
  } catch (e) {
    if (!handled(e)) toast(t('shCapErr', { msg: e.message || String(e) }), true);
  } finally {
    btn.disabled = false;
  }
}

function downloadAllShots() {
  const shown = filteredShots();
  if (!shown.length) return;
  const href = '/api/zip?' + shown.map(x => 'p=' + enc(x.path)).join('&') + '&name=' + enc('screenshots');
  clickLink(href, 'screenshots.zip');
}

async function deleteActiveShot() {
  const shown = filteredShots();
  const item = shown[SH.boxIdx];
  if (!item) return;
  const name = item.path.split('/').pop() || item.path;
  const ok = await confirm2(t('delOne', { name }), t('delBody'), t('delete'), 'danger');
  if (!ok) return;
  try {
    await api('POST', '/api/delete', { paths: [item.path] });
    toast(t('deleted', { n: 1 }));
    closeShotBox();
    await loadShots();
  } catch (e) {
    if (!handled(e)) toast(errText(e), true);
  }
}

/* ---------- start ---------- */
function init() {
  document.documentElement.lang = ZH ? 'zh-CN' : 'en';
  document.title = t('title');
  document.querySelectorAll('[data-t]').forEach(el => { el.textContent = t(el.getAttribute('data-t')); });
  document.querySelectorAll('[data-ta]').forEach(el => { const s = t(el.getAttribute('data-ta')); el.setAttribute('aria-label', s); el.title = s; });
  document.querySelectorAll('[data-i]').forEach(el => { el.innerHTML = svgStr(el.getAttribute('data-i'), +el.getAttribute('data-s') || 18); });
  if (!('webkitdirectory' in document.createElement('input'))) $('btnDir').hidden = true;
  $('showHidden').checked = S.hidden;
  $('lFind').placeholder = t('search');

  document.querySelectorAll('#tabs button').forEach(b => { b.onclick = () => showTab(b.getAttribute('data-tab')); });
  $('retry').onclick = () => retry(false);
  $('acct').onclick = ev => { ev.stopPropagation(); toggleMenu(); };
  $('amOut').onclick = disconnectBrowser;
  document.addEventListener('click', ev => { if (!$('amenu').hidden && !$('amenu').contains(ev.target)) toggleMenu(false); });
  document.addEventListener('keydown', ev => { if (ev.key === 'Escape' && !$('amenu').hidden) { toggleMenu(false); $('acct').focus(); } });
  $('btnFiles').onclick = () => $('pickFiles').click();
  $('btnDir').onclick = () => $('pickDir').click();
  $('btnMkdir').onclick = () => startCreate();
  $('btnGo').onclick = () => editPath($('pathIn').hidden);
  $('crumbs').addEventListener('click', ev => { if (ev.target === $('crumbs')) editPath(true); });
  $('pathIn').addEventListener('keydown', ev => {
    if (ev.key === 'Enter') { ev.preventDefault(); submitPath(); }
    else if (ev.key === 'Escape') { ev.preventDefault(); editPath(false); }
  });
  $('pathIn').addEventListener('blur', () => setTimeout(() => { if (document.activeElement !== $('pathIn')) editPath(false); }, 150));
  $('btnUp').onclick = () => { if (S.path.length) go(S.path.slice(0, -1)); };
  $('pickFiles').onchange = ev => { const fs = Array.from(ev.target.files || []); ev.target.value = ''; enqueue(fs.map(f => ({file: f, rel: f.name}))); };
  $('pickDir').onchange = ev => { const fs = Array.from(ev.target.files || []); ev.target.value = ''; enqueue(fs.map(f => ({file: f, rel: f.webkitRelativePath || f.name}))); };
  $('pickGzl').onchange = ev => { const fs = Array.from(ev.target.files || []); ev.target.value = ''; installFiles(fs); };
  $('pickSqfs').onchange = ev => { const f = (ev.target.files || [])[0]; ev.target.value = ''; systemFile(f, 'sqfs'); };
  $('pickGizlet').onchange = ev => { const f = (ev.target.files || [])[0]; ev.target.value = ''; systemFile(f, 'gizlet'); };
  $('btnGzl').onclick = () => $('pickGzl').click();
  $('showHidden').onchange = ev => {
    S.hidden = ev.target.checked;
    store('gz.hidden', S.hidden ? '1' : '0');
    if (!S.hidden) S.sel.forEach(n => { if (n.charAt(0) === '.') S.sel.delete(n); });
    renderList();
  };
  $('selAll').onchange = ev => {
    if (ev.target.checked) visible().forEach(e => S.sel.add(e.name)); else S.sel.clear();
    renderList();
  };
  $('selDl').onclick = downloadSel;
  $('selRm').onclick = () => confirmDelete(visible().filter(e => S.sel.has(e.name)).map(e => e.name));
  $('selX').onclick = () => { S.sel.clear(); renderList(); };
  $('trayTg').onclick = () => { trayMin = !trayMin; renderTray(); };
  $('trayClr').onclick = () => {
    for (let i = ups.length - 1; i >= 0; i--) if (!isActive(ups[i])) { const u = ups.splice(i, 1)[0]; if (u.el) u.el.li.remove(); }
    renderTray();
  };
  $('lUnit').onchange = ev => { L_.unit = ev.target.value; renderUnits(); history.replaceState(null, '', '#/logs?unit=' + enc(L_.unit)); logsConnect(); renderLogs(); };
  $('lFind').oninput = ev => { L_.query = ev.target.value.trim(); $('lOut').dataset.stick = '1'; renderLogs(); };
  $('lPause').onclick = () => { L_.paused = !L_.paused; if (!L_.paused) $('lOut').dataset.stick = '1'; renderLogs(); };
  $('shCap').onclick = captureShotNow;
  $('shZip').onclick = downloadAllShots;
  $('shRef').onclick = loadShots;
  $('shBoxX').onclick = closeShotBox;
  $('shPrev').onclick = () => openShotBox(SH.boxIdx - 1);
  $('shNext').onclick = () => openShotBox(SH.boxIdx + 1);
  $('shBoxRm').onclick = deleteActiveShot;
  $('shBox').onclick = ev => { if (ev.target === $('shBox')) closeShotBox(); };

  document.addEventListener('keydown', ev => {
    if (!$('shBox').hidden) {
      if (ev.key === 'Escape') closeShotBox();
      else if (ev.key === 'ArrowLeft') openShotBox(SH.boxIdx - 1);
      else if (ev.key === 'ArrowRight') openShotBox(SH.boxIdx + 1);
      return;
    }
    if (ev.key !== 'Escape' || !$('modal').hidden || S.tab !== 'files') return;
    if (S.open != null) toggleOpen(S.open);
    else if (S.sel.size) { S.sel.clear(); renderList(); }
  });
  document.addEventListener('dragenter', ev => {
    if (!hasFiles(ev)) return;
    ev.preventDefault();
    if (!canDrop()) return;
    dragDepth++;
    $('dropTo').textContent = S.tab === 'apps' ? t('dropInstall') : t('drop', {dest: abs(S.path)});
    $('dropHint').textContent = S.tab === 'apps' ? t('dropInstallHint') : t('dropHint');
    $('drop').hidden = false;
    $('aDrop').classList.toggle('hot', S.tab === 'apps');
  });
  document.addEventListener('dragover', ev => {
    if (!hasFiles(ev)) return;
    ev.preventDefault();
    ev.dataTransfer.dropEffect = canDrop() ? 'copy' : 'none';
  });
  document.addEventListener('dragleave', ev => {
    if (!hasFiles(ev)) return;
    dragDepth = Math.max(0, dragDepth - 1);
    if (!dragDepth) { $('drop').hidden = true; $('aDrop').classList.remove('hot'); }
  });
  document.addEventListener('drop', ev => {
    if (!hasFiles(ev)) return;
    ev.preventDefault();
    dragDepth = 0;
    $('drop').hidden = true; $('aDrop').classList.remove('hot');
    if (canDrop()) handleDrop(ev.dataTransfer);
  });
  window.addEventListener('popstate', () => { if (S.ready) route('none'); });
  window.addEventListener('resize', layoutBottom);
  window.addEventListener('beforeunload', ev => {
    if (!ups.some(isActive)) return;
    ev.preventDefault();
    ev.returnValue = '';
    return '';
  });
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState !== 'visible' || !S.ready) return;
    if (S.tab === 'files') loadList(true);
    if (S.tab === 'screenshots') loadShots();
    if (S.tab === 'apps') loadApps();
  });

  start().catch(e => { if (!(e instanceof NetError)) toast(errText(e), true); });
}

init();
})();
