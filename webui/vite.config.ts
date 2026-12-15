import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

const backend = process.env.PISH_WEBUI_URL ?? 'http://127.0.0.1:8787'

// https://vite.dev/config/
export default defineConfig({
  plugins: [react()],
  server: {
    cors: false,
    proxy: {
      '/api': {
        target: backend,
        ws: true,
        changeOrigin: true,
      },
    },
  },
})
