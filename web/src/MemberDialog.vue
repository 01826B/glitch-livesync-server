<script setup lang="ts">
import {computed, useTemplateRef, watch} from 'vue';
import {submitted} from './form';
import {bytes, count, time} from './format';
import StatusMessage from './StatusMessage.vue';
import {closeMember, deleteMember, state} from './store';
import SyncStats from './SyncStats.vue';

const dialog = useTemplateRef('dialog');
const removal = useTemplateRef('removal');
const removalForm = useTemplateRef('removalForm');

const member = computed(() => state.detail?.account);
const days = computed(() => state.detail?.traffic?.days ?? []);
const total = computed(() => days.value.reduce(
  (sum, day) => ({sent: sum.sent + day.sent, received: sum.received + day.received, requests: sum.requests + day.requests}),
  {sent: 0, received: 0, requests: 0}
));

function cancelRemoval() {
  if (removal.value) removal.value.open = false;
  removalForm.value?.reset();
}
watch(() => state.detail, detail => {
  cancelRemoval();
  if (detail) dialog.value?.showModal(); else dialog.value?.close();
}, {flush: 'post'});

function submit(event: Event) {
  if (member.value) deleteMember(member.value.id, submitted(event).data);
}

let pressedOutside = false;
function isOutside(event: MouseEvent) {
  const element = dialog.value;
  if (!element || event.target !== element) return false;
  const box = element.getBoundingClientRect();
  return event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom;
}
function click(event: MouseEvent) {
  if (pressedOutside && isOutside(event)) dialog.value?.close();
  pressedOutside = false;
}
</script>

<template>
  <dialog id="member-detail" ref="dialog" aria-labelledby="member-title" @pointerdown="pressedOutside = isOutside($event)" @click="click" @close="closeMember">
    <div class="section-heading"><h2 id="member-title">{{ member?.email }}</h2><button id="close-member-detail" :disabled="state.busy" @click="dialog?.close()">닫기</button></div>
    <template v-if="state.detail && member">
      <p id="member-meta" class="muted">{{ member.is_admin ? '관리자' : '회원' }} · 가입 {{ time(member.created_at) }}</p>
      <SyncStats id="member-summary" :counts="member" />
      <h3>로그인 세션</h3>
      <ul id="member-sessions">
        <li v-for="(device, index) in state.detail.sessions" :key="index"><div><strong>{{ device.name }}</strong><small>{{ device.web ? '웹' : '앱' }} · 최근 접속 {{ time(device.last_seen) }}</small></div></li>
      </ul>
      <p v-if="!state.detail.sessions.length" id="member-sessions-empty" class="muted">사용 중인 세션이 없습니다.</p>
      <h3>일별 데이터 사용량</h3>
      <p id="member-traffic-total" class="muted">{{ days.length ? `최근 30일 · 보냄 ${bytes(total.sent)} · 받음 ${bytes(total.received)} · 요청 ${count(total.requests)}건` : '데이터 없음' }}</p>
      <table v-if="days.length" id="member-traffic" class="traffic-table">
        <thead><tr><th scope="col">날짜</th><th scope="col">보냄</th><th scope="col">받음</th><th scope="col">요청</th></tr></thead>
        <tbody><tr v-for="day in [...days].reverse()" :key="day.day"><td>{{ day.day }}</td><td>{{ bytes(day.sent) }}</td><td>{{ bytes(day.received) }}</td><td>{{ count(day.requests) }}</td></tr></tbody>
      </table>
      <p id="member-activity">사용 중인 세션 {{ count(state.detail.active_sessions) }}개</p>
    </template>
    <details id="member-delete" ref="removal" :hidden="!member || member.is_admin || member.id === state.session?.account_id">
      <summary class="danger">회원 삭제</summary>
      <form id="member-delete-form" ref="removalForm" @submit.prevent="submit">
        <p class="muted">회원 계정·로그인 세션·패스키·서버 동기화 데이터가 영구 삭제됩니다. 기기에 저장된 데이터는 유지됩니다.</p>
        <label>삭제할 회원 아이디<input name="email" type="text" required maxlength="254" autocomplete="off"></label>
        <div class="actions"><button id="cancel-member-delete" type="button" :disabled="state.busy" @click="cancelRemoval">취소</button><button class="danger" :disabled="state.busy">회원 삭제</button></div>
      </form>
    </details>
    <StatusMessage v-if="state.detail" />
  </dialog>
</template>
