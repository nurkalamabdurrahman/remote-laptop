import { defineConfig } from 'vite';

export default defineConfig({
  build: {
    outDir: '../host-agent/dist',
    emptyOutDir: true,
  },
  server: {
    host: '0.0.0.0',
    port: 5173,
    proxy: {
      '/ws': {
        target: 'ws://127.0.0.1:8080',
        ws: true,
      },
    },
  },
});
