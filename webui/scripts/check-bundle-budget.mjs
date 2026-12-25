import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { gzipSync } from 'node:zlib';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const out = (line) => process.stdout.write(`${line}\n`);
const fail = (line) => process.stderr.write(`${line}\n`);

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const dist = resolve(root, 'dist');
const indexHtmlPath = resolve(dist, 'index.html');

if (!existsSync(indexHtmlPath)) {
  fail('dist/index.html missing; run `pnpm build` before the bundle budget check.');
  process.exit(1);
}

const html = readFileSync(indexHtmlPath, 'utf8');
const refs = new Set();
for (const match of html.matchAll(
  /<(?:script[^>]+src|link[^>]+rel="(?:modulepreload|stylesheet)"[^>]+href)="([^"]+)"/g,
)) {
  refs.add(match[1]);
}

function gzipBytes(path) {
  return gzipSync(readFileSync(path)).length;
}

let initialJs = 0;
let initialCss = 0;
let initialOther = 0;
const rows = [];
const forbiddenInitial =
  /(?:vendor-motion|vendor-markdown|vendor-highlight|preview-pdf|preview-xlsx|preview-docx|preview-zip|preview-json)/;
const violations = [];

for (const ref of refs) {
  if (!ref.startsWith('/')) continue;
  const relative = ref.replace(/^\//, '').split('?')[0];
  const file = resolve(dist, relative);
  if (!existsSync(file)) {
    violations.push(`referenced asset missing from dist: ${relative}`);
    continue;
  }
  const size = gzipBytes(file);
  if (/\.js$/.test(relative)) {
    initialJs += size;
    if (forbiddenInitial.test(relative)) {
      violations.push(`heavy lazy chunk is preloaded on first paint: ${relative}`);
    }
  } else if (/\.css$/.test(relative)) {
    initialCss += size;
  } else {
    initialOther += size;
  }
  rows.push({ file: relative, gzip: size });
}

rows.sort((a, b) => b.gzip - a.gzip);
out('Initial preload budget (gzip):');
for (const row of rows) {
  out(`  ${(row.gzip / 1024).toFixed(1).padStart(7)} kB  ${row.file}`);
}
out(
  `  ${(initialJs / 1024).toFixed(1).padStart(7)} kB  total initial JS\n` +
    `  ${(initialCss / 1024).toFixed(1).padStart(7)} kB  total initial CSS\n` +
    `  ${(initialOther / 1024).toFixed(1).padStart(7)} kB  other initial assets`,
);

const budgets = {
  initialJsGzip: 500 * 1024,
  initialCssGzip: 80 * 1024,
  maxChunkGzip: 300 * 1024,
};

if (initialJs > budgets.initialJsGzip) {
  violations.push(
    `initial JS gzip ${(initialJs / 1024).toFixed(1)} kB exceeds budget ${budgets.initialJsGzip / 1024} kB`,
  );
}
if (initialCss > budgets.initialCssGzip) {
  violations.push(
    `initial CSS gzip ${(initialCss / 1024).toFixed(1)} kB exceeds budget ${budgets.initialCssGzip / 1024} kB`,
  );
}

// Per-chunk ceiling for all emitted JS assets (lazy preview chunks included).
const assetDir = resolve(dist, 'assets');
if (existsSync(assetDir)) {
  for (const name of readdirSync(assetDir)) {
    if (!name.endsWith('.js')) continue;
    const size = gzipBytes(resolve(assetDir, name));
    if (size > budgets.maxChunkGzip) {
      violations.push(
        `chunk ${name} is ${(size / 1024).toFixed(1)} kB gzip (limit ${budgets.maxChunkGzip / 1024} kB)`,
      );
    }
  }
}

if (violations.length > 0) {
  fail('\nBundle budget failed:');
  for (const violation of violations) fail(`  - ${violation}`);
  process.exit(1);
}
out('\nBundle budget OK.');
