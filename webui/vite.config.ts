import { createHash } from 'node:crypto'
import { readFileSync, readdirSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import react from '@vitejs/plugin-react'
import { defineConfig, type Plugin } from 'vite'

const backend = process.env.PISH_WEBUI_URL ?? 'http://127.0.0.1:8787'

const PDFJS_DIRS = ['cmaps', 'standard_fonts', 'wasm', 'iccs']
const pdfjsRoot = (() => {
  const require = createRequire(import.meta.url)
  return dirname(require.resolve('pdfjs-dist/package.json'))
})()

/**
 * Content-version the PDF.js static assets so the Rust server can cache both
 * `assets/*` and `pdfjs/<version>/*` as immutable without serving stale cmaps
 * or fonts after a dependency upgrade.
 */
function pdfjsAssetVersion(): string {
  const hash = createHash('sha256')
  for (const dir of PDFJS_DIRS) {
    for (const name of readdirSync(join(pdfjsRoot, dir)).sort()) {
      hash.update(dir).update('/').update(name).update('\0')
      hash.update(readFileSync(join(pdfjsRoot, dir, name)))
    }
  }
  return hash.digest('hex').slice(0, 10)
}

const PDFJS_VERSION = pdfjsAssetVersion()
export const PDFJS_ASSET_BASE = `/pdfjs/${PDFJS_VERSION}`

/** Serve/emit PDF.js cmaps, standard fonts and wasm assets from node_modules. */
function pdfjsAssets(): Plugin {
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
          if (rel.startsWith(`${PDFJS_VERSION}/`)) {
            rel = rel.slice(PDFJS_VERSION.length + 1)
          }
        } catch {
          return next()
        }
        if (rel.includes('..') || rel.includes('\\')) return next()
        try {
          const data = readFileSync(join(pdfjsRoot, rel))
          res.setHeader('Content-Type', contentType(rel))
          res.end(data)
        } catch {
          next()
        }
      })
    },
    generateBundle() {
      for (const dir of PDFJS_DIRS) {
        for (const name of readdirSync(join(pdfjsRoot, dir))) {
          const rel = `${dir}/${name}`
          this.emitFile({
            type: 'asset',
            fileName: `pdfjs/${PDFJS_VERSION}/${rel}`,
            source: readFileSync(join(pdfjsRoot, rel)),
          })
        }
      }
    },
  }
}

// https://vite.dev/config/
export default defineConfig({
  plugins: [react(), pdfjsAssets()],
  define: {
    __PDFJS_ASSET_BASE__: JSON.stringify(PDFJS_ASSET_BASE),
  },
  build: {
    target: 'es2020',
    // The remaining large static vendor chunk is Ant Design; the real size
    // gate is `pnpm check:bundle` (gzip budgets) in CI.
    chunkSizeWarningLimit: 900,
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
              name: 'preview-xlsx',
              test: /[\\/]node_modules[\\/]xlsx[\\/]/,
              priority: 58,
            },
            {
              name: 'preview-docx',
              test: /[\\/]node_modules[\\/]docx-preview[\\/]/,
              priority: 57,
            },
            {
              // JSZip is shared by the document previewers (word/excel), so it
              // gets its own chunk instead of being duplicated or tying the two
              // previewers to one another.
              name: 'preview-zip',
              test: /[\\/]node_modules[\\/](jszip|pako|lie|immediate|setimmediate|readable-stream)[\\/]/,
              priority: 55,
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
              name: 'vendor-highlight',
              test: /[\\/]node_modules[\\/]highlight\.js[\\/]/,
              priority: 28,
            },
            {
              name: 'vendor-antdx',
              test: /[\\/]node_modules[\\/]@ant-design[\\/]x[\\/]/,
              priority: 25,
            },
            {
              name: 'vendor-antd-icons',
              test: /[\\/]node_modules[\\/]@ant-design[\\/]icons(?:-svg)?[\\/]/,
              priority: 22,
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
          // Align the dev-server Origin with the proxied backend authority for
          // both HTTP requests and WebSocket upgrades.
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
