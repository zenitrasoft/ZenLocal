// Downloads the server binaries listed in stack.json into ./stack.
// Usage: node scripts/fetch-stack.mjs [name...]

import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync, readdirSync } from 'node:fs';
import { join, relative, resolve } from 'node:path';

const root = resolve(import.meta.dirname, '..');
const stack = JSON.parse(readFileSync(join(root, 'stack.json'), 'utf8'));
const cacheDir = join(root, '.cache');
const outDir = join(root, 'stack');

// Use the bsdtar in System32. Under Git Bash, GNU tar comes first in PATH and
// it can't read zip files.
const tar = join(process.env.SystemRoot || 'C:\\Windows', 'System32', 'tar.exe');

// Not shipped. Paths are relative to the component folder.
const prune = {
  apache: ['manual', 'cgi-bin', 'htdocs', 'include', 'lib', 'error/include'],
  php: ['dev', 'extras'],
  mariadb: ['include', 'lib/plugin/debug', 'mysql-test', 'sql-bench', 'share/mysql-test'],
  phpmyadmin: ['setup', 'examples', 'doc', 'sql/upgrade_column_info_4_3_0+.sql'],
};

async function download(name, item) {
  const file = join(cacheDir, item.url.split('/').pop());
  if (!existsSync(file)) {
    console.log(`${name}: downloading ${item.url}`);
    const res = await fetch(item.url, { redirect: 'follow' });
    if (!res.ok) throw new Error(`${name}: HTTP ${res.status}`);
    writeFileSync(file, Buffer.from(await res.arrayBuffer()));
  }

  const hash = createHash('sha256').update(readFileSync(file)).digest('hex');
  if (hash !== item.sha256.toLowerCase()) {
    rmSync(file);
    throw new Error(`${name}: checksum mismatch (got ${hash})`);
  }
  return file;
}

function install(name, item, file) {
  const target = join(outDir, name);
  rmSync(target, { recursive: true, force: true });

  if (item.file) {
    mkdirSync(target, { recursive: true });
    writeFileSync(join(target, item.file), readFileSync(file));
    return;
  }

  const tmp = join(outDir, `.${name}-tmp`);
  rmSync(tmp, { recursive: true, force: true });
  mkdirSync(tmp, { recursive: true });
  execFileSync(tar, ['-xf', file, '-C', tmp]);

  renameSync(item.strip ? join(tmp, item.strip) : tmp, target);
  rmSync(tmp, { recursive: true, force: true });

  for (const p of prune[name] || []) {
    rmSync(join(target, p), { recursive: true, force: true });
  }
  removeFiles(target, target);
}

function applyOverlay(name) {
  const src = join(root, 'overlay', name);
  if (existsSync(src)) cpSync(src, join(outDir, name), { recursive: true });
}

// PDBs, import libs and MariaDB's legacy mysql* tool copies (over half of
// MariaDB). mysqld.exe has to stay because mariadb-install-db runs it by that
// name.
const junk = [
  /\.pdb$/,
  /\.lib$/,
  /^bin\/mysql(?!d\.exe).*\.(exe|pl)$/,
  /^bin\/mariabackup\.exe$/,
  /^bin\/(sst_dump|mariadb-ldb|myrocks_hotbackup)/,
  /^lib\/plugin\/ha_rocksdb\.dll$/,
];

function removeFiles(base, dir) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, entry.name);
    const rel = relative(base, p).replaceAll('\\', '/');
    if (entry.isDirectory()) removeFiles(base, p);
    else if (junk.some((re) => re.test(rel))) rmSync(p);
  }
}

const wanted = process.argv.slice(2);
const names = wanted.length ? wanted : Object.keys(stack);

mkdirSync(cacheDir, { recursive: true });
mkdirSync(outDir, { recursive: true });

for (const name of names) {
  const item = stack[name];
  if (!item) throw new Error(`unknown component: ${name}`);
  const file = await download(name, item);
  install(name, item, file);
  applyOverlay(name);
  console.log(`${name} ${item.version}: ok`);
}

writeFileSync(
  join(outDir, 'versions.json'),
  JSON.stringify(Object.fromEntries(Object.entries(stack).map(([k, v]) => [k, v.version])), null, 2) + '\n',
);
