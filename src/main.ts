import { getVersion } from '@tauri-apps/api/app';
import { Channel, invoke } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';

type Name = 'apache' | 'mariadb';

interface Server {
  running: boolean;
  crashed: boolean;
  port: number;
}

interface Status {
  apache: Server;
  mariadb: Server;
  versions: Record<string, string>;
  www: string;
  root: string;
  base_url: string;
  tld: string;
  projects: { name: string; url: string; shared: boolean }[];
  last_backup: string | null;
  backup_error: string | null;
  hosts_declined: boolean;
  https_port: number | null;
  mail: number | null;
  mail_problem: string | null;
}

interface Problem {
  message: string;
  service?: Name;
  port?: number;
  free_port?: number;
  missing?: boolean;
}

const label: Record<Name, string> = { apache: 'Apache', mariadb: 'MariaDB' };
const $ = <T extends HTMLElement>(sel: string) => document.querySelector<T>(sel)!;

const systemDark = matchMedia('(prefers-color-scheme: dark)');

function isDark() {
  const picked = document.documentElement.dataset.theme;
  return picked ? picked === 'dark' : systemDark.matches;
}

function showThemeButton() {
  const dark = isDark();
  const btn = $('#theme');
  btn.title = dark ? 'Light theme' : 'Dark theme';
  btn.querySelector('use')!.setAttribute('href', dark ? '#i-sun' : '#i-moon');
}

try {
  const picked = localStorage.getItem('theme');
  if (picked === 'light' || picked === 'dark') document.documentElement.dataset.theme = picked;
} catch {
  // Without storage the system theme is used.
}
showThemeButton();
systemDark.addEventListener('change', showThemeButton);

$('#theme').addEventListener('click', () => {
  const theme = isDark() ? 'light' : 'dark';
  document.documentElement.dataset.theme = theme;
  try {
    localStorage.setItem('theme', theme);
  } catch {
    // The choice then only lasts until the app closes.
  }
  showThemeButton();
});

let status: Status | null = null;
let busy: string | null = null;
let problem: Problem | null = null;
let update: { version: string; ready: boolean } | null = null;
let notice: string | null = null;
const ASKING_WINDOWS = 'Waiting for Windows...';
let hostsLater = false;
// 0 to 1 while a download or import is running.
let progress: number | null = null;

function toProblem(e: unknown): Problem {
  if (typeof e === 'object' && e && 'message' in e) return e as Problem;
  return { message: String(e) };
}

function button(text: string, onClick: () => void, cls = '') {
  const b = document.createElement('button');
  b.textContent = text;
  if (cls) b.className = cls;
  b.disabled = busy !== null;
  b.addEventListener('click', onClick);
  return b;
}

function icon(id: string, cls = '') {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  if (cls) svg.setAttribute('class', cls);
  const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
  use.setAttribute('href', `#i-${id}`);
  svg.append(use);
  return svg;
}

function mono(text: string) {
  const el = document.createElement('span');
  el.className = 'mono';
  el.textContent = text;
  return el;
}

// The banner is only for things the user has to decide on. The hero card shows
// everything else.
function renderBanner(s: Status) {
  const banner = $('#banner');
  const text = $('#banner-text');
  const actions = $('#banner-actions');
  actions.replaceChildren();
  text.textContent = '';

  let kind = 'info';
  const crashed = (['apache', 'mariadb'] as Name[]).find((n) => s[n].crashed);

  if (busy) {
    // The hero card already shows progress.
  } else if (problem) {
    kind = 'danger';
    text.textContent = problem.message;
    const svc = problem.service;
    if (svc && problem.free_port) {
      const port = problem.free_port;
      actions.append(button(`Use port ${port}`, () => usePort(svc, port), 'strong'));
    }
    if (problem.missing) {
      const versions = () => $<HTMLButtonElement>('[data-versions="mariadb"]').click();
      actions.append(button('MariaDB versions', versions, 'strong'));
    } else if (svc && !problem.port) {
      actions.append(button('Show log', () => open(`log:${svc}`)));
      if (svc === 'mariadb' && s.last_backup) actions.append(button('Restore backup', openRecover));
    }
    if (svc) actions.append(button('Try again', () => run(() => startAll([svc]))));
  } else if (crashed) {
    kind = 'danger';
    text.textContent = `${label[crashed]} stopped unexpectedly. The log usually says why.`;
    actions.append(button('Show log', () => open(`log:${crashed}`)));
    if (crashed === 'mariadb' && s.last_backup) actions.append(button('Restore backup', openRecover));
    actions.append(button('Start again', () => run(() => startAll([crashed])), 'strong'));
  } else if (notice) {
    kind = 'success';
    text.textContent = notice;
    actions.append(button('OK', () => {
      notice = null;
      render();
    }));
  } else if (s.hosts_declined && s.apache.running && !hostsLater) {
    // Pointless while Apache is stopped, since no address works then.
    text.textContent = "Windows didn't allow the .test addresses, so projects open at .localhost for now.";
    actions.append(
      button('Later', () => {
        hostsLater = true;
        render();
      }),
      button('Ask again', () => {
        busy = ASKING_WINDOWS;
        run(() => invoke('allow_test_domains'));
      }, 'strong'),
    );
  } else if (update) {
    const later = button('Later', () => {
      update = null;
      render();
    });
    if (update.ready) {
      text.textContent = `ZenLocal ${update.version} is ready to install. The servers stop for a moment and ZenLocal opens again.`;
      actions.append(later, button('Install now', installUpdate, 'strong'));
    } else {
      text.textContent = `ZenLocal ${update.version} is available.`;
      actions.append(button("What's new", () => open('releases')), later, button('Download', downloadUpdate, 'strong'));
    }
  }

  banner.className = `banner ${kind}`;
  banner.hidden = !text.textContent;
}

const mailTitle = $('#open-mail').title;

function renderHero(s: Status) {
  const all = s.apache.running && s.mariadb.running;
  const any = s.apache.running || s.mariadb.running;
  const attention = problem !== null || s.apache.crashed || s.mariadb.crashed;

  const hero = $('#hero');
  hero.className = `hero${busy ? ' busy' : ''}${attention ? ' alert' : all ? ' on' : any ? ' part' : ''}`;

  const power = $<HTMLButtonElement>('#main');
  power.disabled = busy !== null;
  power.title = all ? 'Stop the servers' : 'Start the servers';

  const headline = $('#headline');
  const subline = $('#subline');
  subline.replaceChildren();

  if (busy) {
    headline.textContent = busy;
    subline.textContent =
      busy === ASKING_WINDOWS
        ? 'Answer the permission prompt Windows shows.'
        : progress === null
          ? 'This takes a few seconds.'
          : 'You can keep working, the servers stay up.';
  } else if (attention) {
    const name = problem?.service ?? (['apache', 'mariadb'] as Name[]).find((n) => s[n].crashed);
    headline.textContent = name ? `${label[name]} needs a look` : 'Something needs a look';
    subline.textContent = 'The message above says what happened and what you can do.';
  } else if (all) {
    headline.textContent = 'All servers running';
    subline.append(
      'Projects in ',
      mono(s.www),
      ' open at ',
      mono(`name.${s.tld}${s.base_url.replace(/^https?:\/\/localhost/, '')}`),
    );
  } else if (s.apache.running) {
    headline.textContent = 'Apache is running';
    subline.textContent = 'Press the button to start MariaDB too.';
  } else if (s.mariadb.running) {
    headline.textContent = 'MariaDB is running';
    subline.textContent = 'Press the button to start Apache too.';
  } else {
    headline.textContent = 'Servers stopped';
    subline.textContent = 'Press the button to start Apache, PHP and MariaDB.';
  }

  const openMail = $('#open-mail');
  openMail.hidden = s.mail === null && !s.mail_problem;
  openMail.classList.toggle('failed', !!s.mail_problem);
  openMail.title = s.mail_problem ?? mailTitle;
  // The browser would show whatever holds the port instead.
  $('[data-open="mail"]').toggleAttribute('disabled', !!s.mail_problem);
  $('#mail-count').textContent = s.mail_problem ? '!' : s.mail ? String(s.mail) : '';

  const bar = $('#progress');
  bar.hidden = progress === null;
  bar.querySelector('span')!.style.width = `${Math.round((progress ?? 0) * 100)}%`;
}

function renderServer(name: Name, s: Status) {
  const server = s[name];
  const card = $(`.service[data-name="${name}"]`);
  const failed = (problem?.service === name || server.crashed) && !server.running;

  card.classList.toggle('running', server.running);
  card.classList.toggle('failed', failed);
  for (const el of card.querySelectorAll<HTMLElement>('[data-version]')) {
    el.textContent = s.versions[el.dataset.version!] ?? '';
  }
  for (const b of card.querySelectorAll<HTMLButtonElement>('[data-versions]')) b.disabled = busy !== null;
  card.querySelector('[data-state]')!.textContent = server.running
    ? name === 'apache' && s.https_port
      ? `Running on ${server.port} · ${s.https_port}`
      : `Running on port ${server.port}`
    : failed
      ? 'Not running'
      : 'Stopped';

  const toggle = card.querySelector<HTMLInputElement>('[data-toggle]')!;
  toggle.checked = server.running;
  toggle.disabled = busy !== null;
  card.querySelector<HTMLButtonElement>('[data-restart]')!.disabled = busy !== null || !server.running;
  card.querySelector<HTMLButtonElement>('[data-log]')!.disabled = busy !== null;
}

function hue(name: string) {
  let h = 0;
  for (const c of name) h = (h * 31 + c.charCodeAt(0)) % 360;
  return h;
}

function renderProjects(s: Status) {
  const grid = $('#projects');
  grid.replaceChildren();

  for (const { name, url: href, shared } of s.projects) {
    // Buttons can't be nested, so the share and more buttons sit next to the
    // tile inside a wrapper.
    const wrap = document.createElement('div');
    wrap.className = 'tile-wrap';
    const tile = document.createElement('button');
    tile.className = 'tile';
    tile.disabled = busy !== null;
    tile.title = `Open ${name}`;

    const avatar = document.createElement('span');
    avatar.className = 'avatar';
    avatar.textContent = name.charAt(0);
    const h = hue(name);
    avatar.style.background = `linear-gradient(135deg, hsl(${h} 70% 55%), hsl(${(h + 30) % 360} 65% 42%))`;

    const text = document.createElement('span');
    text.className = 'tile-text';
    const title = document.createElement('strong');
    title.textContent = name;
    const url = document.createElement('span');
    url.textContent = decodeURI(href.replace(/^https?:\/\//, '').replace(/\/$/, ''));
    text.append(title, url);

    tile.append(avatar, text);
    tile.addEventListener('click', () => openSite(`project:${name}`));

    const share = document.createElement('button');
    share.className = `icon-btn share${shared ? ' on' : ''}`;
    share.disabled = busy !== null;
    share.title = shared ? `${name} is open to your network` : `Open ${name} on your phone`;
    share.append(icon('phone'));
    share.addEventListener('click', () => openShare(name));

    const more = document.createElement('button');
    more.className = 'icon-btn more';
    more.disabled = busy !== null;
    more.title = 'Copy or remove';
    more.append(icon('more'));
    more.addEventListener('click', (e) => {
      e.stopPropagation();
      openProjectMenu(name, more);
    });

    wrap.append(tile, more, share);
    grid.append(wrap);
  }

  if (s.projects.length === 0) {
    const empty = document.createElement('p');
    empty.className = 'empty';
    empty.textContent = 'No projects yet. Create one, or copy a folder into the projects folder.';
    grid.append(empty);
  }

  const add = document.createElement('button');
  add.className = 'tile new';
  add.append(icon('plus'), 'New project');
  add.addEventListener('click', openNewProject);
  grid.append(add);

  $('#projects-hint').hidden = s.projects.length === 0 || s.projects.length > 3;
  $('#project-count').textContent = String(s.projects.length);
  $('#www').textContent = s.www;
}

function when(label: string) {
  const [date, time] = label.split(' ');
  const day = (offset: number) => {
    const d = new Date(Date.now() - offset * 86400000);
    return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
  };
  if (date === day(0)) return `today, ${time}`;
  if (date === day(1)) return `yesterday, ${time}`;
  return label;
}

function renderStatusBar(s: Status) {
  const all = s.apache.running && s.mariadb.running;
  const any = s.apache.running || s.mariadb.running;
  const attention = problem !== null || s.apache.crashed || s.mariadb.crashed;
  const count = Number(s.apache.running) + Number(s.mariadb.running);

  const state = $('#sb-state');
  state.querySelector('.dot')!.className = `dot${attention ? ' alert' : all ? ' on' : any ? ' part' : ''}`;
  state.querySelector('span')!.textContent = attention
    ? 'Needs attention'
    : `${count} of 2 servers running`;
  $('#sb-root').textContent = s.root;
}

function render() {
  const s = status;
  if (!s) return;

  renderBanner(s);
  renderHero(s);
  renderServer('apache', s);
  renderServer('mariadb', s);
  renderProjects(s);
  renderStatusBar(s);

  $('#db-host').textContent = `127.0.0.1:${s.mariadb.port}`;
  const lastBackup = $('#last-backup');
  lastBackup.textContent = s.backup_error
    ? 'The last backup had a problem'
    : s.last_backup
      ? `Last one ${when(s.last_backup)}`
      : 'Daily, while MariaDB runs';
  lastBackup.classList.toggle('failed', !!s.backup_error);
  $('#open-backups').classList.toggle('failed', !!s.backup_error);
  $('#backup-error').textContent = s.backup_error ?? '';
}

// Redrawing replaces the buttons, which swallows a click that is in progress.
// So redraw only when something changed, or once a minute to keep the relative
// "Last one ..." time current.
let drawn = '';
let drawnAt = 0;

async function refresh() {
  try {
    status = await invoke<Status>('status');
  } catch (e) {
    problem = toProblem(e);
  }
  const now = JSON.stringify([status, problem, notice, busy]);
  if (now === drawn && Date.now() - drawnAt < 60_000) return;
  drawn = now;
  drawnAt = Date.now();
  render();
}

async function run(task: () => Promise<unknown>) {
  problem = null;
  notice = null;
  busy = busy ?? 'Working...';
  render();
  // The busy card is up now, so the redraw after the task has to happen even if
  // the status didn't change.
  drawn = '';
  try {
    await task();
  } catch (e) {
    problem = toProblem(e);
  } finally {
    busy = null;
    progress = null;
    await refresh();
  }
}

// MariaDB goes first because a site may connect to it on its very first request.
async function startAll(names: Name[] = ['mariadb', 'apache']) {
  for (const name of names) {
    if (status?.[name].running) continue;
    busy = `Starting ${label[name]}...`;
    render();
    await invoke('start', { name });
    await refresh();
  }
}

function restart(name: Name) {
  return run(async () => {
    busy = `Restarting ${label[name]}...`;
    await invoke('stop', { name });
    // Without a fresh status, startAll would still see it as running and skip it.
    await refresh();
    await startAll([name]);
  });
}

async function stopAll() {
  busy = 'Stopping the servers...';
  render();
  for (const name of ['apache', 'mariadb'] as Name[]) await invoke('stop', { name });
}

async function usePort(name: Name, port: number) {
  if (!status) return;
  // With HTTPS on, problem.port tells which of Apache's two ports is taken.
  const https = name === 'apache' && problem?.port != null && problem.port === status.https_port;
  const httpPort = name === 'apache' && !https ? port : status.apache.port;
  const httpsPort = https ? port : (status.https_port ?? 443);
  const dbPort = name === 'mariadb' ? port : status.mariadb.port;
  await run(async () => {
    await invoke('set_ports', { httpPort, httpsPort, dbPort });
    await startAll([name]);
  });
}

function open(target: string) {
  invoke('open', { target }).catch((e) => {
    problem = toProblem(e);
    render();
  });
}

async function openSite(target: string) {
  if (status && !(status.apache.running && status.mariadb.running)) {
    await run(() => startAll());
    if (problem) return;
  }
  open(target);
}

$('#main').addEventListener('click', () => {
  const all = status?.apache.running && status?.mariadb.running;
  run(all ? stopAll : () => startAll());
});

for (const card of document.querySelectorAll<HTMLElement>('.service')) {
  const name = card.dataset.name as Name;
  card.querySelector('[data-log]')!.addEventListener('click', () => open(`log:${name}`));
  card.querySelector('[data-restart]')!.addEventListener('click', () => restart(name));
  const toggle = card.querySelector<HTMLInputElement>('[data-toggle]')!;
  toggle.addEventListener('change', () => {
    if (toggle.checked) {
      run(() => startAll([name]));
    } else {
      run(async () => {
        busy = `Stopping ${label[name]}...`;
        render();
        await invoke('stop', { name });
      });
    }
  });
}

for (const btn of document.querySelectorAll<HTMLButtonElement>('[data-open]')) {
  const target = btn.dataset.open!;
  const needsServers = ['phpmyadmin', 'adminer', 'site'].includes(target);
  btn.addEventListener('click', () => (needsServers ? openSite(target) : open(target)));
}

for (const btn of document.querySelectorAll<HTMLButtonElement>('.copy')) {
  btn.addEventListener('click', async () => {
    await navigator.clipboard.writeText(btn.textContent ?? '');
    btn.classList.add('copied');
    setTimeout(() => btn.classList.remove('copied'), 1200);
  });
}

const appWindow = getCurrentWindow();
for (const btn of document.querySelectorAll<HTMLButtonElement>('[data-window]')) {
  const action = btn.dataset.window;
  btn.addEventListener('click', () => {
    if (action === 'minimize') appWindow.minimize();
    else if (action === 'maximize') appWindow.toggleMaximize();
    // This doesn't quit. The backend catches CloseRequested and hides the
    // window to the tray.
    else appWindow.close();
  });
}

getVersion()
  .then((v) => ($('#sb-version').textContent = `ZenLocal ${v}`))
  .catch(() => {});

for (const btn of document.querySelectorAll<HTMLButtonElement>('[data-close]')) {
  btn.addEventListener('click', () => btn.closest('dialog')!.close());
}

interface Shared {
  url: string | null;
  qr: string | null;
  fixed_address: boolean;
}

const shareDialog = $<HTMLDialogElement>('#share');
let sharing = '';

async function openShare(name: string) {
  let shared: Shared | undefined;
  const stopped = !status?.apache.running;
  if (status?.projects.find((p) => p.name === name)?.shared && !stopped) {
    // For a project that is already shared this just returns the URL and QR
    // code, without restarting Apache.
    shared = await invoke<Shared>('share_project', { name }).catch((e) => {
      problem = toProblem(e);
      render();
      return undefined;
    });
  } else {
    // The first share restarts Apache so it listens on the project's own port.
    // The servers get started as well, since the QR code is useless while
    // they're off.
    busy = `Sharing ${name}...`;
    await run(async () => {
      shared = await invoke<Shared>('share_project', { name });
      if (stopped) await startAll();
    });
  }
  if (!shared || problem) return;
  const { url, qr, fixed_address } = shared;

  sharing = name;
  $('#share-name').textContent = name;
  $('#share-error').textContent = '';
  $('#share-body').hidden = !url;
  if (url && qr) {
    $<HTMLImageElement>('#share-qr').src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(qr)}`;
    $('#share-url').textContent = url;
  }
  const note = !url
    ? "This computer isn't on a network right now. Connect it to the same Wi-Fi as your phone and try again."
    : fixed_address
      ? "This WordPress has its address written in wp-config.php and will send the phone there. Setting WP_HOME and WP_SITEURL from $_SERVER['HTTP_HOST'] instead fixes that."
      : '';
  $('#share-note').textContent = note;
  $('#share-note').hidden = !note;
  $('#share-firewall').hidden = true;
  shareDialog.showModal();
  if (url) checkFirewall(name);
}

async function checkFirewall(name: string) {
  const profile = await invoke<string | null>('share_blocked').catch(() => null);
  if (!profile || sharing !== name || !shareDialog.open) return;
  firewallWarning(
    `Windows Firewall blocks Apache on this ${profile.toLowerCase()} network, so the address doesn't open on other devices.`,
  );
  $('#share-firewall').hidden = false;
}

function firewallWarning(text: string) {
  $('#share-firewall').replaceChildren(
    text,
    document.createElement('br'),
    button('Allow Apache', allowSharing),
  );
}

async function allowSharing() {
  const box = $('#share-firewall');
  box.textContent = 'Waiting for Windows to allow the change...';
  try {
    await invoke('allow_sharing');
    box.textContent = 'Apache is allowed now. Open the address on the phone again.';
  } catch (e) {
    // The user may have declined by mistake, so let them try again.
    firewallWarning(String(e));
  }
}

$('#share-stop').addEventListener('click', () => {
  const name = sharing;
  shareDialog.close();
  busy = `Taking ${name} off the network...`;
  run(() => invoke('unshare_project', { name }));
});

interface Options {
  http_port: number;
  db_port: number;
  start_servers: boolean;
  run_at_login: boolean;
  www: string;
  default_www: string;
  test_domains: boolean;
  https: boolean;
  https_port: number;
  php_in_path: boolean;
  node: boolean;
  node_version: string | null;
  node_shadowed_by: string | null;
  php_shadowed_by: string | null;
}

const settings = $<HTMLDialogElement>('#settings');
const httpPortInput = $<HTMLInputElement>('#http-port');
const dbPortInput = $<HTMLInputElement>('#db-port-input');
const runAtLogin = $<HTMLInputElement>('#run-at-login');
const startServers = $<HTMLInputElement>('#start-servers');
const testDomains = $<HTMLInputElement>('#test-domains');
const httpsInput = $<HTMLInputElement>('#https');
const httpsPortInput = $<HTMLInputElement>('#https-port');
const phpInPath = $<HTMLInputElement>('#php-in-path');
const nodeInPath = $<HTMLInputElement>('#node-in-path');
let options: Options | null = null;

function showWww() {
  if (!options) return;
  $('#www-path').textContent = options.www;
  $('#reset-www').hidden = options.www === options.default_www;
}

$('#open-settings').addEventListener('click', async () => {
  try {
    options = await invoke<Options>('get_options');
  } catch (e) {
    problem = toProblem(e);
    render();
    return;
  }
  httpPortInput.value = String(options.http_port);
  dbPortInput.value = String(options.db_port);
  runAtLogin.checked = options.run_at_login;
  startServers.checked = options.start_servers;
  testDomains.checked = options.test_domains;
  httpsInput.checked = options.https;
  httpsPortInput.value = String(options.https_port);
  phpInPath.checked = options.php_in_path;
  nodeInPath.checked = options.node;
  const hint = $('#terminal-hint');
  hint.textContent = options.php_shadowed_by
    ? `Another PHP comes first in PATH: ${options.php_shadowed_by}`
    : options.node_shadowed_by
      ? `Your own Node.js comes first in PATH: ${options.node_shadowed_by}`
      : options.node_version
        ? `Added to PATH for new terminals. Node.js ${options.node_version} LTS.`
        : 'Added to PATH for new terminals. Node.js is downloaded once, 40 MB.';
  hint.classList.toggle('warn', !!options.php_shadowed_by);
  showWww();
  $('#settings-error').textContent = '';
  settings.showModal();
});

$('#pick-www').addEventListener('click', async () => {
  const folder = await invoke<string | null>('pick_folder');
  if (folder && options) {
    options.www = folder;
    showWww();
  }
});

$('#reset-www').addEventListener('click', () => {
  if (!options) return;
  options.www = options.default_www;
  showWww();
});

settings.querySelector('form')!.addEventListener('submit', async (e) => {
  e.preventDefault();
  if (!options) return;
  const save = $<HTMLButtonElement>('#save-settings');
  const hint = $('#terminal-hint');
  const note = hint.textContent;
  const onProgress = new Channel<Progress>();
  onProgress.onmessage = (p) => {
    if (p.total) hint.textContent = `Getting Node.js: ${Math.floor((p.downloaded / p.total) * 100)}%`;
  };
  save.disabled = true;
  try {
    await invoke('save_options', {
      onProgress,
      options: {
        ...options,
        http_port: Number(httpPortInput.value),
        db_port: Number(dbPortInput.value),
        run_at_login: runAtLogin.checked,
        start_servers: startServers.checked,
        test_domains: testDomains.checked,
        https: httpsInput.checked,
        https_port: Number(httpsPortInput.value),
        php_in_path: phpInPath.checked,
        node: nodeInPath.checked,
      },
    });
    settings.close();
    await refresh();
  } catch (err) {
    $('#settings-error').textContent = String(err);
  } finally {
    save.disabled = false;
    hint.textContent = note;
  }
});

interface PhpSettings {
  upload_mb: number;
  memory_mb: number;
  max_seconds: number;
  show_errors: boolean;
  extensions: string[];
  xdebug: boolean;
}

const extensionInfo: Record<string, string> = {
  bz2: 'bzip2 compression',
  com_dotnet: 'COM and .NET objects',
  curl: 'Calling other sites and APIs',
  dba: 'Key-value database files',
  enchant: 'Spell checking',
  exif: 'Photo details from images',
  ffi: 'Calling C libraries',
  fileinfo: 'Telling file types apart',
  ftp: 'FTP connections',
  gd: 'Resizing and drawing images',
  gettext: 'Translations',
  gmp: 'Very large numbers',
  intl: 'Dates, money, languages',
  ldap: 'LDAP and Active Directory',
  mbstring: 'UTF-8 text',
  mysqli: 'MySQL and MariaDB',
  odbc: 'ODBC databases',
  openssl: 'Encryption and HTTPS',
  pdo_mysql: 'PDO for MySQL and MariaDB',
  pdo_odbc: 'PDO for ODBC',
  pdo_pgsql: 'PDO for PostgreSQL',
  pdo_sqlite: 'PDO for SQLite',
  pgsql: 'PostgreSQL',
  shmop: 'Shared memory',
  soap: 'SOAP web services',
  sockets: 'Low-level network sockets',
  sodium: 'Modern encryption',
  sqlite3: 'SQLite',
  sysvshm: 'System V shared memory',
  tidy: 'Cleaning up HTML',
  xsl: 'XSLT transforms',
  zip: 'ZIP archives',
};

const megabytes = (mb: number) =>
  mb === 0 ? 'No limit' : mb >= 1024 && mb % 1024 === 0 ? `${mb / 1024} GB` : `${mb} MB`;
const duration = (s: number) =>
  s === 0 ? 'No limit' : s % 60 === 0 ? `${s / 60} minute${s === 60 ? '' : 's'}` : `${s} seconds`;

function fillSelect(id: string, values: number[], current: number, text: (n: number) => string) {
  const select = $<HTMLSelectElement>(id);
  if (!values.includes(current)) values = [...values, current];
  select.replaceChildren(...values.map((v) => new Option(text(v), String(v), false, v === current)));
}

const phpDialog = $<HTMLDialogElement>('#php');
let xdebugWas = false;

$('#open-php').addEventListener('click', async () => {
  let php: { settings: PhpSettings; extensions: string[] };
  try {
    php = await invoke('php_options');
  } catch (e) {
    problem = toProblem(e);
    render();
    return;
  }
  const s = php.settings;
  fillSelect('#php-upload', [8, 32, 64, 128, 256, 512, 1024, 2048], s.upload_mb, megabytes);
  fillSelect('#php-memory', [128, 256, 512, 1024, 2048, 0], s.memory_mb, megabytes);
  fillSelect('#php-time', [30, 60, 120, 300, 600, 0], s.max_seconds, duration);
  $<HTMLInputElement>('#php-errors').checked = s.show_errors;
  $<HTMLInputElement>('#php-xdebug').checked = s.xdebug;
  xdebugWas = s.xdebug;

  $('#php-extensions').replaceChildren(
    ...php.extensions.map((name) => {
      const box = document.createElement('input');
      box.type = 'checkbox';
      box.value = name;
      box.checked = s.extensions.includes(name);
      const text = document.createElement('span');
      const title = document.createElement('b');
      title.textContent = name;
      const info = document.createElement('small');
      info.textContent = extensionInfo[name] ?? '';
      info.title = info.textContent;
      text.append(title, info);
      const row = document.createElement('label');
      row.append(box, text);
      return row;
    }),
  );
  $('#php-error').textContent = '';
  phpDialog.showModal();
});

phpDialog.querySelector('form')!.addEventListener('submit', async (e) => {
  e.preventDefault();
  const php: PhpSettings = {
    upload_mb: Number($<HTMLSelectElement>('#php-upload').value),
    memory_mb: Number($<HTMLSelectElement>('#php-memory').value),
    max_seconds: Number($<HTMLSelectElement>('#php-time').value),
    show_errors: $<HTMLInputElement>('#php-errors').checked,
    extensions: [...document.querySelectorAll<HTMLInputElement>('#php-extensions input:checked')].map((b) => b.value),
    xdebug: $<HTMLInputElement>('#php-xdebug').checked,
  };
  const save = $<HTMLButtonElement>('#save-php');
  save.disabled = true;
  if (php.xdebug && !xdebugWas) save.textContent = 'Getting Xdebug...';
  try {
    await invoke('save_php', { php });
  } catch (err) {
    $('#php-error').textContent = String(err);
    return;
  } finally {
    save.disabled = false;
    save.textContent = 'Save';
  }
  phpDialog.close();
  if (status?.apache.running) restart('apache');
});

type Kind = 'php' | 'mariadb';

interface VersionRow {
  version: string;
  note: string | null;
  bundled: boolean;
  downloaded: boolean;
  in_use: boolean;
}

const versionsDialog = $<HTMLDialogElement>('#versions');
let versionKind: Kind = 'php';
// Only one download runs at a time, and it keeps going after the dialog is closed.
let fetching: { kind: Kind; version: string; text: string } | null = null;

const kindLabel: Record<Kind, string> = { php: 'PHP', mariadb: 'MariaDB' };

function versionButton(text: string, onClick: () => void, cls = '') {
  const b = document.createElement('button');
  b.type = 'button';
  b.textContent = text;
  if (cls) b.className = cls;
  b.addEventListener('click', onClick);
  return b;
}

let versionRows: VersionRow[] = [];

// The online lookup can be slow. If the user switched between PHP and MariaDB
// in the meantime, the result is dropped.
async function showVersions() {
  const kind = versionKind;
  try {
    const result = await invoke<{ rows: VersionRow[]; error: string | null }>('version_list', { kind });
    if (kind !== versionKind) return;
    versionRows = result.rows;
    $('#versions-error').textContent = result.error ?? '';
  } catch (e) {
    $('#versions-error').textContent = String(e);
    return;
  }
  renderVersions();
}

function renderVersions() {
  const kind = versionKind;
  $('#version-list').replaceChildren(
    ...versionRows.map((r) => {
      const row = document.createElement('div');
      row.className = 'row';
      const version = document.createElement('span');
      version.className = 'version';
      version.textContent = r.version;
      const about = document.createElement('span');
      about.className = 'grow muted';
      about.textContent = [r.bundled ? 'Comes with ZenLocal' : '', r.note ?? ''].filter(Boolean).join(' · ');
      row.append(version, about);

      if (r.in_use) {
        const tag = document.createElement('span');
        tag.className = 'tag';
        tag.textContent = 'In use';
        row.append(tag);
        // In use but missing means the folder was deleted by hand, so offer to
        // download it again.
        if (!r.bundled && !r.downloaded) {
          const b = versionButton('Download', () => downloadVersion(kind, r.version));
          b.disabled = fetching !== null;
          row.append(b);
        }
      } else if (fetching?.kind === kind && fetching.version === r.version) {
        const tag = document.createElement('span');
        tag.className = 'muted';
        tag.textContent = fetching.text;
        row.append(tag);
      } else if (r.bundled || r.downloaded) {
        if (r.downloaded) row.append(versionButton('Remove', () => removeVersion(kind, r.version), 'link'));
        row.append(versionButton('Use', () => useVersion(kind, r.version), 'primary'));
      } else {
        const b = versionButton('Download', () => downloadVersion(kind, r.version));
        b.disabled = fetching !== null;
        row.append(b);
      }
      return row;
    }),
  );
}

for (const b of document.querySelectorAll<HTMLButtonElement>('[data-versions]')) {
  b.addEventListener('click', () => {
    versionKind = b.dataset.versions as Kind;
    $('#versions-title').textContent = `${kindLabel[versionKind]} versions`;
    $('#versions-hint').textContent =
      versionKind === 'php'
        ? 'Download a version once, then switch with one click. Apache restarts on its own.'
        : 'Switching moves your databases to the other version. The version you leave keeps its own copy. User accounts you added yourself stay behind.';
    $('#versions-error').textContent = '';
    const loading = document.createElement('div');
    loading.className = 'empty muted';
    loading.textContent = 'Getting the list of versions...';
    $('#version-list').replaceChildren(loading);
    versionRows = [];
    versionsDialog.showModal();
    showVersions();
  });
}

async function downloadVersion(kind: Kind, version: string) {
  const mb = (bytes: number) => Math.round(bytes / 1024 / 1024);
  const onProgress = new Channel<Progress>();
  onProgress.onmessage = (p) => {
    if (!fetching) return;
    fetching.text = p.total
      ? `${Math.floor((p.downloaded / p.total) * 100)}% of ${mb(p.total)} MB`
      : `${mb(p.downloaded)} MB`;
    if (versionsDialog.open && versionKind === kind) renderVersions();
  };
  fetching = { kind, version, text: 'Starting...' };
  $('#versions-error').textContent = '';
  renderVersions();
  try {
    await invoke('download_version', { kind, version, onProgress });
  } catch (e) {
    if (versionsDialog.open) $('#versions-error').textContent = String(e);
  } finally {
    fetching = null;
    if (versionsDialog.open && versionKind === kind) showVersions();
  }
}

async function removeVersion(kind: Kind, version: string) {
  try {
    await invoke('remove_version', { kind, version });
  } catch (e) {
    $('#versions-error').textContent = String(e);
  }
  showVersions();
}

function useVersion(kind: Kind, version: string) {
  versionsDialog.close();
  run(async () => {
    if (kind === 'php') {
      busy = `Switching to PHP ${version}`;
      render();
      await invoke('use_version', { kind, version });
      if (status?.apache.running) {
        busy = 'Restarting Apache...';
        await invoke('stop', { name: 'apache' });
        await refresh();
        await startAll(['apache']);
      }
    } else {
      busy = `Moving to MariaDB ${version}`;
      render();
      await invoke('use_version', { kind, version });
    }
  });
}

const newProject = $<HTMLDialogElement>('#new-project');
const projectName = $<HTMLInputElement>('#project-name');

const starter = () => newProject.querySelector<HTMLInputElement>('[name="starter"]:checked')!.value;

function updateProjectPath() {
  const path = mono(`${status?.www ?? ''}\\${projectName.value.trim() || 'my-site'}`);
  const hints: Record<string, (string | Node)[]> = {
    blank: ['Creates ', path, ' with an index.php to start from.'],
    wordpress: ['Downloads WordPress into ', path, ' and creates its database. Then you pick the language, site title and admin account.'],
    laravel: ['Installs Laravel into ', path, ' with Composer, creates its database and its tables. It opens ready to work on.'],
    mybb: ['Downloads MyBB into ', path, ' and creates its database. Its installer opens with the database filled in.'],
  };
  $('#project-hint').replaceChildren(...hints[starter()]);
  $('#project-error').textContent = '';
}

function openNewProject() {
  projectName.value = '';
  updateProjectPath();
  newProject.showModal();
}

// The folder name becomes the project's host name.
function toHostName(input: HTMLInputElement) {
  const at = input.selectionStart;
  input.value = input.value.toLowerCase().replace(/[\s_]/g, '-');
  input.setSelectionRange(at, at);
}

projectName.addEventListener('input', () => {
  toHostName(projectName);
  updateProjectPath();
});
for (const radio of newProject.querySelectorAll('[name="starter"]')) radio.addEventListener('change', updateProjectPath);

const appLabel: Record<string, string> = { wordpress: 'WordPress', laravel: 'Laravel', mybb: 'MyBB' };

async function newApp(name: string, app: string) {
  const mb = (bytes: number) => Math.round(bytes / 1024 / 1024);
  const onProgress = new Channel<Progress>();
  onProgress.onmessage = (p) => {
    if (!p.total) return;
    progress = p.downloaded / p.total;
    const percent = Math.floor(progress * 100);
    // Laravel progress counts Composer packages, not bytes.
    if (app !== 'laravel') busy = `Downloading ${appLabel[app]}: ${percent}% of ${mb(p.total)} MB`;
    else if (percent < 100) busy = `Installing Laravel: ${percent}%`;
    else busy = 'Setting up Laravel...';
    render();
  };
  let page = '';
  await run(async () => {
    await startAll();
    busy = `Setting up ${appLabel[app]}...`;
    render();
    page = await invoke<string>('new_app', { name, app, onProgress });
  });
  if (!problem) open(`project:${name}/${page}`);
}

newProject.querySelector('form')!.addEventListener('submit', async (e) => {
  e.preventDefault();
  const name = projectName.value.trim();
  if (starter() !== 'blank') {
    // Same checks as the backend, so the error shows up before the dialog closes.
    if (name.length > 64 || !/^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*$/.test(name)) {
      $('#project-error').textContent = "Use a-z, 0-9 and dashes. The name becomes the project's address.";
      return;
    }
    if (status?.projects.some((p) => p.name.toLowerCase() === name.toLowerCase())) {
      $('#project-error').textContent = `There's already a project called ${name}.`;
      return;
    }
    newProject.close();
    newApp(name, starter());
    return;
  }
  try {
    await invoke('new_project', { name });
    newProject.close();
    await refresh();
    openSite(`project:${name}`);
  } catch (err) {
    $('#project-error').textContent = String(err);
  }
});

interface MailSummary {
  id: string;
  from: string;
  subject: string;
  snippet: string;
  date: string;
  read: boolean;
  attachments: number;
}

interface MailAttachment {
  name: string;
  size: number;
  url: string;
}

interface MailMessage {
  subject: string;
  from: string;
  to: string;
  date: string;
  html: string | null;
  text: string;
  attachments: MailAttachment[];
}

const inboxDialog = $<HTMLDialogElement>('#inbox');
const mailFrame = $<HTMLIFrameElement>('#mail-frame');
let mails: MailSummary[] = [];
let mailsDrawn = '';
let shownMail: string | null = null;
let mailTimer: number | undefined;

function mailDate(iso: string, full = false) {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '';
  const time = d.toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' });
  if (full) return `${d.toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric' })}, ${time}`;
  return d.toDateString() === new Date().toDateString()
    ? time
    : d.toLocaleDateString('en-GB', { day: 'numeric', month: 'short' });
}

function escapeHtml(text: string) {
  return text.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]!);
}

function textPage(text: string) {
  const body = escapeHtml(text).replace(/https?:\/\/[^\s<]+/g, (url) => `<a href="${url}">${url}</a>`);
  return `<style>body{margin:16px;font:14px/1.55 'Segoe UI',sans-serif;color:#1d2433}pre{margin:0;font:inherit;white-space:pre-wrap;overflow-wrap:anywhere}a{color:#1f5fd1}</style><pre>${body}</pre>`;
}

function renderMailList(emptyText = 'No mail yet. When a project sends one, it shows up here.') {
  const list = $('#mail-list');
  list.replaceChildren();
  for (const m of mails) {
    const row = document.createElement('button');
    row.type = 'button';
    row.className = `mail-row${m.read ? '' : ' unread'}${m.id === shownMail ? ' active' : ''}`;
    const top = document.createElement('span');
    top.className = 'mail-top';
    const from = document.createElement('strong');
    from.textContent = m.from || '(no sender)';
    const when = document.createElement('span');
    when.textContent = mailDate(m.date);
    top.append(from, when);
    const subject = document.createElement('span');
    subject.className = 'mail-subject';
    subject.textContent = m.subject || '(no subject)';
    const snippet = document.createElement('span');
    snippet.className = 'mail-snippet';
    snippet.textContent = m.snippet;
    row.append(top, subject, snippet);
    row.addEventListener('click', () => showMail(m.id));
    list.append(row);
  }

  const empty = mails.length === 0;
  list.hidden = empty;
  $('#mail-delete').toggleAttribute('disabled', empty);
  if (empty) {
    shownMail = null;
    $('#mail-head').replaceChildren();
    mailFrame.hidden = true;
    $('#mail-empty').textContent = emptyText;
  }
  $('#mail-empty').hidden = !empty;
}

async function loadMails() {
  let list: MailSummary[];
  try {
    list = await invoke<MailSummary[]>('mail_list');
  } catch (e) {
    mails = [];
    mailsDrawn = '';
    renderMailList(String(e));
    return;
  }
  const drawn = JSON.stringify(list);
  if (drawn === mailsDrawn) return;
  mails = list;
  mailsDrawn = drawn;
  renderMailList();
  if (mails.length && !mails.some((m) => m.id === shownMail)) showMail(mails[0].id);
}

async function showMail(id: string) {
  shownMail = id;
  let m: MailMessage;
  try {
    m = await invoke<MailMessage>('mail_message', { id });
  } catch (e) {
    $('#inbox-error').textContent = String(e);
    return;
  }
  // Mailpit marks a message read when fetched.
  const summary = mails.find((x) => x.id === id);
  if (summary) summary.read = true;
  renderMailList();
  refresh();

  const head = $('#mail-head');
  head.replaceChildren();
  const subject = document.createElement('h4');
  subject.textContent = m.subject || '(no subject)';
  const meta = document.createElement('p');
  meta.className = 'mail-meta';
  meta.append(mono(m.from), ` to ${m.to || '(nobody)'} · ${mailDate(m.date, true)}`);
  head.append(subject, meta);
  if (m.attachments.length) {
    const files = document.createElement('div');
    files.className = 'mail-files';
    for (const a of m.attachments) {
      const file = document.createElement('button');
      file.type = 'button';
      file.textContent = `${a.name} · ${size(a.size)}`;
      file.title = 'Open in the browser';
      file.addEventListener('click', () => open(`link:${a.url}`));
      files.append(file);
    }
    head.append(files);
  }

  mailFrame.hidden = false;
  mailFrame.srcdoc = m.html ?? textPage(m.text);
}

// The frame is sandboxed without scripts, so its links are handled from here.
// Only http(s) links are opened, and in the system browser.
mailFrame.addEventListener('load', () => {
  mailFrame.contentDocument?.addEventListener('click', (e) => {
    const link = (e.target as Element).closest?.('a');
    if (!link) return;
    e.preventDefault();
    const href = link.getAttribute('href') ?? '';
    if (/^https?:\/\//i.test(href)) open(`link:${href}`);
  });
});

$('#open-mail').addEventListener('click', () => {
  mails = [];
  mailsDrawn = '';
  shownMail = null;
  $('#inbox-error').textContent = '';
  $('#mail-head').replaceChildren();
  mailFrame.srcdoc = '';
  $('#mail-list').replaceChildren();
  $('#mail-empty').hidden = true;
  mailFrame.hidden = true;
  loadMails();
  inboxDialog.showModal();
  mailTimer = window.setInterval(loadMails, 3000);
});

inboxDialog.addEventListener('close', () => window.clearInterval(mailTimer));

$('#mail-delete').addEventListener('click', async () => {
  try {
    await invoke('mail_delete_all');
  } catch (e) {
    $('#inbox-error').textContent = String(e);
  }
  await loadMails();
  refresh();
});

interface Backup {
  name: string;
  label: string;
  databases: string[];
  size: number;
}

const backupsDialog = $<HTMLDialogElement>('#backups');
const restoreDialog = $<HTMLDialogElement>('#restore');
const restoreDb = $<HTMLSelectElement>('#restore-db');
let restoring: Backup | null = null;

function size(bytes: number) {
  if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  if (bytes < 1024 ** 3) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
}

async function ensureMariadb() {
  if (status?.mariadb.running) return;
  await invoke('start', { name: 'mariadb' });
  await refresh();
}

function backupsBusy(text: string | null) {
  for (const b of backupsDialog.querySelectorAll('button')) b.disabled = text !== null;
  $('#backups-error').textContent = '';
  $('#back-up-now').textContent = text ?? 'Back up now';
}

async function showBackups() {
  const list = $('#backup-list');
  list.replaceChildren();
  const backups = await invoke<Backup[]>('backups');
  if (backups.length === 0) {
    const empty = document.createElement('div');
    empty.className = 'empty';
    empty.textContent = 'No backups yet. The first one is taken a minute after MariaDB starts.';
    list.append(empty);
  }
  for (const b of backups) {
    const row = document.createElement('div');
    row.className = 'row';
    const date = document.createElement('span');
    date.textContent = b.label;
    const what = document.createElement('span');
    what.className = 'grow muted';
    what.textContent = `${b.databases.join(', ')} · ${size(b.size)}`;
    what.title = what.textContent;
    const restore = document.createElement('button');
    restore.type = 'button';
    restore.textContent = 'Restore';
    restore.addEventListener('click', () => openRestore(b));
    row.append(date, what, restore);
    list.append(row);
  }
}

$('#open-backups').addEventListener('click', async () => {
  backupsBusy(null);
  try {
    await showBackups();
  } catch (e) {
    $('#backups-error').textContent = String(e);
  }
  backupsDialog.showModal();
});

$('#back-up-now').addEventListener('click', async () => {
  backupsBusy('Backing up...');
  try {
    await ensureMariadb();
    const problem = await invoke<string | null>('back_up_now');
    await showBackups();
    backupsBusy(null);
    $('#backups-error').textContent = problem ?? '';
    await refresh();
  } catch (e) {
    backupsBusy(null);
    $('#backups-error').textContent = String(toProblem(e).message);
  }
});

function openRestore(b: Backup) {
  restoring = b;
  $('#restore-date').textContent = b.label;
  restoreDb.replaceChildren();
  for (const db of b.databases) restoreDb.append(new Option(db, db));
  if (b.databases.length > 1) restoreDb.append(new Option('All databases', ''));
  restoreDb.selectedIndex = 0;
  restoreHint();
  $('#restore-error').textContent = '';
  $<HTMLButtonElement>('#restore-go').disabled = false;
  restoreDialog.showModal();
}

function restoreHint() {
  $('#restore-hint').textContent = restoreDb.value
    ? "The database is replaced with the copy from this backup. What's in it now is backed up first."
    : "Every database in this backup is replaced with its copy. What's in them now is backed up first.";
}

restoreDb.addEventListener('change', restoreHint);

restoreDialog.querySelector('form')!.addEventListener('submit', async (e) => {
  e.preventDefault();
  if (!restoring) return;
  const go = $<HTMLButtonElement>('#restore-go');
  go.disabled = true;
  go.textContent = 'Restoring...';
  try {
    await ensureMariadb();
    await invoke('restore_backup', { name: restoring.name, db: restoreDb.value || null });
    restoreDialog.close();
    await showBackups();
  } catch (err) {
    $('#restore-error').textContent = String(toProblem(err).message);
  } finally {
    go.disabled = false;
    go.textContent = 'Restore';
  }
});

interface ProjectInfo {
  database: string | null;
  database_users: string[];
  shares_database: boolean;
  copy_name: string;
}

const projectMenu = $('#project-menu');
let menuFor: string | null = null;

function openProjectMenu(name: string, button: HTMLElement) {
  if (menuFor === name && !projectMenu.hidden) {
    closeProjectMenu();
    return;
  }
  menuFor = name;
  const r = button.getBoundingClientRect();
  projectMenu.hidden = false;
  projectMenu.style.top = `${r.bottom + 4}px`;
  projectMenu.style.left = `${Math.max(8, r.right - projectMenu.offsetWidth)}px`;
  button.closest('.tile-wrap')?.classList.add('menu-open');
}

function closeProjectMenu() {
  projectMenu.hidden = true;
  document.querySelector('.tile-wrap.menu-open')?.classList.remove('menu-open');
}

document.addEventListener('click', (e) => {
  if (!projectMenu.hidden && !projectMenu.contains(e.target as Node)) closeProjectMenu();
});
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') closeProjectMenu();
});
window.addEventListener('blur', closeProjectMenu);

async function projectInfo(name: string) {
  try {
    return await invoke<ProjectInfo>('project_info', { name });
  } catch (e) {
    problem = toProblem(e);
    render();
    return null;
  }
}

const copyDialog = $<HTMLDialogElement>('#copy-project');
const copyName = $<HTMLInputElement>('#copy-name');
copyName.addEventListener('input', () => toHostName(copyName));
let copying: { name: string; info: ProjectInfo } | null = null;

$('#menu-copy').addEventListener('click', async () => {
  const name = menuFor!;
  closeProjectMenu();
  const info = await projectInfo(name);
  if (!info) return;
  copying = { name, info };
  $('#copy-from').textContent = name;
  copyName.value = info.copy_name;
  $('#copy-hint').textContent = info.database
    ? `Its database ${info.database} is copied too, and the copy gets its own address and database.`
    : info.shares_database
      ? `The folder is copied with everything in it. ZenLocal can't tell which database ${name} uses on this server, so the copy will use the same one.`
      : 'The folder is copied with everything in it.';
  $('#copy-error').textContent = '';
  copyDialog.showModal();
  copyName.select();
});

copyDialog.querySelector('form')!.addEventListener('submit', async (e) => {
  e.preventDefault();
  if (!copying) return;
  const { name, info } = copying;
  const to = copyName.value.trim();
  if (!to) {
    $('#copy-error').textContent = 'Give the copy a folder name.';
    return;
  }
  copyDialog.close();
  await run(async () => {
    if (info.database) await startAll(['mariadb']);
    busy = `Copying ${name}...`;
    render();
    await invoke('copy_project', { name, to });
  });
  if (!problem) {
    notice = `${to} is ready, a copy of ${name}.`;
    render();
  }
});

const removeDialog = $<HTMLDialogElement>('#remove-project');
let removing: { name: string; info: ProjectInfo } | null = null;

$('#menu-remove').addEventListener('click', async () => {
  const name = menuFor!;
  closeProjectMenu();
  const info = await projectInfo(name);
  if (!info) return;
  removing = { name, info };
  $('#remove-name').textContent = name;
  $('#remove-db-row').hidden = !info.database;
  const removeDb = $<HTMLInputElement>('#remove-db');
  removeDb.checked = false;
  removeDb.disabled = info.database_users.length > 0;
  $('#remove-db-note').textContent = removeDb.disabled
    ? `${info.database}, also used by ${info.database_users.join(', ')}`
    : `${info.database}, backed up first`;
  $('#remove-error').textContent = '';
  removeDialog.showModal();
});

removeDialog.querySelector('form')!.addEventListener('submit', async (e) => {
  e.preventDefault();
  if (!removing) return;
  const { name, info } = removing;
  const withDatabase = !!info.database && $<HTMLInputElement>('#remove-db').checked;
  removeDialog.close();
  await run(async () => {
    if (withDatabase) await startAll(['mariadb']);
    busy = `Removing ${name}...`;
    render();
    await invoke('remove_project', { name, withDatabase });
  });
  if (!problem) {
    notice = withDatabase
      ? `${name} is in the Recycle Bin and its database is deleted. The backup taken first stays in Backups.`
      : `${name} is in the Recycle Bin.`;
    render();
  }
});

// Importing here avoids phpMyAdmin's upload and time limits.

interface SqlFile {
  path: string;
  name: string;
  size: number;
}

const importDialog = $<HTMLDialogElement>('#import');
const importDb = $<HTMLInputElement>('#import-db');
let importing: SqlFile | null = null;

$('#import-sql').addEventListener('click', async () => {
  const file = await invoke<SqlFile | null>('pick_sql');
  if (!file) return;
  importing = file;
  $('#import-file').textContent = `${file.name} (${size(file.size)})`;
  importDb.value = file.name
    .replace(/\.sql$/i, '')
    .toLowerCase()
    .replace(/[^a-z0-9_]+/g, '_')
    .replace(/^_+|_+$/g, '')
    .slice(0, 64);
  const dbs = status?.mariadb.running ? await invoke<string[]>('list_databases').catch(() => []) : [];
  $('#import-dbs').replaceChildren(...dbs.map((db) => new Option(db)));
  $('#import-error').textContent = '';
  importDialog.showModal();
  importDb.select();
});

importDialog.querySelector('form')!.addEventListener('submit', async (e) => {
  e.preventDefault();
  const file = importing;
  const db = importDb.value.trim();
  if (!file) return;
  if (!/^[A-Za-z0-9_][A-Za-z0-9_-]{0,63}$/.test(db)) {
    $('#import-error').textContent = 'Use letters, numbers, dashes or underscores.';
    return;
  }
  importDialog.close();
  backupsDialog.close();
  const onProgress = new Channel<Progress>();
  onProgress.onmessage = (p) => {
    if (!p.total) return;
    progress = p.downloaded / p.total;
    busy = `Importing ${file.name}: ${Math.floor(progress * 100)}%`;
    render();
  };
  await run(async () => {
    await startAll(['mariadb']);
    busy = `Importing ${file.name}...`;
    render();
    await invoke('import_sql', { path: file.path, db, onProgress });
  });
  if (!problem) {
    notice = `${file.name} is in the ${db} database now.`;
    render();
  }
});

const recoverDialog = $<HTMLDialogElement>('#recover');

function openRecover() {
  $('#recover-date').textContent = status?.last_backup ?? '';
  $('#recover-error').textContent = '';
  recoverDialog.showModal();
}

recoverDialog.querySelector('form')!.addEventListener('submit', async (e) => {
  e.preventDefault();
  recoverDialog.close();
  await run(async () => {
    busy = 'Starting MariaDB with a fresh data folder and restoring the backup...';
    render();
    notice = await invoke<string>('recover_database');
  });
});

interface Progress {
  downloaded: number;
  total: number | null;
}

function downloadUpdate() {
  if (!update) return;
  const version = update.version;
  update = null;
  const mb = (bytes: number) => Math.round(bytes / 1024 / 1024);

  const onProgress = new Channel<Progress>();
  onProgress.onmessage = (p) => {
    if (p.total) {
      progress = p.downloaded / p.total;
      busy = `Downloading ZenLocal ${version}: ${Math.floor(progress * 100)}% (${mb(p.downloaded)} of ${mb(p.total)} MB)`;
    } else {
      busy = `Downloading ZenLocal ${version}: ${mb(p.downloaded)} MB`;
    }
    render();
  };

  busy = `Downloading ZenLocal ${version}...`;
  progress = 0;
  run(async () => {
    await invoke('download_update', { onProgress });
    update = { version, ready: true };
  });
}

function installUpdate() {
  if (!update) return;
  const ready = update;
  busy = `Installing ZenLocal ${update.version}...`;
  update = null;
  // On success the process exits and the installer takes over. Otherwise the update is
  // still downloaded and the banner comes back.
  run(() =>
    invoke('install_update').catch((e) => {
      update = ready;
      throw e;
    }),
  );
}

let lastCheck = 0;

function checkUpdate() {
  if (busy) return;
  lastCheck = Date.now();
  invoke<{ version: string; ready: boolean } | null>('check_update')
    .then((found) => {
      if (found && !busy) {
        update = found;
        render();
      }
    })
    .catch(() => {});
}

async function init() {
  await refresh();
  checkUpdate();
  const opts = await invoke<Options>('get_options').catch(() => null);
  const idle = status && !status.apache.running && !status.mariadb.running;
  if (opts?.start_servers && idle) run(() => startAll());
}

init();
setInterval(() => {
  if (!busy) refresh();
}, 2000);
// ZenLocal keeps running in the tray, so checking once at startup isn't enough.
setInterval(checkUpdate, 60 * 60 * 1000);
window.addEventListener('focus', () => {
  if (Date.now() - lastCheck > 10 * 60 * 1000) checkUpdate();
});
