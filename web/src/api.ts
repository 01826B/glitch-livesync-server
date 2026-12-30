const messages: Record<string, string> = {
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

export class ApiError extends Error {
  constructor(readonly code: string) {
    super(messages[code] || '요청을 처리하지 못했습니다. 다시 시도하세요.');
  }
}

export type Method = 'GET' | 'POST' | 'PATCH' | 'DELETE';
export type Request = <T>(path: string, body?: object | null, method?: Method) => Promise<T>;

export function send(path: string, body?: object | null, method: Method = 'POST'): Promise<Response> {
  return fetch('/api/live/v3/web/' + path, {
    method, headers: {'Content-Type': 'application/json', 'X-Live-Sync-Web': '1'}, credentials: 'same-origin',
    ...(method === 'GET' ? {} : {body: JSON.stringify(body || {})}), redirect: 'error'
  });
}
export const request: Request = async (path, body, method) => {
  const response = await send(path, body, method);
  const data = await response.json();
  if (!response.ok) throw new ApiError(data.error);
  return data;
};
export async function serverInfo(): Promise<{version: string; capabilities: string[]}> {
  const response = await fetch('/api/live/v3/info', {redirect: 'error'});
  if (!response.ok) throw new ApiError('unavailable');
  return response.json();
}

export interface Session {account_id: string; email: string; is_admin: boolean}
export interface SyncCounts {synced_chapters: number; read_chapters: number}
export interface Device {
  id: string; name: string; web: boolean; current: boolean; last_seen: string;
  auth_type: string; expires_at: string; access_expires: string;
}
export interface Passkey {id: string; name: string}
export interface Member extends SyncCounts {
  id: string; email: string; is_admin: boolean;
  traffic_today: number; traffic_week: number; storage_bytes: number | null;
}
export interface MemberPage {accounts: Member[]; total: number; has_more: boolean}
export interface TrafficDay {day: string; sent: number; received: number; requests: number}
export interface MemberDetail {
  account: SyncCounts & {id: string; email: string; is_admin: boolean; created_at: string};
  active_sessions: number;
  sessions: {name: string; web: boolean; last_seen: string}[];
  traffic?: {days: TrafficDay[]};
}
export interface Insights {
  summary: {read_chapters: number; traffic_today: number; traffic_week: number};
  generated_at: string;
}
