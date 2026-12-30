<script setup lang="ts">
import type {SyncCounts} from './api';
import {count} from './format';

defineProps<{counts: SyncCounts | null}>();
</script>

<template>
  <dl class="sync-stats">
    <div><dt>동기화된 회차</dt><dd>{{ counts ? count(counts.synced_chapters) : '—' }}</dd></div>
    <div><dt>읽은 회차</dt><dd>{{ counts ? count(counts.read_chapters) : '—' }}</dd></div>
  </dl>
</template>
