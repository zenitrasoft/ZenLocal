// The GPL-2.0 programs in stack.json (MariaDB, phpMyAdmin) name their source archive. It goes
// up with every release, so their source comes from the same place as the binaries.

import { createHash } from 'node:crypto';
import { copyFileSync, createReadStream, createWriteStream, existsSync, mkdirSync, readFileSync, renameSync, rmSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { Readable } from 'node:stream';
import { pipeline } from 'node:stream/promises';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');

export function sourceArchives() {
  const stack = JSON.parse(readFileSync(join(root, 'stack.json'), 'utf8'));
  return Object.entries(stack)
    .filter(([, item]) => item.source)
    .map(([name, { source }]) => ({ name, url: source.url, sha256: source.sha256, file: source.url.split('/').pop() }));
}

async function sha256(file) {
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(file)) hash.update(chunk);
  return hash.digest('hex');
}

/// Downloads each archive once into `cache`, checks it and copies it to `out`. Throws on a
/// failed download or a checksum that doesn't match, and leaves no file behind then.
export async function fetchSources(archives, cache, out) {
  mkdirSync(cache, { recursive: true });
  mkdirSync(out, { recursive: true });
  for (const a of archives) {
    const file = join(cache, a.file);
    if (!existsSync(file)) {
      console.log(`${a.name} source: downloading ${a.url}`);
      const res = await fetch(a.url, { redirect: 'follow' });
      if (!res.ok) throw new Error(`${a.name} source: HTTP ${res.status} from ${a.url}`);
      // Streamed, MariaDB's is over 200 MB.
      await pipeline(Readable.fromWeb(res.body), createWriteStream(`${file}.part`));
      renameSync(`${file}.part`, file);
    }
    const hash = await sha256(file);
    if (hash !== a.sha256.toLowerCase()) {
      rmSync(file);
      throw new Error(`${a.name} source: checksum mismatch (got ${hash}), deleted it.`);
    }
    copyFileSync(file, join(out, a.file));
  }
}
