// Builds the signed installer and the updater's latest.json, and puts the source archives
// of the GPL-2.0 programs in stack.json next to them.
//
//   npm run release            build into release/<version>/
//   npm run release publish    upload that folder as a GitHub release
//   npm run release notes      print the notes the GitHub release gets
//
// The signing key comes from TAURI_SIGNING_PRIVATE_KEY, or else from
// %USERPROFILE%\.tauri\zenlocal.key.
// The password comes from TAURI_SIGNING_PRIVATE_KEY_PASSWORD or is asked for.
// Release notes are taken from the version's section in CHANGELOG.md.

import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { fetchSources, sourceArchives } from './sources.mjs';

const REPO = 'zenitrasoft/ZenLocal';
const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const version = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8')).version;
const tag = `v${version}`;
const out = join(root, 'release', version);
const exe = `ZenLocal_${version}_x64-setup.exe`;

// Under the notes on GitHub only; the update dialog shows them without it.
// The SmartScreen part goes once the installer is code-signed.
const NOTES_FOOTER = `The installer isn't code-signed yet, so Windows may say "Windows protected your PC". Click **More info**, then **Run anyway**.

MariaDB and phpMyAdmin ship under GPL-2.0; their source code is attached below.`;

function fail(msg) {
  console.error(msg);
  process.exit(1);
}

function notes() {
  const file = join(root, 'CHANGELOG.md');
  // A checkout with core.autocrlf has CRLF here.
  const text = existsSync(file) ? readFileSync(file, 'utf8').replace(/\r\n/g, '\n') : '';
  const start = text.indexOf(`## ${version}\n`);
  if (start < 0) fail(`CHANGELOG.md has no "## ${version}" section.`);
  const body = text.slice(start).split('\n').slice(1);
  const end = body.findIndex((line) => line.startsWith('## '));
  return (end < 0 ? body : body.slice(0, end)).join('\n').trim();
}

function releaseNotes() {
  return `${notes()}\n\n---\n\n${NOTES_FOOTER}`;
}

/// The minisign key ID in a public key or a signature, as Tauri stores them: base64 of the
/// minisign text, whose second line is base64 of the algorithm, the key ID and the rest.
function keyId(b64) {
  const line = Buffer.from(b64.trim(), 'base64').toString('utf8').split('\n')[1] ?? '';
  return Buffer.from(line, 'base64').subarray(2, 10).reverse().toString('hex').toUpperCase();
}

function askHidden(question) {
  return new Promise((resolve) => {
    const { stdin, stdout } = process;
    if (!stdin.isTTY) fail('Set TAURI_SIGNING_PRIVATE_KEY_PASSWORD, there is no terminal to ask in.');
    stdout.write(question);
    stdin.setRawMode(true);
    stdin.resume();
    stdin.setEncoding('utf8');
    let value = '';
    stdin.on('data', function onData(ch) {
      if (ch === '\r' || ch === '\n') {
        stdin.setRawMode(false);
        stdin.pause();
        stdin.off('data', onData);
        stdout.write('\n');
        resolve(value);
      } else if (ch === '\u0003') {
        process.exit(1);
      } else if (ch === '\b' || ch === '\u007f') {
        value = value.slice(0, -1);
      } else {
        value += ch;
      }
    });
  });
}

async function build() {
  const text = notes();
  let key = process.env.TAURI_SIGNING_PRIVATE_KEY;
  if (!key) {
    const file = join(homedir(), '.tauri', 'zenlocal.key');
    if (!existsSync(file)) fail(`Signing key not found: ${file}`);
    key = readFileSync(file, 'utf8').trim();
  }
  if (!existsSync(join(root, 'stack', 'versions.json'))) fail('stack\\ is missing, run npm run fetch-stack first.');
  const notices = spawnSync('node', [join(root, 'scripts', 'notices.mjs'), '--check'], { stdio: 'inherit' });
  if (notices.status !== 0) process.exit(1);
  await fetchSources(sourceArchives(), join(root, '.cache', 'source'), out).catch((e) => fail(e.message));

  const password =
    process.env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD ?? (await askHidden('Updater key password: '));

  const env = {
    ...process.env,
    TAURI_SIGNING_PRIVATE_KEY: key,
    TAURI_SIGNING_PRIVATE_KEY_PASSWORD: password,
  };
  delete env.TAURI_SIGNING_PRIVATE_KEY_PATH;

  // Fail fast on a bad key/password instead of after the full build.
  const probe = join(tmpdir(), 'zenlocal-sign-probe.txt');
  writeFileSync(probe, 'probe');
  const signed = spawnSync('npx', ['tauri', 'signer', 'sign', probe], { cwd: root, shell: true, env });
  const signedBy = signed.status === 0 ? keyId(readFileSync(`${probe}.sig`, 'utf8')) : null;
  rmSync(probe, { force: true });
  rmSync(`${probe}.sig`, { force: true });
  if (signed.status !== 0) fail('The updater key or its password is wrong.');
  // Installs only take updates signed by the key in tauri.conf.json, so any other key
  // would ship a release that no one can update to.
  const conf = JSON.parse(readFileSync(join(root, 'src-tauri', 'tauri.conf.json'), 'utf8'));
  const expected = keyId(conf.plugins.updater.pubkey);
  if (signedBy !== expected) fail(`The key signs as ${signedBy}, but tauri.conf.json expects ${expected}.`);

  const run = spawnSync('npx', ['tauri', 'build'], { cwd: root, stdio: 'inherit', shell: true, env });
  if (run.status !== 0) fail('tauri build failed.');

  const bundle = join(root, 'src-tauri', 'target', 'release', 'bundle', 'nsis');
  for (const f of [exe, `${exe}.sig`]) {
    if (!existsSync(join(bundle, f))) fail(`Missing ${f} in ${bundle}`);
  }

  mkdirSync(out, { recursive: true });
  copyFileSync(join(bundle, exe), join(out, exe));
  copyFileSync(join(bundle, `${exe}.sig`), join(out, `${exe}.sig`));

  const latest = {
    version,
    notes: text,
    pub_date: new Date().toISOString().replace(/\.\d+Z$/, 'Z'),
    platforms: {
      'windows-x86_64': {
        signature: readFileSync(join(out, `${exe}.sig`), 'utf8').trim(),
        url: `https://github.com/${REPO}/releases/download/${tag}/${exe}`,
      },
    },
  };
  writeFileSync(join(out, 'latest.json'), JSON.stringify(latest, null, 2) + '\n');
  console.log(`\nBuilt ${tag} in ${out}\nCheck it, then: npm run release publish`);
}

function publish() {
  const files = [exe, 'latest.json', ...sourceArchives().map((a) => a.file)];
  for (const f of files) {
    if (!existsSync(join(out, f))) fail(`Missing ${join(out, f)}, run npm run release first.`);
  }
  const run = spawnSync(
    'gh',
    [
      'release', 'create', tag,
      '--repo', REPO,
      '--title', `ZenLocal ${version}`,
      '--notes', releaseNotes(),
      ...files.map((f) => join(out, f)),
    ],
    { stdio: 'inherit' },
  );
  if (run.status !== 0) fail('gh release create failed.');
}

const cmd = process.argv[2];
if (!cmd) await build();
else if (cmd === 'publish') publish();
else if (cmd === 'notes') console.log(releaseNotes());
else fail('Usage: node scripts/release.mjs [publish | notes]');
