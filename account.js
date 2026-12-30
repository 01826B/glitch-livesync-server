'use strict';
import {passkey} from './passkeys.js';
const $ = id => document.getElementById(id);
let session = null;
let busy = false;
let passkeysSupported = false;
let memberPage = 0;
let detailAccount = null;
const stats = [['synced_chapters', '동기화된 회차'], ['read_chapters', '읽은 회차']];
const messages = {
  invalid_username: '아이디는 영문·숫자·마침표·밑줄·하이픈 3~64자로 입력하세요.',
  username_exists: '이미 사용 중인 아이디입니다.',
  invalid_credentials: '아이디 또는 비밀번호를 확인하세요.',
  invalid_password: '비밀번호는 15자 이상이어야 합니다.',
  invalid_credentials_format: '아이디과 15자 이상의 비밀번호를 확인하세요.',
  unauthorized: '세션이 만료되었습니다. 다시 로그인하세요.',
  refresh_reused: '사용된 갱신 토큰입니다. 다시 로그인하세요.',
  rate_limited: '요청이 많습니다. 잠시 후 다시 시도하세요.',
  origin_rejected: '접속 주소가 서버의 PUBLIC_URL 설정과 다릅니다. 설정된 주소로 접속하세요.',
  unavailable: '서버가 데이터베이스에 연결하거나 요청을 처리하지 못했습니다. 잠시 후 다시 시도하세요.',
  busy: '서버가 다른 요청을 처리 중입니다. 잠시 후 다시 시도하세요.',
  passkey_failed: '패스키 인증을 확인하지 못했습니다. 다시 시도하세요.',
  passkey_unavailable: '이 주소에서는 패스키를 사용할 수 없습니다. HTTPS 주소를 확인하세요.',
  passkey_expired: '인증 요청이 만료되었거나 이미 사용되었습니다. 다시 시작하세요.',
  passkey_exists: '이미 등록된 패스키입니다.',
  passkey_limit: '등록할 수 있는 패스키 수를 초과했습니다.',
  last_login_method: '마지막 로그인 수단은 삭제할 수 없습니다. 다른 패스키나 비밀번호를 먼저 등록하세요.',
  reauthentication_required: '패스키로 다시 로그인하거나 등록한 뒤 5분 이내에 진행하세요.',
  device_limit: '기기 세션이 너무 많습니다. 다른 기기에서 기존 세션을 종료하세요.',
  forbidden: '관리자 권한이 필요합니다.',
  admin_protected: '관리자 계정은 삭제할 수 없습니다.',
  account_mismatch: '삭제할 회원의 아이디을 확인하세요.',
  not_found: '회원을 찾을 수 없습니다.'
};
async function request(path, body, method = 'POST') {
  const response = await fetch('/api/live/v3/web/' + path, {
    method, headers: {'Content-Type': 'application/json', 'X-Live-Sync-Web': '1'}, credentials: 'same-origin',
    ...(method === 'GET' ? {} : {body: JSON.stringify(body || {})}), redirect: 'error'
  });
  const data = await response.json();
  if (!response.ok) { const error = new Error(messages[data.error] || '요청을 처리하지 못했습니다. 다시 시도하세요.'); error.code = data.error; throw error; }
  return data;
}
function showSession(value) {
  session = value;
  $('signed').hidden = !value; $('auth').hidden = !!value;
  $('passkey-login').hidden = !!value || !passkeysSupported;
  $('email').textContent = value ? value.email + (value.is_admin ? ' · 관리자' : '') : '';
  for (const id of ['devices', 'web-devices']) $(id).replaceChildren();
  $('admin-menu').hidden = !value?.is_admin;
  if (!value?.is_admin) $('insights-summary').replaceChildren();
  $('members').replaceChildren();
  $('member-detail').close();
  $('member-delete').hidden = true;
  $('member-delete').open = false;
  $('member-delete-form').reset();
  $('member-summary').replaceChildren();
  $('member-traffic-days').replaceChildren();
  for (const id of ['member-title', 'member-meta', 'member-activity', 'member-count', 'member-traffic-total']) $(id).textContent = '';
  detailAccount = null;
  showPanel('account');
  for (const id of ['synced-chapters', 'read-chapters']) $(id).textContent = '—';
}
async function authorized(path, body, method = 'POST') {
  if (!session) throw new Error(messages.unauthorized);
  try {
    return await request(path, body, method);
  } catch (e) {
    if (e.code === 'unauthorized' || e.code === 'refresh_reused') showSession(null);
    if (e.code === 'forbidden') showSession({...session, is_admin: false});
    throw e;
  }
}
async function action(fn) {
  if (busy) return;
  busy = true;
  (document.querySelector('dialog[open]') || document.querySelector('main')).append($('status'));
  document.querySelectorAll('button').forEach(b => b.disabled = true);
  $('status').dataset.state = 'working';
  $('status').textContent = '처리 중…';
  try { await fn(); $('status').dataset.state = 'success'; } catch (e) { $('status').dataset.state = 'error'; $('status').textContent = e.message; }
  finally { busy = false; document.querySelectorAll('button').forEach(b => b.disabled = false); if (!document.querySelector('dialog[open]')) document.querySelector('main').append($('status')); }
}
function showPanel(panel) {
  for (const name of ['account', 'members', 'insights']) {
    $(name + '-panel').hidden = name !== panel;
    $('show-' + name).setAttribute('aria-pressed', String(name === panel));
  }
}
async function members(page = 0) {
  const data = await authorized('admin/accounts?page=' + page + '&offset=' + -new Date().getTimezoneOffset(), null, 'GET');
  if (!session?.is_admin) return;
  if (page > 0 && !data.accounts.length) return members(Math.max(0, Math.ceil(data.total / 50) - 1));
  memberPage = page;
  $('member-count').textContent = `전체 ${data.total.toLocaleString()}명`;
  $('members').replaceChildren();
  for (const member of data.accounts) {
    const card = document.createElement('button'); card.className = 'card member-card';
    const email = document.createElement('span'); email.className = 'member-email'; email.textContent = member.email;
    const role = document.createElement('span'); role.className = 'member-role'; role.textContent = member.is_admin ? '관리자' : '회원';
    const summary = document.createElement('span'); summary.className = 'sync-stats';
    for (const [key, label] of stats) {
      const item = document.createElement('span');
      const name = document.createElement('span'); name.className = 'member-stat-label'; name.textContent = label;
      const count = document.createElement('strong'); count.textContent = member[key].toLocaleString();
      item.append(name, count); summary.append(item);
    }
    const traffic = document.createElement('span'); traffic.className = 'member-role';
    traffic.textContent = `데이터 사용량 · 오늘 ${bytes(member.traffic_today)} · 최근 7일 ${bytes(member.traffic_week)}`;
    const storage = document.createElement('span'); storage.className = 'member-role';
    storage.textContent = `DB 용량 · ${member.storage_bytes == null ? '—' : bytes(member.storage_bytes)}`;
    card.append(email, role, storage, traffic, summary);
    card.onclick = () => action(async () => { await memberDetail(member.id); $('status').textContent = ''; });
    $('members').append(card);
  }
  $('members-previous').hidden = page === 0;
  $('members-next').hidden = !data.has_more;
  showPanel('members');
}
function bytes(n) {
  const units = ['B', 'KB', 'MB', 'GB'];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
  return (i ? n.toFixed(1) : String(n)) + ' ' + units[i];
}
function showTraffic(days) {
  const total = days.reduce((sum, day) => ({sent: sum.sent + day.sent, received: sum.received + day.received, requests: sum.requests + day.requests}), {sent: 0, received: 0, requests: 0});
  $('member-traffic-total').textContent = days.length ? `최근 30일 · 보냄 ${bytes(total.sent)} · 받음 ${bytes(total.received)} · 요청 ${total.requests.toLocaleString()}건` : '데이터 없음';
  $('member-traffic').hidden = !days.length;
  $('member-traffic-days').replaceChildren(...[...days].reverse().map(day => {
    const row = document.createElement('tr');
    for (const text of [day.day, bytes(day.sent), bytes(day.received), day.requests.toLocaleString()]) {
      const cell = document.createElement('td'); cell.textContent = text; row.append(cell);
    }
    return row;
  }));
}
async function memberDetail(id) {
  const data = await authorized('admin/accounts/' + encodeURIComponent(id) + '?offset=' + -new Date().getTimezoneOffset(), null, 'GET');
  if (!session?.is_admin) return;
  const member = data.account;
  $('member-delete').hidden = member.is_admin || member.id === session.account_id;
  $('member-delete').open = false;
  $('member-delete-form').reset();
  $('member-title').textContent = member.email;
  $('member-meta').textContent = `${member.is_admin ? '관리자' : '회원'} · 가입 ${new Date(member.created_at).toLocaleString()}`;
  $('member-summary').replaceChildren();
  for (const [key, label] of stats) {
    const item = document.createElement('div');
    const name = document.createElement('dt'); name.textContent = label;
    const count = document.createElement('dd'); count.textContent = member[key].toLocaleString();
    item.append(name, count); $('member-summary').append(item);
  }
  $('member-activity').textContent = `사용 중인 세션 ${data.active_sessions.toLocaleString()}개`;
  $('member-sessions').replaceChildren();
  $('member-sessions-empty').hidden = data.sessions.length > 0;
  for (const device of data.sessions) {
    const item = document.createElement('li'), detail = document.createElement('div');
    const name = document.createElement('strong'); name.textContent = device.name;
    const seen = document.createElement('small');
    seen.textContent = `${device.web ? '웹' : '앱'} · 최근 접속 ${new Date(device.last_seen).toLocaleString()}`;
    detail.append(name, seen); item.append(detail); $('member-sessions').append(item);
  }
  showTraffic(data.traffic?.days ?? []);
  detailAccount = id;
  $('member-detail').showModal();
}
$('show-account').onclick = () => showPanel('account');
$('show-members').onclick = () => action(async () => { await members(); $('status').textContent = ''; });
$('reload-members').onclick = () => action(async () => { await members(memberPage); $('status').textContent = '갱신했습니다.'; });
$('members-previous').onclick = () => action(async () => { await members(memberPage - 1); $('status').textContent = ''; });
$('members-next').onclick = () => action(async () => { await members(memberPage + 1); $('status').textContent = ''; });
$('close-member-detail').onclick = () => $('member-detail').close();
$('cancel-member-delete').onclick = () => { $('member-delete').open = false; $('member-delete-form').reset(); };
$('member-delete-form').onsubmit = event => {
  event.preventDefault();
  const id = detailAccount, data = Object.fromEntries(new FormData(event.target));
  action(async () => {
    await authorized('admin/accounts/' + encodeURIComponent(id), data, 'DELETE');
    $('member-detail').close();
    $('member-delete').hidden = true;
    event.target.reset();
    detailAccount = null;
    for (const name of ['members', 'member-summary']) $(name).replaceChildren();
    $('member-count').textContent = '';
    try { await members(memberPage); }
    catch (e) { throw new Error('회원은 삭제되었습니다. ' + e.message); }
    $('status').textContent = '회원을 삭제했습니다.';
  });
};
for (const dialog of document.querySelectorAll('dialog')) {
  let outside = false;
  const isOutside = event => {
    const box = dialog.getBoundingClientRect();
    return event.target === dialog && (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom);
  };
  dialog.onpointerdown = event => { outside = isOutside(event); };
  dialog.onclick = event => { if (outside && isOutside(event)) dialog.close(); outside = false; };
  dialog.onclose = () => { if (dialog.contains($('status'))) document.querySelector('main').append($('status')); };
}
async function devices() {
  const [data, summary] = await Promise.all([authorized('devices', null, 'GET'), authorized('summary', null, 'GET'), loadPasskeys()]);
  if (!session) return;
  for (const key of ['synced_chapters', 'read_chapters']) $(key.replaceAll('_', '-')).textContent = summary[key].toLocaleString();
  for (const web of [false, true]) {
    const list = $(web ? 'web-devices' : 'devices');
    list.replaceChildren();
    list.previousElementSibling.hidden = !data.devices.some(device => device.web === web);
  }
  for (const device of data.devices) {
    const li = document.createElement('li');
    const detail = document.createElement('div');
    const name = document.createElement('strong');
    name.textContent = device.name + (device.current ? ' · 현재 기기' : '');
    const seen = document.createElement('small');
    seen.textContent = '최근 연결 ' + new Date(device.last_seen).toLocaleString();
    detail.append(name, seen); li.append(detail);
    const token = document.createElement('small');
    if (device.auth_type === 'device_key') {
      token.textContent = '기기 API 키 · 만료 없음';
    } else if (device.auth_type === 'web_session') {
      token.textContent = '웹 세션 · 만료 ' + new Date(device.expires_at).toLocaleString();
    } else {
      token.textContent = '액세스 토큰 · 만료 ' + new Date(device.access_expires).toLocaleString();
      const refresh = document.createElement('small');
      refresh.textContent = '갱신 토큰 · 만료 ' + new Date(device.expires_at).toLocaleString();
      detail.append(refresh);
    }
    detail.insertBefore(token, seen);
    const button = document.createElement('button'); button.textContent = '세션 종료';
    button.onclick = () => action(async () => {
      await authorized('devices/' + encodeURIComponent(device.id), {}, 'DELETE');
      if (device.current) showSession(null); else await devices();
      $('status').textContent = '세션을 종료했습니다.';
    });
    li.append(button); $(device.web ? 'web-devices' : 'devices').append(li);
  }
}
async function loadPasskeys() {
 $('passkey-settings').hidden = !passkeysSupported;
 if (!passkeysSupported) return;
 const data = await authorized('passkeys', null, 'GET');
 $('passkeys').replaceChildren();
 for (const credential of data.passkeys) {
  const row = document.createElement('li');
  const label = document.createElement('span'); label.textContent = credential.name;
  const button = document.createElement('button'); button.textContent = '삭제';
  button.onclick = () => action(async () => {
   await authorized('passkeys/' + encodeURIComponent(credential.id), {}, 'DELETE');
   await loadPasskeys(); $('status').textContent = '패스키를 삭제했습니다.';
  });
  row.append(label, button); $('passkeys').append(row);
 }
 for (const id of ['password', 'delete', 'username']) {
  const input = $(id).elements.password;
  input.required = data.has_password; input.parentElement.hidden = !data.has_password;
 }
}
$('login-passkey').onclick = () => action(async () => {
 showSession(await passkey('login', request));
 await devices(); $('status').textContent = '로그인했습니다.';
});
$('passkey-register').onsubmit = event => {
 event.preventDefault();
 action(async () => {
  await passkey('register', authorized, Object.fromEntries(new FormData(event.target)));
  event.target.reset(); await loadPasskeys(); $('status').textContent = '패스키를 등록했습니다.';
 });
};
$('auth').onsubmit = event => {
  event.preventDefault();
  const mode = event.submitter.value, data = Object.fromEntries(new FormData(event.target));
  action(async () => {
    if (mode === 'login') {
      showSession(await request('login', data)); event.target.password.value = '';
      await devices(); $('status').textContent = '로그인했습니다.';
    } else if (mode === 'register') {
      await request('register', {email:data.email,password:data.password}); event.target.password.value = '';
      $('status').textContent = '가입 요청을 처리했습니다. 입력한 계정으로 바로 로그인하세요.';
    }
  });
};
$('reload').onclick = () => action(async () => { await devices(); $('status').textContent = '갱신했습니다.'; });
$('logout').onclick = () => action(async () => { await authorized('logout'); showSession(null); $('status').textContent = '로그아웃했습니다.'; });
for (const id of ['password', 'delete']) $(id).onsubmit = event => {
  event.preventDefault();
  const data = Object.fromEntries(new FormData(event.target)); delete data.confirm;
  action(async () => {
    await authorized(id === 'delete' ? 'account' : id, data, id === 'delete' ? 'DELETE' : 'POST');
    event.target.reset();
    if (id === 'delete') showSession(null);
    $('status').textContent = id === 'delete' ? '계정을 삭제했습니다.' : '비밀번호를 변경했습니다. 로그인된 기기는 유지됩니다.';
  });
};
action(async () => {
  const info = await fetch('/api/live/v3/info', {redirect:'error'});
  if (!info.ok) throw new Error(messages.unavailable);
  const serverInfo = await info.json();
  $('server-version').textContent = serverInfo.version;
  passkeysSupported = serverInfo.capabilities.includes('passkeys');
  try {
    showSession(await request('account', null, 'GET'));
    await devices();
  } catch (e) {
    showSession(null);
    if (e.code !== 'unauthorized') throw e;
  }
  $('status').textContent = '';
});

$('username').onsubmit = event => {
 event.preventDefault();
 const data = Object.fromEntries(new FormData(event.target));
 action(async () => {
  const result = await authorized('account', data, 'PATCH');
  session.email = result.email;
  $('email').textContent = session.email + (session.is_admin ? ' · 관리자' : '');
  event.target.reset(); $('status').textContent = '아이디를 변경했습니다.';
 });
};

async function insights(refresh = false) {
  const data = await authorized('admin/insights?offset=' + -new Date().getTimezoneOffset() + (refresh ? '&refresh=1' : ''), null, 'GET');
  if (!session?.is_admin) return;
  const labels = [['read_chapters', '읽은 회차'], ['traffic_today', '오늘 데이터 사용량'], ['traffic_week', '최근 7일 데이터 사용량']];
  $('insights-summary').replaceChildren(...labels.map(([key, label]) => {
    const item = document.createElement('div');
    const dt = document.createElement('dt'); dt.textContent = label;
    const dd = document.createElement('dd');
    if (key.startsWith('traffic_')) {
      const [amount, unit] = bytes(data.summary[key]).split(' ');
      const small = document.createElement('small'); small.textContent = unit;
      dd.append(amount, small);
    } else dd.textContent = Number(data.summary[key]).toLocaleString();
    item.append(dt, dd); return item;
  }));
  $('status').textContent = '';
  $('insights-updated').textContent = new Date(data.generated_at).toLocaleString() + ' 기준';
}
$('show-insights').onclick = () => action(async () => { showPanel('insights'); await insights(); });
$('reload-insights').onclick = () => action(() => insights(true));
