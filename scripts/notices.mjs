// Writes THIRD-PARTY-NOTICES.txt, which the installer puts next to ZenLocal.exe: the
// programs in stack\ and the Rust and JavaScript libraries built into ZenLocal, with
// their licenses.
//
//   npm run notices             write it
//   npm run notices -- --check  fail if it's out of date (npm run release does this)

import { spawnSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const stack = join(root, 'stack');
const out = join(root, 'THIRD-PARTY-NOTICES.txt');
const LICENSE_FILE = /^(licen[cs]e|copying|notice|copyright)/i;
const REPO = 'zenitrasoft/ZenLocal';
const appVersion = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8')).version;

function fail(msg) {
  console.error(msg);
  process.exit(1);
}

const text = (file) => readFileSync(file, 'utf8').replace(/\r\n/g, '\n').trim();

// Everything stack.json fetches has to be here, so a new program can't ship without its notice.
// A program whose source has to ship with it names its archive in stack.json instead.
const PROGRAMS = {
  apache: {
    name: 'Apache HTTP Server',
    license: 'Apache-2.0',
    build: 'Windows build by Apache Lounge',
    source: (v) => `https://archive.apache.org/dist/httpd/httpd-${v}.tar.gz`,
    files: ['apache/LICENSE.txt', 'apache/NOTICE.txt'],
  },
  php: {
    name: 'PHP',
    license: 'PHP-3.01',
    build: 'Windows build by the PHP project',
    source: (v) => `https://www.php.net/distributions/php-${v}.tar.gz`,
    files: ['php/license.txt'],
  },
  mariadb: {
    name: 'MariaDB Server',
    license: 'GPL-2.0',
    build: 'Windows build by the MariaDB Foundation',
    files: ['mariadb/COPYING', 'mariadb/THIRDPARTY'],
  },
  phpmyadmin: {
    name: 'phpMyAdmin',
    license: 'GPL-2.0',
    files: ['phpmyadmin/LICENSE'],
  },
  adminer: {
    name: 'Adminer',
    license: 'Apache-2.0 OR GPL-2.0',
    source: (v) => `https://github.com/vrana/adminer/archive/refs/tags/v${v}.tar.gz`,
    // The license is named in the file's header; the Apache 2.0 text comes with Apache.
    files: ['adminer/adminer.php', 'apache/LICENSE.txt'],
  },
  mailpit: {
    name: 'Mailpit',
    license: 'MIT',
    source: (v) => `https://github.com/axllent/mailpit/archive/refs/tags/v${v}.tar.gz`,
    files: ['mailpit/LICENSE'],
  },
  composer: {
    name: 'Composer',
    license: 'MIT',
    source: (v) => `https://github.com/composer/composer/archive/refs/tags/${v}.tar.gz`,
    files: ['composer/composer.phar'],
    // The license only exists inside the phar, so it's copied here.
    inline: () => {
      const phar = join(stack, 'composer', 'composer.phar').replaceAll('\\', '/');
      const run = spawnSync(join(stack, 'php', 'php.exe'), [
        '-n',
        '-r',
        `echo file_get_contents('phar://${phar}/LICENSE');`,
      ]);
      const license = run.stdout?.toString().trim();
      if (run.status !== 0 || !license) fail("Couldn't read the license in composer.phar.");
      return license.replace(/\r\n/g, '\n');
    },
  },
  cacert: {
    name: 'CA certificates (Mozilla, extracted by curl)',
    license: 'MPL-2.0',
    source: () => 'https://curl.se/docs/caextract.html',
    files: ['cacert/cacert.pem'],
  },
};

function programs() {
  const fetched = JSON.parse(readFileSync(join(root, 'stack.json'), 'utf8'));
  const unknown = Object.keys(fetched).filter((k) => !PROGRAMS[k]);
  if (unknown.length) fail(`No notice for ${unknown.join(', ')} in scripts/notices.mjs.`);
  return Object.entries(fetched).map(([key, { version, source }]) => {
    const p = PROGRAMS[key];
    if (!source && !p.source) fail(`No source for ${key} in stack.json or scripts/notices.mjs.`);
    for (const f of p.files) {
      if (!existsSync(join(stack, f))) fail(`stack\\${f} is missing, run npm run fetch-stack.`);
    }
    const lines = [`${p.name} ${version}`, `  License: ${p.license}`];
    if (p.build) lines.push(`  ${p.build}`);
    lines.push(`  Source: ${source?.url ?? p.source(version)}`);
    if (source) {
      lines.push(`  Also attached to this release: https://github.com/${REPO}/releases/tag/v${appVersion}`);
    }
    const shipped = p.files.filter((f) => !f.endsWith('.phar') && !f.endsWith('.php') && !f.endsWith('.pem'));
    if (shipped.length) {
      lines.push(`  License text: ${shipped.map((f) => `stack\\${f.replaceAll('/', '\\')}`).join(', ')}`);
    }
    if (p.inline) lines.push('', ...p.inline().split('\n').map((l) => `    ${l}`.trimEnd()));
    return lines.join('\n');
  });
}

/// The crates linked into ZenLocal.exe: normal dependencies for Windows, leaving out proc
/// macros, which only run while it's compiled.
function crates() {
  const run = spawnSync(
    'cargo',
    [
      'metadata',
      '--format-version', '1',
      '--locked',
      '--filter-platform', 'x86_64-pc-windows-msvc',
      '--manifest-path', join(root, 'src-tauri', 'Cargo.toml'),
    ],
    { maxBuffer: 256 * 1024 * 1024 },
  );
  if (run.status !== 0) fail(`cargo metadata failed:\n${run.stderr}`);
  const meta = JSON.parse(run.stdout);
  const packages = new Map(meta.packages.map((p) => [p.id, p]));
  const nodes = new Map(meta.resolve.nodes.map((n) => [n.id, n]));
  const macro = (p) => p.targets.some((t) => t.kind.includes('proc-macro'));
  const seen = new Set();
  const todo = [meta.resolve.root];
  while (todo.length) {
    const id = todo.pop();
    if (seen.has(id)) continue;
    seen.add(id);
    for (const dep of nodes.get(id).deps) {
      if (dep.dep_kinds.some((k) => k.kind === null) && !macro(packages.get(dep.pkg))) {
        todo.push(dep.pkg);
      }
    }
  }
  seen.delete(meta.resolve.root);
  return [...seen].map((id) => {
    const p = packages.get(id);
    return { name: p.name, version: p.version, license: p.license, authors: p.authors, dir: dirname(p.manifest_path) };
  });
}

/// The production dependencies in node_modules, which Vite bundles into the panel.
function npmPackages() {
  const found = new Map();
  const walk = (deps) => {
    for (const name of Object.keys(deps ?? {})) {
      if (found.has(name)) continue;
      const dir = join(root, 'node_modules', name);
      if (!existsSync(join(dir, 'package.json'))) fail(`node_modules\\${name} is missing, run npm ci.`);
      const pkg = JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8'));
      found.set(name, { name, version: pkg.version, license: pkg.license, authors: [pkg.author?.name ?? pkg.author].filter(Boolean), dir });
      walk(pkg.dependencies);
    }
  };
  walk(JSON.parse(readFileSync(join(root, 'package.json'), 'utf8')).dependencies);
  return [...found.values()];
}

/// Libraries with the same license text share one copy of it.
function libraries(title, intro, libs) {
  libs.sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));
  const texts = new Map();
  const bare = [];
  for (const lib of libs) {
    const files = readdirSync(lib.dir).filter((f) => LICENSE_FILE.test(f)).sort();
    if (!files.length) bare.push(lib);
    for (const f of files) {
      const body = text(join(lib.dir, f));
      if (!texts.has(body)) texts.set(body, []);
      texts.get(body).push(`${lib.name} ${lib.version}`);
    }
  }
  const parts = [
    heading(title),
    intro,
    '',
    ...libs.map((l) => `  ${l.name} ${l.version} (${l.license})`),
  ];
  if (bare.length) {
    parts.push(
      '',
      'These come without a license file. The license named above applies, with the',
      'copyright of their authors:',
      '',
      ...bare.map((l) => `  ${l.name} ${l.version}: ${l.authors.join(', ') || 'see the crate'}`),
    );
  }
  for (const [body, users] of texts) {
    parts.push('', `---- ${users.join(', ')} ----`, '', body);
  }
  return parts.join('\n');
}

function heading(title) {
  return `${title}\n${'='.repeat(title.length)}\n`;
}

const notices = [
  `ZenLocal ${appVersion} third-party notices`,
  '',
  'ZenLocal is licensed under the GNU General Public License v3.0 only, see LICENSE.',
  'It ships the programs below, each under its own license, and is built from the',
  'libraries listed after them.',
  '',
  '',
  heading('Programs in the stack folder'),
  programs().join('\n\n'),
  '',
  '',
  libraries(
    'Rust libraries in ZenLocal.exe',
    'From crates.io, where each one\'s source can be found under its name and version.',
    crates(),
  ),
  '',
  '',
  libraries('JavaScript libraries in the panel', 'From npmjs.com.', npmPackages()),
  '',
].join('\n');

if (process.argv.includes('--check')) {
  const current = existsSync(out) ? readFileSync(out, 'utf8').replace(/\r\n/g, '\n') : '';
  if (current !== notices) fail('THIRD-PARTY-NOTICES.txt is out of date: run npm run notices and commit it.');
  console.log('THIRD-PARTY-NOTICES.txt is up to date.');
} else {
  writeFileSync(out, notices);
  console.log(`Wrote ${out}`);
}
