import {nextTick, reactive} from 'vue';
import {
  ApiError, request, serverInfo,
  type Device, type Insights, type MemberDetail, type MemberPage, type Passkey, type Request, type Session, type SyncCounts
} from './api';
import {passkey} from './passkey';

type Panel = 'account' | 'members' | 'insights';

const signedOut = () => ({
  session: null as Session | null,
  panel: 'account' as Panel,
  counts: null as SyncCounts | null,
  devices: null as Device[] | null,
  members: null as MemberPage | null,
  memberPage: 0,
  detail: null as MemberDetail | null,
  insights: null as Insights | null
});

export const state = reactive({
  ...signedOut(),
  version: '—',
  busy: false,
  status: {kind: undefined as 'working' | 'success' | 'error' | undefined, text: ''},
  passkeysSupported: false,
  passkeys: [] as Passkey[],
  hasPassword: true
});

const say = (text: string) => { state.status.text = text; };
const offset = () => -new Date().getTimezoneOffset();

export async function run(work: () => Promise<unknown>) {
  if (state.busy) return;
  state.busy = true;
  state.status = {kind: 'working', text: '처리 중…'};
  try {
    await work();
    state.status.kind = 'success';
  } catch (error) {
    state.status = {kind: 'error', text: (error as Error).message};
  } finally {
    state.busy = false;
  }
}

function showSession(session: Session | null) {
  Object.assign(state, signedOut(), {session});
}
const authorized: Request = async (path, body, method) => {
  if (!state.session) throw new ApiError('unauthorized');
  try {
    return await request(path, body, method);
  } catch (error) {
    const code = error instanceof ApiError ? error.code : '';
    if (code === 'unauthorized' || code === 'refresh_reused') showSession(null);
    if (code === 'forbidden' && state.session) showSession({...state.session, is_admin: false});
    throw error;
  }
};

async function loadPasskeys() {
  if (!state.passkeysSupported) return;
  const data = await authorized<{passkeys: Passkey[]; has_password: boolean}>('passkeys', null, 'GET');
  state.passkeys = data.passkeys;
  state.hasPassword = data.has_password;
}
async function loadAccount() {
  const [data, counts] = await Promise.all([
    authorized<{devices: Device[]}>('devices', null, 'GET'), authorized<SyncCounts>('summary', null, 'GET'), loadPasskeys()
  ]);
  if (!state.session) return;
  state.counts = counts;
  state.devices = data.devices;
}
async function loadMembers(page: number): Promise<void> {
  const data = await authorized<MemberPage>(`admin/accounts?page=${page}&offset=${offset()}`, null, 'GET');
  if (!state.session?.is_admin) return;
  if (page > 0 && !data.accounts.length) return loadMembers(Math.max(0, Math.ceil(data.total / 50) - 1));
  state.memberPage = page;
  state.members = data;
  state.panel = 'members';
}
async function loadInsights(refresh: boolean) {
  const data = await authorized<Insights>(`admin/insights?offset=${offset()}${refresh ? '&refresh=1' : ''}`, null, 'GET');
  if (!state.session?.is_admin) return;
  state.insights = data;
  say('');
}

export const start = () => run(async () => {
  const info = await serverInfo();
  state.version = info.version;
  state.passkeysSupported = info.capabilities.includes('passkeys');
  try {
    showSession(await request<Session>('account', null, 'GET'));
    await loadAccount();
  } catch (error) {
    showSession(null);
    if (!(error instanceof ApiError && error.code === 'unauthorized')) throw error;
  }
  say('');
});
export const login = (form: object, done: () => void) => run(async () => {
  showSession(await request<Session>('login', form));
  done();
  await loadAccount();
  say('로그인했습니다.');
});
export const register = (form: object, done: () => void) => run(async () => {
  await request('register', form);
  done();
  say('가입 요청을 처리했습니다. 입력한 계정으로 바로 로그인하세요.');
});
export const loginWithPasskey = () => run(async () => {
  showSession(await passkey<Session>('login', request));
  await loadAccount();
  say('로그인했습니다.');
});
export const logout = () => run(async () => {
  await authorized('logout');
  showSession(null);
  say('로그아웃했습니다.');
});

export const reloadAccount = () => run(async () => { await loadAccount(); say('갱신했습니다.'); });
export const endSession = (device: Device) => run(async () => {
  await authorized('devices/' + encodeURIComponent(device.id), {}, 'DELETE');
  if (device.current) showSession(null); else await loadAccount();
  say('세션을 종료했습니다.');
});
export const addPasskey = (form: object, done: () => void) => run(async () => {
  await passkey('register', authorized, form);
  done();
  await loadPasskeys();
  say('패스키를 등록했습니다.');
});
export const deletePasskey = (id: string) => run(async () => {
  await authorized('passkeys/' + encodeURIComponent(id), {}, 'DELETE');
  await loadPasskeys();
  say('패스키를 삭제했습니다.');
});
export const rename = (form: object, done: () => void) => run(async () => {
  const {email} = await authorized<{email: string}>('account', form, 'PATCH');
  if (state.session) state.session.email = email;
  done();
  say('아이디를 변경했습니다.');
});
export const changePassword = (form: object, done: () => void) => run(async () => {
  await authorized('password', form);
  done();
  say('비밀번호를 변경했습니다. 로그인된 기기는 유지됩니다.');
});
export const deleteAccount = (form: object, done: () => void) => run(async () => {
  await authorized('account', form, 'DELETE');
  done();
  showSession(null);
  say('계정을 삭제했습니다.');
});

export const showAccount = () => { state.panel = 'account'; };
export const showMembers = (page = 0) => run(async () => { await loadMembers(page); say(''); });
export const reloadMembers = () => run(async () => { await loadMembers(state.memberPage); say('갱신했습니다.'); });
export const showInsights = () => run(async () => { state.panel = 'insights'; await loadInsights(false); });
export const reloadInsights = () => run(() => loadInsights(true));
export const openMember = (id: string) => run(async () => {
  const data = await authorized<MemberDetail>(`admin/accounts/${encodeURIComponent(id)}?offset=${offset()}`, null, 'GET');
  if (state.session?.is_admin) state.detail = data;
  await nextTick();
  say('');
});
export const closeMember = () => { state.detail = null; };
export const deleteMember = (id: string, form: object) => run(async () => {
  await authorized('admin/accounts/' + encodeURIComponent(id), form, 'DELETE');
  state.detail = null;
  state.members = null;
  try { await loadMembers(state.memberPage); }
  catch (error) { throw new Error('회원은 삭제되었습니다. ' + (error as Error).message); }
  say('회원을 삭제했습니다.');
});
