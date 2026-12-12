# ZenLocal

A small control panel for running Apache, PHP and MariaDB on Windows.
Similar idea to XAMPP or WampServer, with current versions and less to click.

| Component  | Version          |
|------------|------------------|
| Apache     | 2.4.72 (Win64)   |
| PHP        | 8.5.13 (TS, x64) |
| MariaDB    | 12.3.4 LTS       |
| phpMyAdmin | 5.2.3            |
| Adminer    | 6.3.2            |
| Mailpit    | 1.34.1           |

## Folders

The binaries ship with the app. Everything you own lives in `C:\ZenLocal`:

```
C:\ZenLocal
  www\        your projects, one folder each
  data\       MariaDB databases
  backups\    daily database dumps
  conf\       generated httpd.conf, php.ini, my.ini
  conf\php.d\ extra php .ini files, loaded after php.ini
  conf\my.d\  extra MariaDB .cnf files
  vhosts\     extra Apache .conf files
  logs\
```

Files in `conf\` are rewritten on every start. Put your changes in
`php.d`, `my.d` or `vhosts` instead.

## Project addresses

Every folder in `www` gets its own address: `www\blog` opens at
`http://blog.localhost` (and still at `http://localhost/blog`).

Browsers resolve `*.localhost` by themselves, but Windows doesn't, so
`file_get_contents()`, Node or Postman can't reach it. Turn on
"Use .test addresses" in the settings and ZenLocal keeps `blog.test`
entries in the hosts file, between `# ZenLocal begin` and `# ZenLocal end`.
The hosts file needs admin rights, so Windows asks before each change.
Entries are synced when Apache starts, when you create a project, and
when you open a project that has none yet.

## Backups

While MariaDB runs, ZenLocal dumps every database once a day into
`C:\ZenLocal\backups\<date>\<database>.sql`. It keeps the last 10, one a day
for two weeks, and the last backup of a database that has been deleted.
**Backups** in the panel lists them, takes one on demand and restores a
single database or all of them. A restore backs up the current state first.

If MariaDB won't start, the banner offers to start it from the newest
backup: the data folder is renamed to `mariadb-broken-<date>` and kept,
MariaDB gets a fresh one and every database is restored into it.

## Security

MariaDB's `root` user has no password, and both servers listen on
127.0.0.1 only. phpMyAdmin is at `/phpmyadmin`, Adminer at `/adminer`.
Mailpit runs with Apache and catches PHP's mail on 127.0.0.1:1025; its inbox
is at http://127.0.0.1:8025.

## Building

You need Node.js 20+, Rust and the Tauri prerequisites for Windows.

```
npm install
npm run fetch-stack
npm run tauri dev
```

`fetch-stack` downloads the versions pinned in `stack.json` from the
official sites, checks their SHA-256 and unpacks them into `stack\`.

There's a smoke test that starts the real servers on ports 8081 and 3317:

```
cd src-tauri
cargo test -- --ignored
```

## Releasing

Bump the version in `package.json`, add a section for it to
`CHANGELOG.md`, then:

```
npm run release
npm run release publish
```

The first builds a signed installer and `latest.json` into `release\<version>\`,
the second uploads them as a GitHub release. ZenLocal checks
`releases/latest/download/latest.json` on start and offers the update.

## License

Copyright (C) 2026 ZenitraSoft. ZenLocal is licensed under the GNU General Public
License v3.0 only, see [LICENSE](LICENSE). The ZenLocal name and logo belong to
ZenitraSoft and are not covered by the license.

The bundled servers keep their own licenses: Apache License 2.0 (Apache), PHP
License (PHP), GPL v2 (MariaDB, phpMyAdmin), Apache 2.0 / GPL v2 (Adminer),
MIT (Composer, Mailpit). [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) lists them
with their sources, and the licenses of the libraries ZenLocal is built from. It
is written by `npm run notices` and installed next to ZenLocal.exe.
