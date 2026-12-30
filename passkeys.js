'use strict';

const decode = value => Uint8Array.from(atob(value.replace(/-/g, '+').replace(/_/g, '/')), c => c.charCodeAt(0));
const encode = value => btoa(String.fromCharCode(...new Uint8Array(value))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');

export async function passkey(mode, request, body = {}) {
  if (!window.isSecureContext || !window.PublicKeyCredential || !navigator.credentials) {
    throw new Error('패스키를 지원하는 브라우저와 HTTPS 주소를 사용하세요.');
  }
  const started = await request(`passkeys/${mode}/begin`, body);
  const options = started.options;
  const key = options.publicKey;
  key.challenge = decode(key.challenge);
  if (key.user) key.user.id = decode(key.user.id);
  for (const list of [key.allowCredentials, key.excludeCredentials]) {
    for (const credential of list || []) credential.id = decode(credential.id);
  }
  let result;
  try {
    result = await navigator.credentials[mode === 'register' ? 'create' : 'get'](options);
  } catch (error) {
    if (error.name === 'NotAllowedError' || error.name === 'AbortError') throw new Error('인증을 취소했거나 시간이 만료되었습니다.');
    if (error.name === 'InvalidStateError') throw new Error('이미 등록된 패스키입니다.');
    throw new Error('패스키 인증을 완료하지 못했습니다.');
  }
  if (!result) throw new Error('패스키 인증을 완료하지 못했습니다.');
  const response = {clientDataJSON: encode(result.response.clientDataJSON)};
  if (mode === 'register') {
    response.attestationObject = encode(result.response.attestationObject);
    response.transports = result.response.getTransports?.() || [];
  } else {
    response.authenticatorData = encode(result.response.authenticatorData);
    response.signature = encode(result.response.signature);
    response.userHandle = result.response.userHandle ? encode(result.response.userHandle) : null;
  }
  return request(`passkeys/${mode}/finish`, {ceremony: started.ceremony, credential: {
    id: result.id, rawId: encode(result.rawId), type: result.type,
    authenticatorAttachment: result.authenticatorAttachment,
    clientExtensionResults: result.getClientExtensionResults(), response
  }});
}

const button = document.getElementById('app-passkey');
if (button) {
  const flow = new URLSearchParams(location.search).get('flow');
  const status = document.getElementById('status');
  let reset = false;
  const request = async (path, body) => {
    const response = await fetch('/api/live/v3/web/' + path, {method: 'POST', headers: {'Content-Type':'application/json','X-Live-Sync-Web':'1'}, credentials:'same-origin', redirect:'error', body:JSON.stringify(body)});
    const data = await response.json();
    if (!response.ok) throw new Error(data.error === 'passkey_expired' ? '인증 요청이 만료되었습니다. 앱에서 다시 시작하세요.' : '패스키 인증을 완료하지 못했습니다.');
    return data;
  };
  request('passkeys/app', {flow}).then(data => {
    document.getElementById('device').textContent = '기기: ' + data.device_name;
    reset = data.purpose === 'e2ee-reset';
    if (reset) {
      document.title = 'Glitch Live Sync · 암호화 설정 초기화 인증';
      document.getElementById('purpose-title').textContent = '암호화 설정 초기화 인증';
      document.getElementById('purpose-description').textContent = data.email + ' 계정의 암호화 설정을 새로 시작하기 위한 본인 확인입니다. 인증 후 앱에서 초기화를 따로 확인합니다.';
      button.textContent = '패스키로 본인 확인';
    }
    button.disabled = false;
  }).catch(error => { status.textContent = error.message; });
  button.onclick = async () => {
    button.disabled = true;
    status.textContent = '';
    try {
      const data = await passkey('login', request, {flow});
      status.textContent = data.email + (reset ? ' · 본인 확인 완료. 앱으로 돌아가 초기화를 확인하세요.' : ' · 로그인 완료. 앱으로 돌아가세요.');
      button.hidden = true;
      history.replaceState(null, '', '/passkeys/app');
    } catch (error) {
      status.textContent = error.message;
      button.disabled = false;
    }
  };
}
