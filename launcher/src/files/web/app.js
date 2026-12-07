/* Gizlet Wi-Fi Transfer: the browser side of `gizlet files serve`.
   Plain JavaScript for iOS Safari 14+ and Chrome 80+; no dependencies, no build step. */
(() => {
'use strict';

const KB = 1024, MB = KB * KB, CHUNK = 8 * MB, PARALLEL = 2;
const NAVLANG = navigator.language || 'en';
const ZH = /^zh/i.test(NAVLANG);
const LOC = ZH || /^en/i.test(NAVLANG) ? NAVLANG : 'en-US';
const pl = (n, w) => n + ' ' + (n === 1 ? w : w === 'try' ? 'tries' : w + 's');

/* ---------- every string on the page ---------- */
const STR = {
  zh: {
    title: '无线传输', home: '主文件夹', tf2: 'TF2 卡', connected: '已连接',
    whose: v => v.p + (/[\u3400-\u9fff]$/.test(v.p) ? '' : ' ') + '的主文件夹' + (v.tf2 ? '和 TF2 卡' : ''),
    freeOf: '剩余 {f}，共 {t}', maxFile: '单个文件最大 {v}',
    sideHint: '网页只能看到这两个地方。掌机上离开「无线传输」页面后，这里就连不上了。',
    newFolder: '新建文件夹', uploadFolder: '上传文件夹', upload: '上传', up: '上一级', showHidden: '显示隐藏文件', selectAll: '全选',
    count: v => (v.d || v.f ? v.d + ' 个文件夹，' + v.f + ' 个文件' : '') + (v.h ? (v.d || v.f ? '，另有 ' : '') + v.h + ' 个隐藏项' : ''),
    items: '{n} 项', empty: '这个文件夹是空的', emptyDrop: '点「上传」，或者把文件、文件夹拖进来。', emptyTap: '点「上传」把文件传到这里。',
    onlyHidden: '这里只有隐藏文件，勾选「显示隐藏文件」可以看到。', today: '今天', yesterday: '昨天',
    open: '打开', download: '下载', rename: '重命名', delete: '删除', cancel: '取消', more: '更多操作', select: '选择 {name}', newName: '新名字',
    selected: '已选 {n} 项', clearSel: '取消选择',
    install: '在掌机上安装', ins_confirm: '等掌机上确认…', ins_installing: '安装中…', ins_done: '已安装', ins_declined: '掌机上选了不装', ins_rejected: '没有安装',
    insAsk: '掌机上弹出了确认框，在掌机上按 A 安装', insDone: '{name} 已装好', insDeclined: '掌机上选了不装 {name}', insRejected: '没有安装：{msg}',
    created: '已新建 {name}', renamed: '已改名为 {name}', deleted: '已删除 {n} 项',
    delOne: '删除「{name}」？', delMany: '删除 {n} 项？', delBody: '会直接从掌机上删除，不进回收站，不能撤销。文件夹连同里面的东西一起删。',
    nameBad: '名字里不能有 /，也不能是 . 或 ..',
    dupTitle: '已经有「{name}」', dupBody: '「{dest}」里已经有同名文件。替换会覆盖掌机上的那个文件。', dupAll: '其余同名文件也这样处理', replace: '替换', skip: '跳过',
    upActive: '正在上传 {n} 个文件', upDone: '上传完成', upFail: '上传结束，{n} 个没有传上去', clearDone: '清除已完成', cancelUp: '取消上传',
    qQueued: '排队中', qStarting: '正在开始…', qAsking: '等你选择替换还是跳过', qTo: '传到 {dest}', qSpeed: '{s}/s · 还要约 {eta}',
    qResume: '连接断了 · {n} 秒后从 {at} 继续', qChecking: '连接断了 · 正在问掌机收到了多少…', qWaitPair: '连接断了 · 重新连上掌机后继续',
    qDone: '已传到 {dest}', qResumed: '（断线后续传）', qSkipped: '已跳过：同名文件已存在', qNotStarted: '没有开始：{r}', qFailed: '失败：{r}',
    qGone: '掌机上的「无线传输」重新打开过，这次上传已经失效，请重新上传', qCanceled: '已取消',
    sec: '{n} 秒', min: '{n} 分钟', hr: v => v.h + ' 小时' + (v.m ? ' ' + v.m + ' 分' : ''),
    drop: '松手上传到 {dest}', dropHint: '文件和文件夹都可以', reading: '正在读取文件夹…',
    pairLead: '输入掌机屏幕上显示的 6 位访问码。', codeLabel: '访问码', connect: '连接', pairing: '正在连接…',
    pairHint: '用手机扫描掌机屏幕上的二维码，不用输码就能进入。',
    pairWrong: v => v.n == null ? '访问码不对。' : '访问码不对，还能再试 ' + v.n + ' 次。',
    pairReset: v => '输错太多次，掌机已经换了一个新的访问码。请等 ' + (v.s || 30) + ' 秒，再输入掌机屏幕上的新访问码。',
    pairWait: v => '输错太多次，请等 ' + (v.s || 30) + ' 秒再输入掌机屏幕上的访问码。也可以扫掌机屏幕上的二维码。',
    pairKey: '这个二维码已经失效。请扫描掌机屏幕上的新二维码，或者输入访问码。',
    pairLost: '连接已断开：掌机上按了 X 断开所有设备，或者「无线传输」重新打开过。请输入掌机屏幕上的访问码。',
    offTitle: '连不上掌机', offBody: '掌机上的「无线传输」已经关闭，或者这台设备和掌机不在同一个网络。请在掌机上重新打开「无线传输」，然后点重试。',
    offUploads: '没传完的文件会在连上后接着传。', offAuto: '连上后这里会自动消失。', retry: '重试', retrying: '正在重试…',
    cardGone: 'TF2 卡已经拔出', folderGone: '这个文件夹已经不在了',
    e_forbidden: '不允许访问这个位置', e_not_found: '找不到了，可能已经被移动或删除', e_exists: '已经有同名的文件或文件夹', e_space: '空间不够',
    e_spaceNeed: '空间不够：需要 {need}，剩余 {free}', e_too_large: '{place}是 {fs}，单个文件不能超过 {max}',
    e_name: '名字里有这个文件系统不允许的字符', e_nameFat: '名字里有 {fs} 不允许的字符：\\ : * ? " < > |',
    e_offset: '上传位置对不上', e_invalid: '请求无效', e_generic: '出错了（{status}）'
  },
  en: {
    title: 'Wi-Fi Transfer', home: 'Home folder', tf2: 'TF2 card', connected: 'Connected',
    whose: v => v.p + '’s home folder' + (v.tf2 ? ' and TF2 card' : ''),
    freeOf: '{f} free of {t}', maxFile: 'Single files up to {v}',
    sideHint: 'Only these two places are shared. This page stops working once you leave Wi-Fi Transfer on the handheld.',
    newFolder: 'New folder', uploadFolder: 'Upload folder', upload: 'Upload', up: 'Up one level', showHidden: 'Show hidden files', selectAll: 'Select all',
    count: v => [v.d || v.f ? pl(v.d, 'folder') + ', ' + pl(v.f, 'file') : '', v.h ? v.h + ' hidden' : ''].filter(Boolean).join(', '),
    items: v => pl(v.n, 'item'), empty: 'This folder is empty', emptyDrop: 'Click Upload, or drag files and folders here.', emptyTap: 'Tap Upload to put files here.',
    onlyHidden: 'Only hidden files here. Turn on “Show hidden files” to see them.', today: 'Today', yesterday: 'Yesterday',
    open: 'Open', download: 'Download', rename: 'Rename', delete: 'Delete', cancel: 'Cancel', more: 'More actions', select: 'Select {name}', newName: 'New name',
    selected: '{n} selected', clearSel: 'Clear selection',
    install: 'Install on handheld', ins_confirm: 'Confirm on the handheld…', ins_installing: 'Installing…', ins_done: 'Installed', ins_declined: 'Declined on the handheld', ins_rejected: 'Not installed',
    insAsk: 'The handheld is asking for confirmation: press A on it to install', insDone: '{name} is installed', insDeclined: '{name} was declined on the handheld', insRejected: 'Not installed: {msg}',
    created: 'Created {name}', renamed: 'Renamed to {name}', deleted: v => 'Deleted ' + pl(v.n, 'item'),
    delOne: 'Delete “{name}”?', delMany: 'Delete {n} items?', delBody: 'This deletes from the handheld right away: there is no trash and it can’t be undone. Folders are deleted with everything inside.',
    nameBad: 'Names can’t contain / or be . or ..',
    dupTitle: '“{name}” already exists', dupBody: '{dest} already has a file with this name. Replacing overwrites the file on the handheld.', dupAll: 'Do the same for the other files with the same name', replace: 'Replace', skip: 'Skip',
    upActive: v => 'Uploading ' + pl(v.n, 'file'), upDone: 'Uploads finished', upFail: v => 'Uploads finished, ' + v.n + ' not uploaded', clearDone: 'Clear finished', cancelUp: 'Cancel upload',
    qQueued: 'Queued', qStarting: 'Starting…', qAsking: 'Waiting for you: replace or skip', qTo: 'To {dest}', qSpeed: '{s}/s · about {eta} left',
    qResume: 'Connection lost · resuming from {at} in {n} s', qChecking: 'Connection lost · asking the handheld how much arrived…', qWaitPair: 'Connection lost · continues once you reconnect',
    qDone: 'Uploaded to {dest}', qResumed: ' (resumed after a dropout)', qSkipped: 'Skipped: a file with this name exists', qNotStarted: 'Not started: {r}', qFailed: 'Failed: {r}',
    qGone: 'Wi-Fi Transfer was reopened on the handheld, so this upload is gone. Upload it again.', qCanceled: 'Canceled',
    sec: '{n} s', min: '{n} min', hr: v => v.h + ' h' + (v.m ? ' ' + v.m + ' min' : ''),
    drop: 'Drop to upload to {dest}', dropHint: 'Files and folders both work', reading: 'Reading folders…',
    pairLead: 'Enter the 6-digit access code shown on the handheld’s screen.', codeLabel: 'Access code', connect: 'Connect', pairing: 'Connecting…',
    pairHint: 'Or scan the QR code on the handheld’s screen with your phone to skip the code.',
    pairWrong: v => v.n == null ? 'That code is wrong.' : 'That code is wrong. ' + pl(v.n, 'try') + ' left.',
    pairReset: v => 'Too many wrong tries, so the handheld now shows a new access code. Wait ' + (v.s || 30) + ' seconds, then enter the new code from its screen.',
    pairWait: v => 'Too many wrong tries. Wait ' + (v.s || 30) + ' seconds, then enter the code on the handheld’s screen, or scan its QR code.',
    pairKey: 'This QR code has expired. Scan the new one on the handheld’s screen, or enter the access code.',
    pairLost: 'You were disconnected: someone pressed X on the handheld, or Wi-Fi Transfer was reopened. Enter the code shown on its screen.',
    offTitle: 'Can’t reach the handheld', offBody: 'Wi-Fi Transfer on the handheld has closed, or this device isn’t on the same network. Open Wi-Fi Transfer on the handheld again, then retry.',
    offUploads: 'Unfinished uploads continue once it’s reachable.', offAuto: 'This goes away by itself once the handheld is reachable.', retry: 'Retry', retrying: 'Retrying…',
    cardGone: 'The TF2 card was removed', folderGone: 'This folder no longer exists',
    e_forbidden: 'That location isn’t allowed', e_not_found: 'Not found: it may have been moved or deleted', e_exists: 'Something with that name already exists', e_space: 'Not enough free space',
    e_spaceNeed: 'Not enough space: needs {need}, {free} free', e_too_large: 'The {place} is {fs}: single files can be at most {max}',
    e_name: 'The name has characters this file system doesn’t allow', e_nameFat: 'The name has characters {fs} doesn’t allow: \\ : * ? " < > |',
    e_offset: 'Upload position mismatch', e_invalid: 'Invalid request', e_generic: 'Something went wrong ({status})'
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
  wifi: '<path d="M4.5 9.8a11 11 0 0 1 15 0M7.6 13a6.6 6.6 0 0 1 8.8 0M10.6 16.2a2.3 2.3 0 0 1 2.8 0"/>',
  wifioff: '<path d="M4.5 9.8a11 11 0 0 1 15 0M7.6 13a6.6 6.6 0 0 1 8.8 0M10.6 16.2a2.3 2.3 0 0 1 2.8 0M4 4l16 16"/>',
  up: '<path d="M12 15V4M7.5 8.5 12 4l4.5 4.5M5 20h14"/>',
  down: '<path d="M12 4v11M7.5 10.5 12 15l4.5-4.5M5 20h14"/>',
  fnew: '<path d="M3.5 6.5h5.5l2 2h9.5v10h-17z"/><path d="M12 11.5v5M9.5 14h5"/>',
  fup: '<path d="M3.5 6.5h5.5l2 2h9.5v10h-17z"/><path d="M12 16.5v-5M9.8 13.7 12 11.5l2.2 2.2"/>',
  open: '<path d="M14 4h6v6M20 4l-8.5 8.5M18 14v5H5V6h5"/>',
  edit: '<path d="M4 20h4.5L19 9.5 14.5 5 4 15.5z"/><path d="M12.5 7l4.5 4.5"/>',
  trash: '<path d="M4.5 7h15M10 11v6M14 11v6M6.5 7l1 13h9l1-13M9.5 7V4h5v3"/>',
  more: '<path d="M5.5 12h.01M12 12h.01M18.5 12h.01" stroke-width="3.2"/>',
  x: '<path d="M6.5 6.5l11 11M17.5 6.5l-11 11"/>',
  chev: '<path d="M6 9.5l6 6 6-6"/>',
  back: '<path d="M14.5 5.5 8 12l6.5 6.5"/>',
  home: '<path d="M4 10.5 12 4l8 6.5V20h-5.5v-5.5h-5V20H4z"/>',
  card: '<path d="M8 3h8.5L19 5.5V20a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1V6z"/><path d="M9.5 6.5v3M12 6.5v3M14.5 6.5v3"/>',
  hh: '<rect x="5" y="2.5" width="14" height="19" rx="3"/><rect x="8" y="5.5" width="8" height="6" rx="1"/><path d="M9.5 15v3M8 16.5h3M15.5 16.5h.01"/>',
  qr: '<path d="M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h2v2h-2zM18 18h2v2h-2zM14 18h2M18 14h2"/>',
  check: '<path d="M5 12.5l4.5 4.5L19 7.5"/>'
};
const FD = (b, f, x) => '<path d="M6 2.5h8l4.5 4.5v14.5H6z" fill="' + b + '"/><path d="M14 2.5V7h4.5z" fill="' + f + '"/>' + (x || '');
const FILE = {
  dir: '<path d="M3 6.5A1.5 1.5 0 0 1 4.5 5h4.6l2 2h8.4A1.5 1.5 0 0 1 21 8.5v9a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z" fill="#7aa2ff"/><path d="M3 9h18v8.5a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z" fill="#94b5ff"/>',
  file: FD('#e2e6ee', '#c6ccd8'),
  gzl: '<rect x="3.5" y="3.5" width="17" height="17" rx="5" fill="#c8553d"/><path d="M8.5 12h7M12 8.5v7" stroke="#fff3e8" stroke-width="2.2" stroke-linecap="round"/>',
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
  ['txt', 'txt md log json ini cfg conf xml csv yaml yml toml'], ['pdf', 'pdf'], ['zip', 'zip 7z rar gz tgz xz bz2 tar zst'], ['gzl', 'gzl'],
  ['rom', 'gba gb gbc nes fds sfc smc md gen smd sms gg n64 z64 v64 nds iso cso pbp chd cue pce ws wsc ngp ngc lnx a26 a78 psx vb']
].forEach(([k, l]) => l.split(' ').forEach(x => { KIND[x] = k; }));
const extOf = n => { const i = n.lastIndexOf('.'); return i > 0 ? n.slice(i + 1).toLowerCase() : ''; };
const kindOf = n => KIND[extOf(n)] || 'file';
/* Opened inline in a new tab. Never html or svg: they would run as this origin. */
const INLINE = /^(mp3|m4a|aac|flac|wav|ogg|oga|opus|mp4|m4v|mov|webm|jpe?g|png|gif|webp|bmp|avif|heic|pdf|txt|log|md)$/;

/* ---------- helpers ---------- */
const $ = id => document.getElementById(id);
const enc = encodeURIComponent;
const noop = () => {};
const sleep = ms => new Promise(r => setTimeout(r, ms));
const join = (segs, name) => segs.concat(name == null ? [] : [name]).join('/');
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
  paired: false, device: '', profile: '', places: [],
  place: 'home', path: [], entries: [], loaded: false, seq: 0,
  sel: new Set(), hidden: store('gz.hidden') === '1',
  editing: null, creating: false, editValue: null, focusEd: null, dirty: false,
  open: null, installs: {}, flash: new Set()
};
const placeLabel = id => t(id === 'tf2' ? 'tf2' : 'home');
const placeOf = id => S.places.filter(p => p.id === id)[0];
const fileUrl = name => '/api/file?place=' + enc(S.place) + '&path=' + enc(join(S.path, name));
const zipUrl = (names, zip) => '/api/zip?place=' + enc(S.place) + names.map(n => '&p=' + enc(join(S.path, n))).join('') + '&name=' + enc(zip);
const hashFor = (place, path) => '#/' + [place].concat(path).map(enc).join('/');

/* ---------- talking to the handheld ---------- */
class HttpError extends Error {
  constructor(status, body) { super((body && body.message) || 'HTTP ' + status); this.status = status; this.body = body || {}; this.code = this.body.code; }
}
class NetError extends Error {}
const handled = e => e instanceof NetError || (e instanceof HttpError && e.status === 401);

async function api(method, url, body, o) {
  o = o || {};
  const init = {method, credentials: 'same-origin', headers: {}};
  if (body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body); }
  if (o.poll) init.headers['X-Gizlet-Poll'] = '1';
  let res, text;
  try { res = await fetch(url, init); text = await res.text(); }
  catch (e) { if (!o.quiet) setOffline(true); throw new NetError((e && e.message) || 'network'); }
  setOffline(false);
  let data = null;
  if (text) try { data = JSON.parse(text); } catch (e) { /* not JSON */ }
  if (res.status === 401 && !o.pair) { lostSession(); throw new HttpError(401, data); }
  if (!res.ok) throw new HttpError(res.status, data);
  return data || {};
}

const FATLIKE = /^(fat|vfat|fat12|fat16|fat32|exfat|msdos|ntfs)$/i;
function errText(e, placeId, size) {
  if (!e) return '';
  const c = e.code, p = placeOf(placeId || S.place) || {};
  if (c === 'too_large') return t('e_too_large', {place: placeLabel(p.id || placeId), fs: p.fs || 'FAT32', max: maxFmt(p.max_file || 4294967295)});
  if (c === 'space' && size != null && p.free != null && size > p.free) return t('e_spaceNeed', {need: fmt(size), free: fmt(p.free)});
  if (c === 'name' && FATLIKE.test(p.fs || '')) return t('e_nameFat', {fs: p.fs});
  if (c && L['e_' + c]) return t('e_' + c);
  if (e.body && e.body.message) return e.body.message;
  return t('e_generic', {status: e.status || '?'});
}

let toastT = 0;
function toast(msg, err) {
  const el = $('toast');
  el.textContent = msg;
  el.className = 'toast on' + (err ? ' err' : '');
  clearTimeout(toastT);
  toastT = setTimeout(() => { el.className = 'toast' + (err ? ' err' : ''); }, err ? 5000 : 2800);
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

/* ---------- pairing, session, reachability ---------- */
let pendingKey = null, pollT = 0, offT = 0, retrying = false;
const pairWaiters = [];
const waitPaired = () => (S.paired ? Promise.resolve() : new Promise(r => pairWaiters.push(r)));

async function start(poll) {
  let keyFailed = false;
  try {
    if (pendingKey) {
      try { await api('POST', '/api/pair', {key: pendingKey}, {pair: true}); }
      catch (e) { if (e instanceof NetError) return; keyFailed = true; }
      pendingKey = null;
    }
    await refreshPlaces(poll);
    if (!S.paired) enterApp(); else loadList(true);
  } catch (e) {
    if (keyFailed && e instanceof HttpError && e.status === 401) pairMsg(t('pairKey'), 'warn');
    else if (!handled(e)) toast(errText(e), true);
  }
}

function enterApp() {
  S.paired = true;
  document.body.classList.remove('pairing');
  $('boot').hidden = true; $('pair').hidden = true; $('app').hidden = false;
  clearInterval(pollT);
  pollT = setInterval(() => refreshPlaces(true).catch(noop), 20000);
  const l = parseHash();
  go(l.place, l.path, 'replace', true);
  pairWaiters.splice(0).forEach(f => f());
  renderTray();
  pump();
}

function lostSession() {
  const was = S.paired;
  S.paired = false;
  clearInterval(pollT);
  if (was || $('pair').hidden) showPair(was ? t('pairLost') : '', 'warn');
}

function showPair(msg, kind) {
  document.body.classList.add('pairing');
  $('boot').hidden = true; $('app').hidden = true; $('pair').hidden = false;
  document.title = (S.device ? S.device + ' · ' : '') + t('title');
  pairMsg(msg, kind);
  const c = $('code');
  c.disabled = false; $('pairBtn').disabled = false;
  if (!touchMode()) c.focus();
}

function pairMsg(msg, kind) {
  const m = $('pairMsg');
  m.textContent = msg || '';
  m.className = 'pmsg' + (kind ? ' ' + kind : '');
}

async function submitCode(ev) {
  if (ev) ev.preventDefault();
  const c = $('code'), btn = $('pairBtn'), code = c.value.replace(/\D/g, '');
  if (code.length !== 6) { shake(c); c.focus(); return; }
  if (btn.disabled) return;
  btn.disabled = true; c.disabled = true;
  pairMsg(t('pairing'));
  try {
    await api('POST', '/api/pair', {code}, {pair: true});
    c.value = '';
    pairMsg('');
    await start();
  } catch (e) {
    if (e instanceof NetError) { pairMsg(''); return; }
    if (e.code === 'pair_reset' || e.code === 'pair_wait') {
      c.value = '';
      pairMsg(t(e.code === 'pair_reset' ? 'pairReset' : 'pairWait', {s: e.body && e.body.retry_after}), 'warn');
    }
    else if (e.code === 'pair') { pairMsg(t('pairWrong', {n: e.body.tries_left}), 'err'); shake(c); }
    else pairMsg(errText(e), 'err');
  } finally {
    btn.disabled = false; c.disabled = false;
    if (!$('pair').hidden) { c.focus(); c.select(); }
  }
}
function shake(el) { el.classList.remove('bad'); void el.offsetWidth; el.classList.add('bad'); }

function setOffline(on) {
  const el = $('offline');
  if (on) $('offUp').hidden = !ups.some(isActive);
  if (on === !el.hidden) return;
  el.hidden = !on;
  if (on) $('boot').hidden = true;
  clearInterval(offT);
  offT = on ? setInterval(() => retry(true), 5000) : 0;
}
async function retry(auto) {
  if (retrying) return;
  retrying = true;
  const b = $('retry');
  if (!auto) { b.disabled = true; b.textContent = t('retrying'); }
  try { await start(true); await sleep(auto ? 0 : 400); }
  finally { retrying = false; b.disabled = false; b.textContent = t('retry'); }
}

/* ---------- places ---------- */
async function refreshPlaces(poll) {
  const d = await api('GET', '/api/places', undefined, {poll});
  S.device = d.device || S.device;
  S.profile = d.profile || '';
  S.places = Array.isArray(d.places) ? d.places : [];
  document.title = (S.device ? S.device + ' · ' : '') + t('title');
  if (S.paired && !placeOf(S.place)) {
    if (S.place === 'tf2') toast(t('cardGone'));
    go('home', [], 'replace');
  }
  renderHead();
  renderPlaces();
  return d;
}

function renderHead() {
  $('devName').textContent = S.device || 'Gizlet';
  $('devSub').textContent = S.profile ? t('whose', {p: S.profile, tf2: !!placeOf('tf2')}) : '';
}

function renderPlaces() {
  const side = $('side'), pills = $('pills'), info = $('pinfo');
  side.textContent = ''; pills.textContent = ''; info.textContent = '';
  S.places.forEach(p => {
    const on = p.id === S.place, lab = placeLabel(p.id);
    const used = p.total ? Math.min(1, Math.max(0, (p.total - p.free) / p.total)) : 0;
    const pick = () => { if (!on || S.path.length) go(p.id, []); };
    const meter = () => h('span', {class: 'meter' + (used > 0.9 ? ' hi' : '')}, h('i', {style: 'width:' + (used * 100).toFixed(1) + '%'}));
    const free = t('freeOf', {f: fmt(p.free), t: fmt(p.total)}), icon = p.id === 'tf2' ? 'card' : 'home';
    const max = p.max_file ? t('maxFile', {v: maxFmt(p.max_file)}) : '';
    side.append(h('button', {type: 'button', class: 'place' + (on ? ' on' : ''), 'aria-current': on ? 'true' : null, onclick: pick},
      I(icon, 20), h('span', {class: 'pl'}, h('b', null, lab, p.fs ? h('em', null, p.fs) : null), h('small', null, free), max ? h('small', null, max) : null, meter())));
    pills.append(h('button', {type: 'button', class: on ? 'on' : null, 'aria-pressed': String(on), onclick: pick}, I(icon, 16), lab));
    if (on) info.append(meter(), h('span', null, [p.fs, free, max].filter(Boolean).map((x, i) => [i ? ' · ' : '', h('b', null, x)])));
  });
}

/* ---------- navigation ---------- */
function parseHash() {
  const raw = location.hash.replace(/^#\/?/, '');
  if (!raw || /^k=/.test(raw)) return {place: 'home', path: []};
  const segs = raw.split('/').map(s => { try { return decodeURIComponent(s); } catch (e) { return s; } }).filter(Boolean);
  return {place: segs[0] || 'home', path: segs.slice(1)};
}

function go(place, path, how, force) {
  if (!placeOf(place)) { place = 'home'; path = []; }
  const same = place === S.place && path.join('/') === S.path.join('/');
  if (!same) {
    S.sel.clear(); S.editing = null; S.creating = false; S.editValue = null; S.open = null;
    S.entries = []; S.loaded = false;
  }
  S.place = place; S.path = path.slice();
  const url = hashFor(place, path);
  if (how === 'replace') history.replaceState(null, '', url);
  else if (how !== 'none' && !same) history.pushState(null, '', url);
  renderPlaces(); renderCrumbs();
  if (!same) { renderList(true); window.scrollTo(0, 0); }
  if (!same || force) loadList();
}

function renderCrumbs() {
  const c = $('crumbs'), segs = [placeLabel(S.place)].concat(S.path);
  c.textContent = '';
  segs.forEach((s, i) => {
    const last = i === segs.length - 1;
    if (i) c.append(h('span', {class: 'sep', 'aria-hidden': 'true'}, '/'));
    c.append(h('a', {href: hashFor(S.place, S.path.slice(0, i)), class: last ? 'cur' : null, 'aria-current': last ? 'page' : null,
      onclick: ev => { if (plainClick(ev)) { ev.preventDefault(); if (!last) go(S.place, S.path.slice(0, i)); } }}, s));
  });
  c.scrollLeft = c.scrollWidth;
  $('tools').classList.toggle('deep', S.path.length > 0);
  $('dropTo').textContent = t('drop', {dest: segs.join(' / ')});
}

/* ---------- listing ---------- */
async function loadList(quiet) {
  const seq = ++S.seq, place = S.place, path = S.path.slice();
  const slow = setTimeout(() => { if (seq === S.seq) $('app').classList.add('loading'); }, 250);
  try {
    const d = await api('GET', '/api/list?place=' + enc(place) + '&path=' + enc(path.join('/')), undefined, {poll: quiet});
    if (seq !== S.seq) return;
    S.entries = Array.isArray(d.entries) ? d.entries : [];
    S.loaded = true;
    S.sel.forEach(n => { if (!S.entries.some(e => e.name === n)) S.sel.delete(n); });
    renderList();
  } catch (e) {
    if (seq !== S.seq || handled(e)) return;
    if (e.code === 'not_found' || e.code === 'forbidden') {
      toast(e.code === 'not_found' ? t('folderGone') : errText(e), true);
      if (path.length) return go(place, path.slice(0, -1), 'replace');
      if (place !== 'home') return go('home', [], 'replace');
    } else toast(errText(e), true);
    S.loaded = true;
    renderList();
  } finally {
    clearTimeout(slow);
    if (seq === S.seq) $('app').classList.remove('loading');
  }
}

let soonT = 0;
const reloadSoon = () => { clearTimeout(soonT); soonT = setTimeout(() => { if (S.paired) loadList(true); }, 350); };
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
  const nd = items.filter(e => e.dir).length, hid = S.hidden ? 0 : S.entries.length - items.length;
  $('count').textContent = S.loaded ? t('count', {d: nd, f: items.length - nd, h: hid}) : '';
  const all = $('selAll'), n = items.filter(e => S.sel.has(e.name)).length;
  all.disabled = !items.length;
  all.checked = items.length > 0 && n === items.length;
  all.indeterminate = n > 0 && n < items.length;
}

function renderSelbar() {
  $('selbar').hidden = !S.sel.size;
  $('selCount').textContent = t('selected', {n: S.sel.size});
  layoutBottom();
}

const ab = (tag, icon, label, attrs) => h(tag, Object.assign({class: 'ab', title: label}, tag === 'button' ? {type: 'button'} : null, attrs),
  I(icon, 17), h('span', {class: 'al'}, label));

function row(e) {
  const name = e.name, sel = S.sel.has(name), kind = e.dir ? 'dir' : kindOf(name);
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
  const size = e.dir ? (e.items != null ? t('items', {n: e.items}) : '') : fmt(e.size);
  let nm;
  if (S.editing === name) {
    nm = h('span', {class: 'nm'}, editor(S.editValue != null ? S.editValue : name, !e.dir, (ok, v) => {
      S.editing = null; S.editValue = null;
      renderList(true);
      if (ok && v && v !== name) doRename(name, v);
    }));
  } else {
    const label = e.dir
      ? h('a', {class: 'nt', href: hashFor(S.place, S.path.concat(name)), title: name,
        onclick: ev => { if (plainClick(ev)) { ev.preventDefault(); go(S.place, S.path.concat(name)); } }}, name)
      : h('span', {class: 'nt', title: name}, name);
    nm = h('span', {class: 'nm'}, label, h('span', {class: 'meta'}, [size, tm[0]].filter(Boolean).join(' · ')), kind === 'gzl' ? insEls(name) : null);
  }
  const acts = h('span', {class: 'acts'});
  if (!e.dir && INLINE.test(extOf(name))) acts.append(ab('a', 'open', t('open'), {href: fileUrl(name) + '&inline=1', target: '_blank', rel: 'noopener'}));
  acts.append(
    ab('a', 'down', t('download'), {href: e.dir ? zipUrl([name], name) : fileUrl(name), download: e.dir ? name + '.zip' : name}),
    ab('button', 'edit', t('rename'), {onclick: () => startRename(name)}),
    ab('button', 'trash', t('delete'), {class: 'ab dg', onclick: () => confirmDelete([name])}));
  acts.addEventListener('click', ev => { if (ev.target.closest('a') && S.open === name) toggleOpen(name); });
  const more = h('button', {type: 'button', class: 'more', 'aria-label': t('more'), title: t('more'), 'aria-expanded': String(S.open === name), onclick: () => toggleOpen(name)}, I('more', 20));
  r.append(h('label', {class: 'ck'}, cb), h('span', {class: 'fi'}, I(kind, 22)), nm, h('span', {class: 'sz'}, size), h('span', {class: 'mt', title: tm[1]}, tm[0]), acts, more);
  r.addEventListener('click', ev => {
    if (S.editing === name || ev.target.closest('a,button,input,label')) return;
    if (e.dir) go(S.place, S.path.concat(name));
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
const here = (place, path) => S.place === place && S.path.join('/') === path.join('/');

async function doMkdir(name) {
  const place = S.place, path = S.path.slice();
  const reopen = () => { if (here(place, path)) { S.creating = true; S.editValue = name; renderList(true); } };
  if (badName(name)) { toast(t('nameBad'), true); return reopen(); }
  try {
    await api('POST', '/api/mkdir', {place, path: join(path, name)});
    flash(name);
    toast(t('created', {name}));
    if (here(place, path)) loadList();
  } catch (e) {
    if (handled(e)) return;
    toast(errText(e, place), true);
    if (e.code === 'exists' || e.code === 'name' || e.code === 'invalid') reopen();
  }
}

async function doRename(old, name) {
  const place = S.place, path = S.path.slice();
  const reopen = () => { if (here(place, path)) { S.editing = old; S.editValue = name; renderList(true); } };
  if (badName(name)) { toast(t('nameBad'), true); return reopen(); }
  try {
    await api('POST', '/api/rename', {place, path: join(path, old), name});
    if (S.sel.delete(old)) S.sel.add(name);
    const ko = place + '\n' + join(path, old);
    if (S.installs[ko]) { S.installs[place + '\n' + join(path, name)] = S.installs[ko]; delete S.installs[ko]; }
    flash(name);
    toast(t('renamed', {name}));
    if (here(place, path)) loadList();
  } catch (e) {
    if (handled(e)) return;
    toast(errText(e, place), true);
    if (e.code === 'exists' || e.code === 'name' || e.code === 'invalid') reopen();
  }
}

async function confirmDelete(names) {
  if (!names.length) return;
  const place = S.place, path = S.path.slice();
  const r = await modal({
    title: names.length === 1 ? t('delOne', {name: names[0]}) : t('delMany', {n: names.length}),
    body: t('delBody'), cancel: false,
    buttons: [[t('cancel'), false], [t('delete'), true, 'danger']]
  });
  if (!r.val) return;
  try {
    await api('POST', '/api/delete', {place, paths: names.map(n => join(path, n))});
    names.forEach(n => S.sel.delete(n));
    renderSelbar();
    toast(t('deleted', {n: names.length}));
  } catch (e) {
    if (handled(e)) return;
    toast(errText(e, place), true);
  }
  if (here(place, path)) loadList();
  refreshPlaces(true).catch(noop);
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
  const items = visible().filter(e => S.sel.has(e.name));
  if (!items.length) return;
  if (items.length === 1 && !items[0].dir) return clickLink(fileUrl(items[0].name), items[0].name);
  const zip = items.length === 1 ? items[0].name : S.path.length ? S.path[S.path.length - 1] : placeLabel(S.place);
  clickLink(zipUrl(items.map(e => e.name), zip), zip + '.zip');
}

/* ---------- installing .gzl ---------- */
function insEls(name) {
  const path = join(S.path, name), st = S.installs[S.place + '\n' + path], s = st && st.state;
  const busy = s === 'confirm' || s === 'installing';
  const place = S.place;
  const b = h('button', {type: 'button', class: 'ins' + (s === 'done' ? ' ok' : busy ? ' wait' : s ? ' err' : ''), disabled: busy, title: (st && st.message) || null,
    onclick: ev => { ev.stopPropagation(); install(place, path, name); }},
    busy ? h('span', {class: 'spin'}) : I(s === 'done' ? 'check' : 'hh', 15), s ? t('ins_' + s) : t('install'));
  return [b, s === 'rejected' && st.message ? h('small', {class: 'ins-msg', title: st.message}, st.message) : null];
}

async function install(place, path, name) {
  const k = place + '\n' + path, cur = S.installs[k];
  if (cur && (cur.state === 'confirm' || cur.state === 'installing')) return;
  S.installs[k] = {state: 'confirm'};
  renderList();
  try {
    const d = await api('POST', '/api/install', {place, path});
    S.installs[k] = {id: d.id, state: d.state || 'confirm'};
    toast(t('insAsk'));
    renderList();
    pollInstall(k, name);
  } catch (e) {
    delete S.installs[k];
    renderList();
    if (!handled(e)) toast(errText(e, place), true);
  }
}

function pollInstall(k, name) {
  setTimeout(async () => {
    const st = S.installs[k];
    if (!st || !st.id) return;
    try {
      const d = await api('GET', '/api/install/' + enc(st.id), undefined, {poll: true});
      if (S.installs[k] !== st) return;
      const prev = st.state;
      st.state = d.state || st.state;
      st.message = d.message || '';
      if (st.state !== prev) {
        renderList();
        if (st.state === 'done') toast(t('insDone', {name}));
        else if (st.state === 'declined') toast(t('insDeclined', {name}), true);
        else if (st.state === 'rejected') toast(t('insRejected', {msg: st.message || name}), true);
      }
      if (st.state === 'confirm' || st.state === 'installing') pollInstall(k, name);
    } catch (e) {
      if (e instanceof HttpError && e.status === 404) {
        st.state = 'rejected'; st.message = errText(e);
        renderList();
      } else pollInstall(k, name);
    }
  }, 1000);
}

/* ---------- uploads ---------- */
const ups = [];
let upSeq = 0, trayMin = false, tickT = 0, dupChain = Promise.resolve();
const ACTIVE = {queued: 1, starting: 1, asking: 1, uploading: 1, resuming: 1};
const isActive = u => !!ACTIVE[u.state];
const isRunning = u => isActive(u) && u.state !== 'queued';
const destOf = u => [placeLabel(u.place)].concat(u.dir).join(' / ');

function enqueue(list) {
  list = list.filter(x => x.file && x.file.name !== '.DS_Store');
  if (!list.length || !S.paired) return;
  const batch = {dup: null, n: list.length}, place = S.place, base = S.path.slice();
  list.forEach(x => {
    const segs = base.concat(x.rel.split('/').filter(s => s && s !== '.' && s !== '..'));
    ups.push({id: ++upSeq, file: x.file, size: x.file.size, name: segs[segs.length - 1], place, dir: segs.slice(0, -1), path: segs.join('/'),
      state: 'queued', sent: 0, prog: 0, batch, samples: []});
  });
  trayMin = false;
  renderTray();
  pump();
}

function pump() {
  if (!S.paired) return;
  let n = ups.filter(isRunning).length;
  const next = [];
  for (const u of ups) {
    if (n >= PARALLEL) break;
    if (u.state === 'queued') { n++; u.state = 'starting'; next.push(u); }
  }
  next.forEach(run);
  if (ups.some(isActive) && !tickT) tickT = setInterval(tick, 400);
}

function queuedInfo() {
  let files = 0, bytes = 0;
  ups.forEach(u => { if (u.state === 'queued') { files++; bytes += u.size; } });
  return {files, bytes};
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
    let replace = false, d;
    for (;;) {
      try {
        d = await api('POST', '/api/uploads', {place: u.place, path: u.path, size: u.size, replace, queued: queuedInfo()});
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
        if (e.code === 'space') await refreshPlaces(true).catch(noop);
        return fail(u, errText(e, u.place, u.size));
      }
    }
    if (u.canceled) { if (d.id) api('DELETE', '/api/uploads/' + enc(d.id), undefined, {quiet: true}).catch(noop); return; }
    u.sid = d.id;
    u.sent = u.prog = d.offset || 0;
    if (d.done) { u.sent = u.prog = u.size; u.state = 'done'; return finish(u); }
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
    } else if (r.status === 401) {
      lostSession();
      if (!(await recover(u))) return;
    } else if (r.status === 404) {
      return fail(u, t('qGone'));
    } else {
      return fail(u, errText({status: r.status, code: d.code, body: d}, u.place, u.size));
    }
  }
  if (u.canceled) return;
  u.sent = u.prog = u.size;
  u.state = 'done';
  finish(u);
}

function putChunk(u, start, end) {
  return new Promise((resolve, reject) => {
    const x = new XMLHttpRequest(), q = queuedInfo();
    let timer = 0;
    const arm = ms => { clearTimeout(timer); timer = setTimeout(() => x.abort(), ms); };
    u.xhr = x;
    u.allSent = false;
    x.open('PUT', '/api/uploads/' + enc(u.sid));
    x.setRequestHeader('Content-Type', 'application/octet-stream');
    x.setRequestHeader('Content-Range', 'bytes ' + start + '-' + (end - 1) + '/' + u.size);
    x.setRequestHeader('X-Gizlet-Queued', q.files + ' ' + q.bytes);
    x.upload.onprogress = ev => { arm(30000); u.prog = start + ev.loaded; sample(u); };
    x.upload.onload = () => { arm(120000); if (end === u.size) u.allSent = true; };
    x.onload = () => {
      clearTimeout(timer); u.xhr = null;
      let data = null;
      try { data = JSON.parse(x.responseText); } catch (e) { /* not JSON */ }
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
    if (!S.paired) {
      u.waitPair = true; renderTray();
      await waitPaired();
      u.waitPair = false;
      if (u.canceled) return false;
    }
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
        if (u.allSent && await landed(u)) { u.sent = u.prog = u.size; u.state = 'done'; finish(u); }
        else fail(u, t('qGone'));
        return false;
      }
    }
  }
}

/* The last chunk went out but its answer was lost: did the file arrive? */
async function landed(u) {
  try {
    const d = await api('GET', '/api/list?place=' + enc(u.place) + '&path=' + enc(u.dir.join('/')), undefined, {quiet: true});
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

let placesT = 0;
function finish(u) {
  u.xhr = null;
  u.endAt = Date.now();
  if (u.state === 'done' && u.place === S.place) {
    const cur = S.path.join('/'), dir = u.dir.join('/');
    if (dir === cur) { flash(u.name); reloadSoon(); }
    else if (!cur || dir.indexOf(cur + '/') === 0) { flash(u.dir[S.path.length]); reloadSoon(); }
  }
  if (u.state === 'done') { clearTimeout(placesT); placesT = setTimeout(() => { if (S.paired) refreshPlaces(true).catch(noop); }, 1500); }
  renderTray();
  pump();
}

function cancelUp(u) {
  if (!isActive(u)) return;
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
  el.li = h('li', null, h('div', {class: 'tn'}, h('b', {title: destOf(u) + ' / ' + u.name}, u.name), el.right, el.x), h('div', {class: 'pb'}, el.bar), el.msg);
  return el;
}

function setOnce(el, key, prop, val) {
  if (el.cache[key] === val) return;
  el.cache[key] = val;
  prop(val);
}

function updItem(u) {
  const el = u.el, st = u.state, dest = destOf(u);
  let right = fmt(u.size), msg = '';
  if (st === 'queued') msg = t('qQueued') + ' · ' + t('qTo', {dest});
  else if (st === 'starting') msg = t('qStarting');
  else if (st === 'asking') msg = t('qAsking');
  else if (st === 'uploading' || st === 'resuming') {
    right = fmt(u.prog, true) + ' / ' + fmt(u.size, true);
    if (st === 'resuming') msg = u.checking ? t('qChecking') : u.waitPair ? t('qWaitPair') : t('qResume', {n: Math.max(1, Math.ceil((u.retryAt - Date.now()) / 1000)), at: fmt(u.sent, true)});
    else {
      const sp = speedOf(u);
      msg = (sp > 0 ? t('qSpeed', {s: fmt(Math.round(sp)), eta: eta((u.size - u.prog) / sp)}) + ' · ' : '') + t('qTo', {dest});
    }
  } else if (st === 'done') msg = t('qDone', {dest}) + (u.resumed ? t('qResumed') : '');
  else if (st === 'skipped') msg = t('qSkipped');
  else if (st === 'failed') msg = t(u.early ? 'qNotStarted' : 'qFailed', {r: u.reason});
  else if (st === 'canceled') msg = t('qCanceled');
  const pct = st === 'done' ? 100 : u.size ? Math.min(100, u.prog / u.size * 100) : 0;
  setOnce(el, 'cls', v => { el.li.className = v; }, st);
  setOnce(el, 'right', v => { el.right.textContent = v; }, right);
  setOnce(el, 'msg', v => { el.msg.textContent = v; }, msg);
  setOnce(el, 'pct', v => { el.bar.style.width = v + '%'; }, pct.toFixed(1));
  setOnce(el, 'x', v => { el.x.hidden = v; }, !isActive(u));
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
  const th = tray.hidden || document.body.classList.contains('pairing') ? 0 : tray.offsetHeight;
  const lift = th && innerWidth < 1340 ? th + 10 : 0;
  st.setProperty('--lift', lift + 'px');
  st.setProperty('--pad', Math.max(th, sb.hidden ? 0 : sb.offsetHeight + lift) + 'px');
}

/* ---------- drag and drop ---------- */
let dragDepth = 0;
const hasFiles = ev => { const ty = ev.dataTransfer && ev.dataTransfer.types; return !!ty && Array.prototype.indexOf.call(ty, 'Files') >= 0; };
const canDrop = () => S.paired && !$('app').hidden && $('modal').hidden && $('offline').hidden;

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
  enqueue(out);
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

  $('pairForm').addEventListener('submit', submitCode);
  $('code').addEventListener('input', () => {
    const c = $('code'), v = c.value.replace(/\D/g, '').slice(0, 6);
    if (v !== c.value) c.value = v;
    c.classList.remove('bad');
    if (v.length === 6) submitCode();
  });
  $('retry').onclick = () => retry(false);
  $('btnFiles').onclick = () => $('pickFiles').click();
  $('btnDir').onclick = () => $('pickDir').click();
  $('btnMkdir').onclick = () => startCreate();
  $('btnUp').onclick = () => { if (S.path.length) go(S.place, S.path.slice(0, -1)); };
  $('pickFiles').onchange = ev => { const fs = Array.from(ev.target.files || []); ev.target.value = ''; enqueue(fs.map(f => ({file: f, rel: f.name}))); };
  $('pickDir').onchange = ev => { const fs = Array.from(ev.target.files || []); ev.target.value = ''; enqueue(fs.map(f => ({file: f, rel: f.webkitRelativePath || f.name}))); };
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

  document.addEventListener('keydown', ev => {
    if (ev.key !== 'Escape' || !$('modal').hidden || !S.paired) return;
    if (S.open != null) toggleOpen(S.open);
    else if (S.sel.size) { S.sel.clear(); renderList(); }
  });
  document.addEventListener('dragenter', ev => {
    if (!hasFiles(ev)) return;
    ev.preventDefault();
    if (!canDrop()) return;
    dragDepth++;
    $('drop').hidden = false;
  });
  document.addEventListener('dragover', ev => {
    if (!hasFiles(ev)) return;
    ev.preventDefault();
    ev.dataTransfer.dropEffect = canDrop() ? 'copy' : 'none';
  });
  document.addEventListener('dragleave', ev => {
    if (!hasFiles(ev)) return;
    dragDepth = Math.max(0, dragDepth - 1);
    if (!dragDepth) $('drop').hidden = true;
  });
  document.addEventListener('drop', ev => {
    if (!hasFiles(ev)) return;
    ev.preventDefault();
    dragDepth = 0;
    $('drop').hidden = true;
    if (canDrop()) handleDrop(ev.dataTransfer);
  });
  window.addEventListener('popstate', () => { if (S.paired) { const l = parseHash(); go(l.place, l.path, 'none'); } });
  window.addEventListener('resize', layoutBottom);
  window.addEventListener('beforeunload', ev => {
    if (!ups.some(isActive)) return;
    ev.preventDefault();
    ev.returnValue = '';
    return '';
  });
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState !== 'visible' || !S.paired) return;
    refreshPlaces(true).catch(noop);
    loadList(true);
  });

  const m = /(?:^#|[#&])k=([^&]+)/.exec(location.hash);
  if (m) {
    try { pendingKey = decodeURIComponent(m[1]); } catch (e) { pendingKey = m[1]; }
    history.replaceState(null, '', location.pathname + location.search);
  }
  start();
}

init();
})();
