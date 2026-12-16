import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

const backend = process.env.PISH_WEBUI_URL ?? 'http://127.0.0.1:8787'

// https://vite.dev/config/
export default defineConfig({
  plugins: [react()],
  build: {
    // The shared React + antd runtime is one cacheable chunk (~393 kB gzip);
    // Cron/Settings/Subagent views are split into lazy chunks.
    chunkSizeWarningLimit: 1500,
  },
  server: {
    cors: false,
    proxy: {
      '/api': {
        target: backend,
        ws: true,
        changeOrigin: true,
        configure: (proxy) => {
          // Match the backend's origin guard: rewrite the dev-server Origin to
          // the backend authority for both HTTP and WebSocket upgrades.
          const rewriteOrigin = (proxyReq: { setHeader(name: string, value: string): void }) => {
            proxyReq.setHeader('origin', backend)
          }
          proxy.on('proxyReq', rewriteOrigin)
          proxy.on('proxyReqWs', rewriteOrigin)
        },
      },
    },
  },
})
