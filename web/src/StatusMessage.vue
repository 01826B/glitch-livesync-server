<script setup lang="ts">
import {state} from './store';
</script>

<template>
  <p id="status" role="status" aria-live="polite" :data-state="state.status.kind" v-text="state.status.text"></p>
</template>
