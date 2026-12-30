import type {App} from 'vue';
import {afterEach, beforeEach, expect, test, vi} from 'vitest';

type Reply = [number, unknown];
const PASSWORD = 'a sufficiently long password';
const api = '/api/live/v3/web/';
const session = {account_id: 'me', device_id: 'd', email: 'owner', is_admin: false};
const device = {
  id: 'web', name: '웹 브라우저', web: true, current: true, auth_type: 'web_session',
  last_seen: '2026-12-01T00:00:00Z', expires_at: '2027-03-01T00:00:00Z', access_expires: '2027-03-01T00:00:00Z'
};
const member = {
  id: 'other', email: '<img src=x onerror=alert(1)>', is_admin: false,
  synced_chapters: 1200, read_chapters: 7, traffic_today: 2048, traffic_week: 4096, storage_bytes: null
};

let app: App;
let replies: Record<string, Reply>;
let calls: {method: string; path: string; body: unknown}[];

const $ = <T extends HTMLElement>(selector: string) => document.querySelector<T>(selector)!;
const status = () => $('#status').textContent;
async function settled() {
  await new Promise(resolve => setTimeout(resolve));
  await vi.waitFor(() => expect($('#status').dataset.state).not.toBe('working'));
}

async function open() {
  vi.resetModules();
  const {createApp} = await import('vue');
  app = createApp((await import('../src/AccountPage.vue')).default);
  app.mount('#app');
  await settled();
}
async function submit(form: string, values: Record<string, string>, button = 'button:not([type=button])') {
  for (const [name, value] of Object.entries(values)) $<HTMLInputElement>(`${form} [name=${name}]`).value = value;
  $(form).dispatchEvent(new SubmitEvent('submit', {cancelable: true, submitter: $(`${form} ${button}`)}));
  await settled();
}
async function click(selector: string) {
  $(selector).click();
  await settled();
}

beforeEach(() => {
  document.body.innerHTML = '<main id="app"></main>';
  calls = [];
  replies = {
    'GET /api/live/v3/info': [200, {version: 'v1', capabilities: ['accounts']}],
    [`GET ${api}account`]: [200, session],
    [`GET ${api}devices`]: [200, {devices: [device]}],
    [`GET ${api}summary`]: [200, {synced_chapters: 1234, read_chapters: 56, library_works: 9}]
  };
  vi.stubGlobal('fetch', async (path: string, init: RequestInit) => {
    const method = init.method ?? 'GET';
    calls.push({method, path, body: init.body ? JSON.parse(String(init.body)) : undefined});
    const [code, body] = replies[`${method} ${path.split('?')[0]}`] ?? [404, {error: 'not_found'}];
    return new Response(JSON.stringify(body), {status: code});
  });
});
afterEach(() => app.unmount());

test('a visitor signs in and a wrong password is explained', async () => {
  replies[`GET ${api}account`] = [401, {error: 'unauthorized'}];
  replies[`POST ${api}login`] = [401, {error: 'invalid_credentials'}];
  await open();
  expect(status()).toBe('');
  expect($('#auth').hidden).toBe(false);
  expect($('#signed').hidden).toBe(true);

  await submit('#auth', {email: 'owner', password: 'wrong'}, '[value=login]');
  expect(status()).toBe('아이디 또는 비밀번호를 확인하세요.');
  expect($('#status').dataset.state).toBe('error');

  replies[`POST ${api}login`] = [200, session];
  await submit('#auth', {password: PASSWORD}, '[value=login]');
  expect(calls.filter(call => call.path === `${api}login`).at(-1)?.body).toEqual({email: 'owner', password: PASSWORD});
  expect(status()).toBe('로그인했습니다.');
  expect($('#auth').hidden).toBe(true);
  expect($<HTMLInputElement>('#auth [name=password]').value).toBe('');
  expect($('#account-panel .sync-stats').textContent).toContain('1,234');
  expect($('#web-devices').textContent).toContain('웹 브라우저 · 현재 기기');
});

test('signing up does not sign in', async () => {
  replies[`GET ${api}account`] = [401, {error: 'unauthorized'}];
  replies[`POST ${api}register`] = [202, {ok: true}];
  await open();
  await submit('#auth', {email: 'new', password: PASSWORD}, '[value=register]');
  expect(status()).toContain('가입 요청을 처리했습니다.');
  expect($('#auth').hidden).toBe(false);
});

test('a member never gets the administrator screens', async () => {
  await open();
  expect($('#email').textContent).toBe('owner');
  for (const id of ['#admin-menu', '#members-panel', '#insights-panel']) expect($(id)).toBeNull();
  expect(document.body.innerHTML).not.toMatch(/시리즈|작품|보관함/);
});

test('losing administrator rights removes the administrator screens', async () => {
  replies[`GET ${api}account`] = [200, {...session, is_admin: true}];
  replies[`GET ${api}admin/accounts`] = [403, {error: 'forbidden'}];
  await open();
  await click('#show-members');
  expect(status()).toBe('관리자 권한이 필요합니다.');
  expect($('#admin-menu')).toBeNull();
  expect($('#email').textContent).toBe('owner');
});

test('server values are shown as text and a member can be removed', async () => {
  replies[`GET ${api}account`] = [200, {...session, is_admin: true}];
  replies[`GET ${api}admin/accounts`] = [200, {accounts: [member], total: 1, has_more: false}];
  replies[`GET ${api}admin/accounts/other`] = [200, {
    account: {...member, created_at: '2026-12-01T00:00:00Z'}, active_sessions: 0, sessions: [],
    traffic: {days: [{day: '2026-12-01', sent: 1024, received: 1, requests: 2}, {day: '2026-12-02', sent: 0, received: 0, requests: 1}]}
  }];
  await open();
  await click('#show-members');
  expect($('.member-email').textContent).toBe(member.email);
  expect(document.querySelector('img')).toBeNull();
  await click('.member-card');
  expect($<HTMLDialogElement>('#member-detail').open).toBe(true);
  expect($('#member-title').textContent).toBe(member.email);
  expect($('#member-traffic tbody tr').textContent).toContain('2026-12-02');
  expect($('#member-delete').hidden).toBe(false);

  replies[`DELETE ${api}admin/accounts/other`] = [400, {error: 'account_mismatch'}];
  await submit('#member-delete-form', {email: 'x'});
  expect($('#member-detail #status').textContent).toContain('확인하세요.');

  replies[`DELETE ${api}admin/accounts/other`] = [200, {ok: true}];
  replies[`GET ${api}admin/accounts`] = [200, {accounts: [], total: 0, has_more: false}];
  await submit('#member-delete-form', {email: member.email});
  expect($<HTMLDialogElement>('#member-detail').open).toBe(false);
  expect(status()).toBe('회원을 삭제했습니다.');
});

test('an expired session returns to the sign-in form', async () => {
  await open();
  replies[`GET ${api}devices`] = [401, {error: 'unauthorized'}];
  await click('#reload');
  expect(status()).toBe('세션이 만료되었습니다. 다시 로그인하세요.');
  expect($('#auth').hidden).toBe(false);
  expect($('#signed').hidden).toBe(true);
});

test('a server failure keeps the session and unlocks the buttons', async () => {
  await open();
  replies[`POST ${api}password`] = [503, {error: 'unavailable'}];
  await submit('#password', {password: PASSWORD, new_password: 'another long password'});
  expect(status()).toContain('서버가 데이터베이스에 연결하거나');
  expect($('#signed').hidden).toBe(false);
  expect(document.querySelector('button:disabled')).toBeNull();
});

test('changing the password keeps the session and says so', async () => {
  await open();
  replies[`POST ${api}password`] = [200, {ok: true}];
  await submit('#password', {password: PASSWORD, new_password: 'another long password'});
  expect(status()).toBe('비밀번호를 변경했습니다. 로그인된 기기는 유지됩니다.');
  expect($('#signed').hidden).toBe(false);
  expect(document.body.textContent).not.toContain('모든 기기에서 로그아웃');
});

test('deleting the account sends only the password', async () => {
  await open();
  replies[`DELETE ${api}account`] = [200, {ok: true}];
  $<HTMLInputElement>('#delete [name=confirm]').checked = true;
  await submit('#delete', {password: PASSWORD});
  expect(calls.find(call => call.method === 'DELETE')?.body).toEqual({password: PASSWORD});
  expect($('#auth').hidden).toBe(false);
});
