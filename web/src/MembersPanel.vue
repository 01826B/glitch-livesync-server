<script setup lang="ts">
import {bytes, count} from './format';
import {openMember, reloadMembers, showMembers, state} from './store';
</script>

<template>
  <section id="members-panel" aria-labelledby="members-title">
    <div class="section-heading"><div><h2 id="members-title">회원 관리</h2><p id="member-count" class="muted">{{ state.members ? `전체 ${count(state.members.total)}명` : '' }}</p></div><button id="reload-members" :disabled="state.busy" @click="reloadMembers">갱신</button></div>
    <div id="members" class="member-grid">
      <button v-for="member in state.members?.accounts" :key="member.id" class="card member-card" :disabled="state.busy" @click="openMember(member.id)">
        <span class="member-email">{{ member.email }}</span>
        <span class="member-role">{{ member.is_admin ? '관리자' : '회원' }}</span>
        <span class="member-role">DB 용량 · {{ member.storage_bytes == null ? '—' : bytes(member.storage_bytes) }}</span>
        <span class="member-role">데이터 사용량 · 오늘 {{ bytes(member.traffic_today) }} · 최근 7일 {{ bytes(member.traffic_week) }}</span>
        <span class="sync-stats">
          <span><span class="member-stat-label">동기화된 회차</span><strong>{{ count(member.synced_chapters) }}</strong></span>
          <span><span class="member-stat-label">읽은 회차</span><strong>{{ count(member.read_chapters) }}</strong></span>
        </span>
      </button>
    </div>
    <div class="actions"><button id="members-previous" :hidden="state.memberPage === 0" :disabled="state.busy" @click="showMembers(state.memberPage - 1)">이전</button><button id="members-next" :hidden="!state.members?.has_more" :disabled="state.busy" @click="showMembers(state.memberPage + 1)">다음</button></div>
  </section>
</template>
