import { readFileSync, readdirSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import react from '@vitejs/plugin-react'
import { defineConfig, type Plugin } from 'vite'

const backend = process.env.PISH_WEBUI_URL ?? 'http://127.0.0.1:8787'

/** Serve/emit PDF.js cmaps, standard fonts and wasm assets from node_modules. */
function pdfjsAssets(): Plugin {
  const require = createRequire(import.meta.url)
  const root = dirname(require.resolve('pdfjs-dist/package.json'))
  const dirs = ['cmaps', 'standard_fonts', 'wasm', 'iccs']
  const contentTypes: Record<string, string> = {
    '.wasm': 'application/wasm',
    '.js': 'text/javascript',
    '.json': 'application/json',
  }
  const contentType = (name: string) => {
    const dot = name.lastIndexOf('.')
    return (dot >= 0 && contentTypes[name.slice(dot)]) || 'application/octet-stream'
  }
  return {
    name: 'pish-pdfjs-assets',
    configureServer(server) {
      server.middlewares.use((req, res, next) => {
        const url = req.url?.split('?')[0] ?? ''
        if (!url.startsWith('/pdfjs/')) return next()
        let rel: string
        try {
          rel = decodeURIComponent(url.slice('/pdfjs/'.length))
        } catch {
          return next()
        }
        if (rel.includes('..') || rel.includes('\\')) return next()
        try {
          const data = readFileSync(join(root, rel))
          res.setHeader('Content-Type', contentType(rel))
          res.end(data)
        } catch {
          next()
        }
      })
    },
    generateBundle() {
      for (const dir of dirs) {
        for (const name of readdirSync(join(root, dir))) {
          const rel = `${dir}/${name}`
          this.emitFile({
            type: 'asset',
            fileName: `pdfjs/${rel}`,
            source: readFileSync(join(root, rel)),
          })
        }
      }
    },
  }
}

// https://vite.dev/config/
export default defineConfig({
  plugins: [react(), pdfjsAssets()],
  build: {
    chunkSizeWarningLimit: 1500,
    rolldownOptions: {
      output: {
        codeSplitting: {
          includeDependenciesRecursively: false,
          groups: [
            {
              name: 'preview-pdf',
              test: /[\\/]node_modules[\\/](pdfjs-dist)[\\/]/,
              priority: 60,
            },
            {
              name: 'preview-docs',
              test: /[\\/]node_modules[\\/](docx-preview|xlsx|jszip)[\\/]/,
              priority: 56,
            },
            {
              name: 'preview-json',
              test: /[\\/]node_modules[\\/](react-json-view-lite)[\\/]/,
              priority: 54,
            },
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
              // Only node_modules belongs in vendor, and CodeMirror plus its
              // language modes stay in their own lazy chunks.
              test: /^(?!.*(?:@codemirror[\\/]|@lezer[\\/]|@uiw[\\/](?:react-codemirror|codemirror-extensions))).*[\\/]node_modules[\\/]/,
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
