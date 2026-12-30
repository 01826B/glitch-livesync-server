<script setup lang="ts">
import DeviceList from './DeviceList.vue';
import {submitted} from './form';
import {addPasskey, changePassword, deleteAccount, deletePasskey, reloadAccount, rename, state} from './store';
import SyncStats from './SyncStats.vue';

function submit(event: Event, send: (form: object, done: () => void) => void) {
  const {data, reset} = submitted(event);
  send(data, reset);
}
function submitDelete(event: Event) {
  const {data: {confirm, ...data}, reset} = submitted(event);
  deleteAccount(data, reset);
}
</script>

<template>
  <section id="account-panel">
    <section class="card" aria-labelledby="stats-title">
      <h2 id="stats-title">동기화 통계</h2>
      <SyncStats :counts="state.counts" />
      <p class="muted">서버에 반영된 기록 기준 · 기기에만 있는 회차는 제외</p>
    </section>
    <section class="card">
      <div class="section-heading"><div><h2>연결된 기기</h2><p class="muted">계정에 연결된 앱 기기와 웹 로그인 세션입니다.</p></div><button id="reload" :disabled="state.busy" @click="reloadAccount">갱신</button></div>
      <DeviceList list-id="devices" title="앱" :devices="state.devices?.filter(device => !device.web)" />
      <DeviceList list-id="web-devices" title="웹" :devices="state.devices?.filter(device => device.web)" />
    </section>
    <section id="passkey-settings" class="card" :hidden="!state.passkeysSupported">
      <h2>패스키</h2>
      <form id="passkey-register" @submit.prevent="submit($event, addPasskey)"><label>이름<input name="name" maxlength="100" placeholder="패스키"></label><button :disabled="state.busy">패스키 추가</button></form>
      <ul id="passkeys"><li v-for="credential in state.passkeys" :key="credential.id"><span>{{ credential.name }}</span><button :disabled="state.busy" @click="deletePasskey(credential.id)">삭제</button></li></ul>
    </section>
    <div class="settings-grid">
      <form id="username" class="card" @submit.prevent="submit($event, rename)"><fieldset><legend>아이디 변경</legend><label>새 아이디<input name="username" required maxlength="254" autocomplete="username"></label><p class="hint">영문·숫자·마침표·밑줄·하이픈 3~64자. 기존 이메일 아이디도 사용할 수 있습니다.</p><label :hidden="!state.hasPassword">현재 비밀번호<input name="password" type="password" :required="state.hasPassword" autocomplete="current-password"></label><button class="primary" :disabled="state.busy">아이디 변경</button></fieldset></form>
      <form id="password" class="card" @submit.prevent="submit($event, changePassword)"><fieldset><legend>비밀번호 변경</legend><p class="muted">로그인된 기기와 웹 세션은 유지됩니다.</p><label :hidden="!state.hasPassword">현재 비밀번호<input name="password" type="password" :required="state.hasPassword" autocomplete="current-password"></label><label>새 비밀번호<input name="new_password" type="password" required minlength="15" maxlength="1024" autocomplete="new-password" placeholder="15자 이상"></label><button class="primary" :disabled="state.busy">비밀번호 변경</button></fieldset></form>
      <form id="delete" class="card" @submit.prevent="submitDelete"><fieldset><legend>계정 삭제</legend><p class="muted">계정과 모든 기기 세션이 영구 삭제됩니다.</p><label :hidden="!state.hasPassword">비밀번호<input name="password" type="password" :required="state.hasPassword" autocomplete="current-password"></label><label class="checkbox"><input name="confirm" type="checkbox" required>영구 삭제에 동의합니다</label><button class="danger" :disabled="state.busy">계정 삭제</button></fieldset></form>
    </div>
  </section>
</template>
