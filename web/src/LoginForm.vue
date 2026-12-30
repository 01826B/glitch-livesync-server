<script setup lang="ts">
import {submitted} from './form';
import {login, loginWithPasskey, register, state} from './store';

function submit(event: Event) {
  const {form, action, data} = submitted(event);
  const done = () => { (form.elements.namedItem('password') as HTMLInputElement).value = ''; };
  if (action === 'login') login(data, done);
  else if (action === 'register') register(data, done);
}
</script>

<template>
  <form id="auth" class="card auth-card" @submit.prevent="submit">
    <fieldset>
      <legend>로그인</legend>
      <label>아이디<input name="email" type="text" required autocomplete="username" maxlength="254" placeholder="아이디"></label>
      <label>비밀번호<input name="password" type="password" required autocomplete="current-password" maxlength="1024" aria-describedby="password-hint" placeholder="비밀번호를 입력하세요"></label>
      <p id="password-hint" class="hint">가입 비밀번호: 15자 이상</p>
      <div class="actions"><button name="action" value="login" class="primary" :disabled="state.busy">로그인</button><button name="action" value="register" :disabled="state.busy">회원가입</button></div>
      <div id="passkey-login" class="actions" :hidden="!state.passkeysSupported"><button id="login-passkey" type="button" :disabled="state.busy" @click="loginWithPasskey">패스키로 로그인</button></div>
    </fieldset>
  </form>
</template>
