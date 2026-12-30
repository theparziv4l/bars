import { readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { extname, join, resolve } from 'node:path';

const DIST = resolve(import.meta.dir, 'dist');
const EXTS = new Set(['.js', '.css', '.html', '.svg']);

function walk(dir) {
  let count = 0;
  let rawTotal = 0;
  let gzTotal = 0;

  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    const st = statSync(full);
    if (st.isDirectory()) {
      const sub = walk(full);
      count += sub.count;
      rawTotal += sub.rawTotal;
      gzTotal += sub.gzTotal;
      continue;
    }
    if (!EXTS.has(extname(entry))) continue;

    const bytes = readFileSync(full);
    const gz = Bun.gzipSync(bytes, { level: 9 });
    writeFileSync(`${full}.gz`, gz);
    count += 1;
    rawTotal += bytes.byteLength;
    gzTotal += gz.byteLength;
  }

  return { count, rawTotal, gzTotal };
}

const { count, rawTotal, gzTotal } = walk(DIST);
const kb = (n) => (n / 1024).toFixed(1);
console.log(`gzip-dist: ${count} files (${kb(rawTotal)} KB -> ${kb(gzTotal)} KB)`);
