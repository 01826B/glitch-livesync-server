import vue from '@vitejs/plugin-vue';
import {defineConfig} from 'vitest/config';

export default defineConfig(({mode}) => ({
  plugins: [vue()],
  define: {__VUE_OPTIONS_API__: 'false'},
  server: {proxy: {'/api': 'http://127.0.0.1:8080'}},
  build: {
    emptyOutDir: mode === 'account',
    modulePreload: {polyfill: false},
    license: {fileName: 'licenses.md'},
    rolldownOptions: {
      input: `${mode}.html`,
      output: {entryFileNames: '[name].js'}
    }
  },
  test: {environment: 'happy-dom'}
}));
