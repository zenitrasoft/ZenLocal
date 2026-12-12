<?php
if (isset($_GET['phpinfo'])) {
    phpinfo();
    exit;
}

$e = fn($s) => htmlspecialchars($s, ENT_QUOTES);

// Folders in www, each one is a site at name.localhost.
$https = ($_SERVER['HTTPS'] ?? 'off') !== 'off';
$port = (int) ($_SERVER['SERVER_PORT'] ?? 80);
$host_port = $port === ($https ? 443 : 80) ? '' : ":$port";
$scheme = $https ? 'https' : 'http';
$projects = [];
foreach (scandir(__DIR__) as $name) {
    if ($name[0] !== '.' && is_dir(__DIR__ . "/$name")) {
        $projects[] = $name;
    }
}

$mariadb = null;
if (class_exists('mysqli')) {
    mysqli_report(MYSQLI_REPORT_OFF);
    $db = @new mysqli('127.0.0.1', 'root', '');
    if (!$db->connect_errno) {
        $mariadb = explode('-', $db->server_info)[0];
        $db->close();
    }
}

$apache = preg_match('~Apache/([\d.]+)~', $_SERVER['SERVER_SOFTWARE'] ?? '', $m) ? $m[1] : null;

$inbox = @fsockopen('127.0.0.1', 8025, $errno, $errstr, 0.2);
if ($inbox) {
    fclose($inbox);
}

$features = [
    [
        'Every folder is a site',
        'A blog folder in www opens at blog.localhost. You can turn on .test addresses in Settings too.',
    ],
    [
        'PHP and MariaDB versions',
        'Download another version from the panel and switch to it. When MariaDB changes, your databases move with it.',
    ],
    [
        'Mail stays here',
        'Every mail PHP sends ends up in the Inbox, so you can check sign-up and password reset mails there.',
    ],
    [
        'WordPress and MyBB',
        'Pick one when you make a new project. ZenLocal downloads it, makes the database and writes its config.',
    ],
    [
        'Daily backups',
        'While MariaDB runs, your databases are backed up once a day and the last 10 are kept. Restoring is one click.',
    ],
    [
        'Busy ports',
        'If a port is taken, ZenLocal tells you which program has it and offers a free one.',
    ],
    [
        'PHP settings',
        'Upload size, memory, time limit and extensions are in the panel, no need to edit php.ini.',
    ],
    [
        'Out of the way',
        'It sits in the notification area and can start with Windows and bring the servers up itself.',
    ],
];
?>
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>ZenLocal</title>
<style>
  :root {
    color-scheme: light dark;
    --bg: light-dark(#edf0f5, #0a0f1a);
    --surface: light-dark(#fff, #111928);
    --line: light-dark(#dfe4ec, #1f2a40);
    --text: light-dark(#0d1628, #e7ecf5);
    --muted: light-dark(#66728a, #8792a8);
    --accent: light-dark(#1f5fd1, #4d8dff);
    --on: light-dark(#12a150, #3ddc84);
  }
  * { box-sizing: border-box; }
  body {
    margin: 0;
    background: var(--bg);
    color: var(--text);
    font: 14px/1.5 'Segoe UI Variable Text', 'Segoe UI', system-ui, sans-serif;
  }
  a { color: var(--accent); text-decoration: none; }
  a:hover { text-decoration: underline; }
  code { font: 12.5px 'Cascadia Mono', Consolas, monospace; }

  header {
    background: linear-gradient(120deg, #0b1f4a, #1b52bd);
    color: #fff;
  }
  .wrap { max-width: 880px; margin: 0 auto; padding: 0 24px; }
  header .wrap { padding-top: 36px; padding-bottom: 32px; }
  .brand { font-size: 12px; font-weight: 600; letter-spacing: .08em; text-transform: uppercase; opacity: .7; }
  h1 { margin: 6px 0 8px; font: 600 28px/1.2 'Segoe UI Variable Display', 'Segoe UI', system-ui, sans-serif; }
  header p { margin: 0; opacity: .85; }
  header code { background: rgb(255 255 255 / .12); padding: 2px 6px; border-radius: 4px; }
  .stack { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 18px; }
  .stack span {
    display: inline-flex; align-items: center; gap: 7px;
    padding: 4px 10px; border-radius: 99px;
    background: rgb(255 255 255 / .1); font-size: 12.5px;
  }
  .stack span::before { content: ''; width: 7px; height: 7px; border-radius: 50%; background: #3ddc84; }
  .stack span.off { opacity: .6; }
  .stack span.off::before { background: #8792a8; }

  main .wrap { padding-top: 24px; padding-bottom: 40px; }
  .row { display: grid; grid-template-columns: 1fr 1fr; gap: 16px; margin-bottom: 16px; }
  section {
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 10px;
    padding: 16px 18px;
  }
  h2 { margin: 0 0 10px; font-size: 13px; font-weight: 600; color: var(--muted); }
  ul { list-style: none; margin: 0; padding: 0; }
  .links li { display: flex; justify-content: space-between; gap: 12px; padding: 5px 0; border-top: 1px solid var(--line); }
  .links li:first-child { border-top: 0; }
  .links small { color: var(--muted); }
  .empty { margin: 0; color: var(--muted); }
  .features { display: grid; grid-template-columns: 1fr 1fr; gap: 14px 28px; }
  .features b { display: block; font-weight: 600; }
  .features span { color: var(--muted); }

  @media (max-width: 640px) {
    .row, .features { grid-template-columns: 1fr; }
  }
</style>
</head>
<body>
<header>
  <div class="wrap">
    <div class="brand">ZenLocal</div>
    <h1>Your server is running.</h1>
    <p>This page is <code><?= $e(__FILE__) ?></code>. Put your own project in its place.</p>
    <div class="stack">
      <span>PHP <?= PHP_VERSION ?></span>
      <?php if ($apache): ?><span>Apache <?= $e($apache) ?></span><?php endif ?>
      <?php if ($mariadb): ?>
        <span>MariaDB <?= $e($mariadb) ?></span>
      <?php else: ?>
        <span class="off">MariaDB is off</span>
      <?php endif ?>
    </div>
  </div>
</header>

<main>
  <div class="wrap">
    <div class="row">
      <section>
        <h2>Your projects</h2>
        <?php if ($projects): ?>
          <ul class="links">
            <?php foreach ($projects as $name): $url = "$scheme://$name.localhost$host_port/"; ?>
              <li><a href="<?= $e($url) ?>"><?= $e($name) ?></a> <small><?= $e("$name.localhost$host_port") ?></small></li>
            <?php endforeach ?>
          </ul>
        <?php else: ?>
          <p class="empty">No projects yet. Press New project in the panel or make a folder in www.</p>
        <?php endif ?>
      </section>

      <section>
        <h2>Tools</h2>
        <ul class="links">
          <li><a href="/phpmyadmin/">phpMyAdmin</a> <small>databases</small></li>
          <li><a href="/adminer/">Adminer</a> <small>light and quick</small></li>
          <?php if ($inbox): ?>
            <li><a href="http://127.0.0.1:8025/">Inbox</a> <small>mail sent by PHP</small></li>
          <?php endif ?>
          <li><a href="?phpinfo">phpinfo()</a> <small>every PHP setting</small></li>
        </ul>
      </section>
    </div>

    <section>
      <h2>What ZenLocal does</h2>
      <ul class="features">
        <?php foreach ($features as [$title, $text]): ?>
          <li><b><?= $e($title) ?></b><span><?= $e($text) ?></span></li>
        <?php endforeach ?>
      </ul>
    </section>
  </div>
</main>
</body>
</html>
