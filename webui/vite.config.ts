import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

const backend = process.env.PISH_WEBUI_URL ?? 'http://127.0.0.1:8787'

// https://vite.dev/config/
export default defineConfig({
  plugins: [react()],
  build: {
    chunkSizeWarningLimit: 1500,
    rolldownOptions: {
      output: {
        codeSplitting: {
          includeDependenciesRecursively: false,
          groups: [
            {
              name: 'vendor-react',
              test: /[\\/]node_modules[\\/](react|react-dom|scheduler)[\\/]/,
              priority: 40,
            },
            {
              name: 'vendor-motion',
              test: /[\\/]node_modules[\\/](motion|framer-motion|motion-dom|motion-utils)[\\/]/,
              priority: 35,
            },
            {
              name: 'vendor-markdown',
              test: /[\\/]node_modules[\\/](@ant-design[\\/]x-markdown|marked|dompurify|html-react-parser|katex)[\\/]/,
              priority: 30,
            },
            {
              name: 'vendor-antdx',
              test: /[\\/]node_modules[\\/]@ant-design[\\/]x[\\/]/,
              priority: 25,
            },
            {
              name: 'vendor-antd',
              test: /[\\/]node_modules[\\/](antd|@ant-design|@rc-component|rc-[^\\/]+)[\\/]/,
              priority: 20,
            },
            {
              name: 'vendor',
              test: /[\\/]node_modules[\\/]/,
              priority: 10,
            },
          ],
        },
      },
    },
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
