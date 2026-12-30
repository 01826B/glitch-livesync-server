<script setup lang="ts">
import AccountPanel from './AccountPanel.vue';
import InsightsPanel from './InsightsPanel.vue';
import LoginForm from './LoginForm.vue';
import MemberDialog from './MemberDialog.vue';
import MembersPanel from './MembersPanel.vue';
import StatusMessage from './StatusMessage.vue';
import {logout, showAccount, showInsights, showMembers, start, state} from './store';

start();
</script>

<template>
  <header class="brand"><span class="mark" aria-hidden="true">g.</span><span>Glitch <b>Live Sync</b></span><span id="server-version" class="badge" aria-label="서버 버전">{{ state.version }}</span></header>
  <div class="intro"><h1>계정 관리</h1></div>
  <LoginForm :hidden="!!state.session" />
  <section id="signed" :hidden="!state.session">
    <div class="card account-heading"><div><h2 id="email">{{ state.session?.email }}{{ state.session?.is_admin ? ' · 관리자' : '' }}</h2></div><button id="logout" :disabled="state.busy" @click="logout">로그아웃</button></div>
    <nav v-if="state.session?.is_admin" id="admin-menu" class="actions account-menu" aria-label="계정 메뉴">
      <button id="show-account" :aria-pressed="state.panel === 'account'" :disabled="state.busy" @click="showAccount">계정</button>
      <button id="show-members" :aria-pressed="state.panel === 'members'" :disabled="state.busy" @click="showMembers()">회원 관리</button>
      <button id="show-insights" :aria-pressed="state.panel === 'insights'" :disabled="state.busy" @click="showInsights">통계</button>
    </nav>
    <AccountPanel :hidden="state.panel !== 'account'" />
    <template v-if="state.session?.is_admin">
      <MembersPanel :hidden="state.panel !== 'members'" />
      <InsightsPanel :hidden="state.panel !== 'insights'" />
    </template>
  </section>
  <MemberDialog />
  <StatusMessage v-if="!state.detail" />
</template>
