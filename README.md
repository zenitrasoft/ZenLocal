# ZenLocal

English | [Türkçe](README.tr.md)

A local PHP server for Windows. Apache, PHP and MariaDB run from one small
window, and there are no config files to edit by hand.

**[Download ZenLocal 1.0.2](https://github.com/zenitrasoft/ZenLocal/releases/latest)**
for 64-bit Windows 10 and 11. It's free and doesn't need an account.

![ZenLocal](screenshots/main.png)

## What's inside

| | Version |
|---|---|
| Apache | 2.4.72 |
| PHP | 8.5.13 |
| MariaDB | 12.3.4 LTS |
| phpMyAdmin | 5.2.3 |
| Adminer | 6.3.2 |
| Composer | 2.11.4 |
| Mailpit | 1.34.1 |

Other PHP and MariaDB versions can be downloaded from the panel by clicking
the version number under Apache or MariaDB.

## Projects

Each folder in `C:\ZenLocal\www` is a site. Create a folder called `shop` and
it is served at `http://shop.localhost`, without editing a config file or
restarting anything.

For `shop.test` instead, turn on .test addresses in the settings. ZenLocal then
keeps the hosts file up to date, and Windows asks for permission whenever it
has to change.

**New project** creates a blank site or sets up WordPress, Laravel or MyBB.
WordPress is downloaded from wordpress.org with its database created and
`wp-config.php` filled in, which leaves only the language, site title and admin
account for you to choose. Laravel is installed with Composer; ZenLocal creates
the database, writes `.env` and runs the migrations. MyBB starts at the
installer's database step with the details already filled in.

![New project](screenshots/new-project.png)

Projects can be copied, or removed together with their database. Removing a
project backs up its database first and moves the folder to the Recycle Bin.

## HTTPS

With "Open projects over HTTPS" turned on, every project is also available at
`https://name.test`. ZenLocal creates its own certificate authority and Windows
asks once whether to trust it. From then on browsers, curl, PHP and Node.js
accept its certificates without warnings. A folder added later gets a
certificate the first time you open it from the panel.

## On your phone

The phone button on a project shares just that project on your local network
and shows a QR code to scan. Only devices on private networks can connect, and
phpMyAdmin, Adminer and dot files such as `.env` stay blocked. When you stop
sharing, the port is closed again.

![Open on your phone](screenshots/phone.png)

## Databases

Host `127.0.0.1`, port `3306`, user `root`, no password. phpMyAdmin and
Adminer open from the panel.

While MariaDB is running, every database is backed up once a day. The last 10
backups are kept, one a day for two weeks, and the last backup of a database
that has been deleted. Any of them can be restored from the backups window. The
same window imports `.sql` files of any size; a new name creates the database,
and everything is backed up before the import runs.

If MariaDB ever refuses to start, ZenLocal can start it again from the newest
backup. The old data folder is moved aside rather than deleted.

## PHP

The PHP settings window covers upload size, memory limit, time limit, error
display and extensions, so there's no need to edit php.ini. Xdebug is a single
checkbox and listens on port 9003. By default uploads can be up to 256 MB,
scripts get 512 MB of memory and a page can run for 2 minutes, which is enough
for WordPress imports and large forms.

![PHP settings](screenshots/php.png)

## In the terminal

The "In terminals" options in the settings make `php`, `composer`, `node` and
`npm` available in every new terminal window. Node.js is the current LTS and is
downloaded from nodejs.org the first time you turn it on. If you already have
Node.js installed, your copy stays ahead of ZenLocal's in PATH.

![Settings](screenshots/settings.png)

## Mail

Mail sent by your projects never leaves the computer; it lands in the Inbox
inside ZenLocal. PHP's `mail()` works without any setup, and frameworks can use
SMTP at `127.0.0.1:1025`.

![Inbox](screenshots/inbox.png)

## When something goes wrong

If a port is already in use, ZenLocal tells you which program holds it and
offers a free port instead. A server that stops on its own shows up right away,
and you can open its log from the panel.

![Port in use](screenshots/port.png)

## Day to day

Closing the window doesn't stop the servers. ZenLocal stays in the tray next to
the clock, and you quit it from the tray icon. It can also start with Windows
and bring the servers up by itself, and there is a dark theme.

![Dark theme](screenshots/main-dark.png)

ZenLocal checks for updates when it opens. Installing one downloads it, stops
the servers, runs the installer and starts ZenLocal again. Updates are signed,
and the signature is checked before anything runs.

## Where things are

```
C:\ZenLocal
  www\        your projects, one folder each
  data\       MariaDB databases
  backups\    daily database backups
  conf\php.d\ your own php .ini files
  conf\my.d\  your own MariaDB .cnf files
  vhosts\     your own Apache .conf files
  logs\       server logs
```

ZenLocal regenerates `httpd.conf`, `php.ini` and `my.ini` on every start, so
your own settings belong in `php.d`, `my.d` or `vhosts`, which it leaves alone.
The projects folder can be moved anywhere from the settings.

Updating or uninstalling ZenLocal doesn't touch `C:\ZenLocal`, so projects and
databases stay where they are. The uninstaller does take ZenLocal out of PATH
and remove its certificate, after Windows asks. To remove everything, tick
"Also delete C:\ZenLocal" in the uninstaller. That deletes the folder along
with your projects, databases and backups, and clears ZenLocal's lines from
the hosts file.

## Installing

The installer is 66 MB and installs for your user only, so it doesn't need
admin rights. Once installed, the app takes about 360 MB.

ZenLocal isn't code-signed yet, so Windows may show "Windows protected your
PC". Click **More info**, then **Run anyway**.

The app itself is in English.

## Questions and problems

Open an [issue](https://github.com/zenitrasoft/ZenLocal/issues). If a server
won't start, include what its log says; the log button is next to the server.

## Building from source

See [BUILDING.md](BUILDING.md).

## License

ZenLocal is free software under the GNU General Public License v3.0 only, see
[LICENSE](LICENSE). The ZenLocal name and logo belong to ZenitraSoft and are
not covered by the license.

The bundled programs keep their own licenses: Apache License 2.0 (Apache), PHP
License (PHP), GPL v2 (MariaDB, phpMyAdmin), Apache 2.0 or GPL v2 (Adminer),
MIT (Composer, Mailpit). [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt)
lists them with their sources, together with the libraries ZenLocal is built
from, and is installed next to ZenLocal.exe. The source code of MariaDB and
phpMyAdmin is attached to every release.

© 2026 ZenitraSoft
