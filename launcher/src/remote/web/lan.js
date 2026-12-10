/* Gizlet Wi-Fi Access: the browser comes back from gizlet.io with a ticket in
   the fragment (never sent anywhere); trade it for this handheld's session. */
(() => {
'use strict';

const ZH = /^zh/i.test(navigator.language || '');
const T = ZH ? {
  failed: '没能登录这台掌机',
  noTicket: '这个地址里没有登录凭据。从掌机的地址重新开始登录。',
  again: '重新登录',
  offline: '连不上掌机。确认这台设备和掌机在同一个网络里，再试一次。',
  account: '这张凭据属于另一个 Gizlet 账号。用这台掌机登录的账号再试一次。',
  audience: '这张凭据是给另一台掌机的。',
  nonce: '登录用了太久，或者已经用过。重新登录。',
  unknown_account: '掌机还没联系上 gizlet.io，过一会儿再试。',
  browsers_off: '这台掌机关闭了浏览器访问。在掌机的 设置 → 远程连接 里打开它，再重新登录。',
  generic: '掌机拒绝了这次登录（{code}）。'
} : {
  failed: 'Couldn’t sign in to this handheld',
  noTicket: 'This address has no sign-in ticket. Start again from the handheld’s address.',
  again: 'Sign In Again',
  offline: 'Can’t reach the handheld. Check that this device is on the same network, then try again.',
  account: 'This ticket is for another Gizlet account. Try again with the account this handheld is signed in to.',
  audience: 'This ticket is for another handheld.',
  nonce: 'Signing in took too long or was already used. Sign in again.',
  unknown_account: 'The handheld hasn’t reached gizlet.io yet. Try again in a moment.',
  browsers_off: 'Browser Access is off on this handheld. Turn it on in its Settings → Remote Connection, then sign in again.',
  generic: 'The handheld refused this sign-in ({code}).'
};

function fail(text) {
  document.getElementById('wait').hidden = true;
  document.getElementById('failed').hidden = false;
  document.getElementById('fTitle').textContent = T.failed;
  document.getElementById('fBody').textContent = text;
  document.getElementById('again').textContent = T.again;
}

async function main() {
  document.documentElement.lang = ZH ? 'zh-CN' : 'en';
  const ticket = new URLSearchParams(location.hash.replace(/^#/, '')).get('ticket');
  // The ticket leaves the address bar and the history at once.
  history.replaceState(null, '', location.pathname);
  if (!ticket) return fail(T.noTicket);
  let res;
  try {
    res = await fetch('/lan/v1/session', {
      method: 'POST', credentials: 'same-origin',
      headers: {'Content-Type': 'application/json'},
      body: JSON.stringify({ticket})
    });
  } catch (e) {
    return fail(T.offline);
  }
  if (res.ok) return location.replace('/');
  let code = String(res.status);
  try { code = (await res.json()).code || code; } catch (e) { /* not JSON */ }
  fail(T[code] || T.generic.replace('{code}', code));
}

main();
})();
