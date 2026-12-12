import { defineConfig } from 'vite';

export default defineConfig({
  clearScreen: false,
  server: {
    port: 1431,
    strictPort: true,
    watch: {
      ignored: ['**/src-tauri/**', '**/stack/**'],
    },
  },
  build: {
    target: 'es2022',
  },
});
