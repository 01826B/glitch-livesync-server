<script setup lang="ts">
import {computed} from 'vue';
import {bytes, count, time} from './format';
import {reloadInsights, state} from './store';

const items = computed(() => {
  const summary = state.insights?.summary;
  if (!summary) return [];
  const traffic = (label: string, amount: number) => {
    const [value, unit] = bytes(amount).split(' ');
    return {label, value, unit};
  };
  return [
    {label: '읽은 회차', value: count(summary.read_chapters), unit: ''},
    traffic('오늘 데이터 사용량', summary.traffic_today),
    traffic('최근 7일 데이터 사용량', summary.traffic_week)
  ];
});
</script>

<template>
  <section id="insights-panel" aria-labelledby="insights-title">
    <div class="section-heading"><div><h2 id="insights-title">통계</h2><p id="insights-updated" class="muted">{{ state.insights ? time(state.insights.generated_at) + ' 기준' : '' }}</p></div><button id="reload-insights" :disabled="state.busy" @click="reloadInsights">새로고침</button></div>
    <section class="card"><h3>전체 활동 리캡</h3><dl id="insights-summary" class="sync-stats"><div v-for="item in items" :key="item.label"><dt>{{ item.label }}</dt><dd>{{ item.value }}<small v-if="item.unit">{{ item.unit }}</small></dd></div></dl></section>
  </section>
</template>
