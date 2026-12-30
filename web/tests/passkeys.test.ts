import {createApp, type App} from 'vue';
import {afterEach, beforeEach, expect, test, vi} from 'vitest';
import PasskeyPage from '../src/PasskeyPage.vue';

let app: App;
const button = () => document.querySelector<HTMLButtonElement>('#app-passkey')!;

function open(code: number, body: unknown) {
  const fetch = vi.fn(async (_path: string, _init: RequestInit) => new Response(JSON.stringify(body), {status: code}));
  vi.stubGlobal('fetch', fetch);
  app = createApp(PasskeyPage);
  app.mount('#app');
  return fetch;
}

beforeEach(() => {
  document.title = '';
  document.body.innerHTML = '<main id="app"></main>';
  history.replaceState(null, '', '/passkeys/app?flow=FLOW');
});
afterEach(() => app.unmount());

test('an app sign-in names the device', async () => {
  const fetch = open(200, {device_name: '<b>Phone</b>', purpose: 'login', email: null});
  expect(button().disabled).toBe(true);
  await vi.waitFor(() => expect(button().disabled).toBe(false));
  expect(fetch.mock.calls[0]![0]).toBe('/api/live/v3/web/passkeys/app');
  expect(JSON.parse(String(fetch.mock.calls[0]![1].body))).toEqual({flow: 'FLOW'});
  expect(document.querySelector('#device')!.textContent).toBe('기기: <b>Phone</b>');
  expect(button().textContent).toBe('패스키로 앱 로그인');
});

test('an encryption reset names the account', async () => {
  open(200, {device_name: 'Phone', purpose: 'e2ee-reset', email: 'owner'});
  await vi.waitFor(() => expect(button().textContent).toBe('패스키로 본인 확인'));
  expect(document.title).toBe('Glitch Live Sync · 암호화 설정 초기화 인증');
  expect(document.querySelector('#purpose-description')!.textContent).toContain('owner 계정의 암호화 설정');
});

test('an expired request cannot be used', async () => {
  open(400, {error: 'passkey_expired'});
  await vi.waitFor(() => expect(document.querySelector('#status')!.textContent).toBe('인증 요청이 만료되었습니다. 앱에서 다시 시작하세요.'));
  expect(button().disabled).toBe(true);
});
