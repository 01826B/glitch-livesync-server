<script setup lang="ts">
import {ref} from 'vue';
import {send, type Request} from './api';
import {passkey} from './passkey';

const flow = new URLSearchParams(location.search).get('flow');
const device = ref('');
const resetEmail = ref<string | null>(null);
const status = ref('');
const ready = ref(false);
const done = ref(false);

const request: Request = async (path, body) => {
  const response = await send(path, body);
  const data = await response.json();
  if (!response.ok) throw new Error(data.error === 'passkey_expired' ? '인증 요청이 만료되었습니다. 앱에서 다시 시작하세요.' : '패스키 인증을 완료하지 못했습니다.');
  return data;
};
request<{device_name: string; purpose: string; email: string | null}>('passkeys/app', {flow}).then(data => {
  device.value = '기기: ' + data.device_name;
  if (data.purpose === 'e2ee-reset') {
    resetEmail.value = data.email ?? '';
    document.title = 'Glitch Live Sync · 암호화 설정 초기화 인증';
  }
  ready.value = true;
}).catch((error: Error) => { status.value = error.message; });

async function authenticate() {
  ready.value = false;
  status.value = '';
  try {
    const {email} = await passkey<{email: string}>('login', request, {flow});
    status.value = email + (resetEmail.value !== null ? ' · 본인 확인 완료. 앱으로 돌아가 초기화를 확인하세요.' : ' · 로그인 완료. 앱으로 돌아가세요.');
    done.value = true;
    history.replaceState(null, '', '/passkeys/app');
  } catch (error) {
    status.value = (error as Error).message;
    ready.value = true;
  }
}
</script>

<template>
  <h1 id="purpose-title">{{ resetEmail !== null ? '암호화 설정 초기화 인증' : '앱 로그인' }}</h1>
  <section class="card">
    <p id="device">{{ device }}</p>
    <p id="purpose-description">{{ resetEmail !== null ? resetEmail + ' 계정의 암호화 설정을 새로 시작하기 위한 본인 확인입니다. 인증 후 앱에서 초기화를 따로 확인합니다.' : '직접 시작한 앱 로그인 요청인지 확인하세요.' }}</p>
    <p id="status" role="status" aria-live="polite" v-text="status"></p>
    <button id="app-passkey" class="primary" :hidden="done" :disabled="!ready" @click="authenticate">{{ resetEmail !== null ? '패스키로 본인 확인' : '패스키로 앱 로그인' }}</button>
  </section>
  <a href="/">계정 관리 · 패스키 등록</a>
</template>
