<script setup lang="ts">
import type {Device} from './api';
import {time} from './format';
import {endSession, state} from './store';

defineProps<{listId: string; title: string; devices: Device[] | undefined}>();
</script>

<template>
  <h3 :hidden="devices?.length === 0">{{ title }}</h3>
  <ul :id="listId">
    <li v-for="device in devices" :key="device.id">
      <div>
        <strong>{{ device.name }}{{ device.current ? ' · 현재 기기' : '' }}</strong>
        <small v-if="device.auth_type === 'device_key'">기기 API 키 · 만료 없음</small>
        <small v-else-if="device.auth_type === 'web_session'">웹 세션 · 만료 {{ time(device.expires_at) }}</small>
        <small v-else>액세스 토큰 · 만료 {{ time(device.access_expires) }}</small>
        <small>최근 연결 {{ time(device.last_seen) }}</small>
        <small v-if="device.auth_type !== 'device_key' && device.auth_type !== 'web_session'">갱신 토큰 · 만료 {{ time(device.expires_at) }}</small>
      </div>
      <button :disabled="state.busy" @click="endSession(device)">세션 종료</button>
    </li>
  </ul>
</template>
