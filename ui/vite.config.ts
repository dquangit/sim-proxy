import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

// In dev, the UI runs on Vite's port and talks to `sim-proxy start` on 8899.
export default defineConfig({
  plugins: [react()],
  server: {
    proxy: {
      '/api': 'http://127.0.0.1:8899',
      '/ws': { target: 'ws://127.0.0.1:8899', ws: true },
    },
  },
});
