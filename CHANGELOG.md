# Changelog

## 1.0.2

- Folders with capitals in their name, such as a `git clone` of `ShopApi`, open instead of answering 400 Bad Request.
- A project added while Apache runs opens from a bookmark or an editor link too, not only from the panel. Apache restarts by itself within a few seconds, so a Laravel app is served from `public` right away.
- A PHP warning shown before a redirect no longer stops it with "headers already sent". PHP now buffers output as hosts do.
- New project names have to work as addresses. Spaces and underscores turn into dashes, so a WordPress site called `my_blog` no longer opens broken at `localhost/my_blog/`.
- Turning on "In terminals" can no longer replace your PATH when Windows fails to read it, and turning it off leaves PATH exactly as it was.
- Phone sharing shows the Wi-Fi or Ethernet address while a VPN is on.
- Phone sharing says when Windows Firewall keeps other devices away from Apache, and can allow it after a Windows prompt.
- Installing an update waits for a running backup or import, and names the terminal programs to close first. If the installer doesn't start, the servers come back on and the download is kept.

## 1.0.1

ZenLocal is a local PHP server for Windows: Apache, PHP and MariaDB in one small window, with current versions and nothing to configure by hand. This is its first public release.

### Projects without setup

- Drop a folder into `C:\ZenLocal\www` and it's live at `http://name.localhost`. No vhost to write, nothing to restart. Turn on `.test` addresses and ZenLocal keeps the hosts file up to date for you.
- **New project** sets up WordPress, Laravel or MyBB in one step. WordPress comes with its database and `wp-config.php` ready, so only the site title and admin account are left. Laravel gets its database, `.env` and migrations. Laravel, Symfony, CodeIgniter 4 and Drupal are served from their `public` or `web` folder.
- HTTPS for every project at `https://name.test`, from ZenLocal's own certificate authority. One prompt, and browsers, curl, PHP and Node.js all trust it, so calls between your local sites work over HTTPS too.
- Test on your phone: scan the QR code and the project opens on any device on your local network. Only that project is shared, and `.env`, `.git` and the database tools stay closed.

### Your databases are looked after

- Every database is backed up once a day while MariaDB runs, and any backup can be restored from the panel.
- If MariaDB ever refuses to start, ZenLocal brings it back from the newest backup and keeps the old data folder aside.
- Import `.sql` files of any size from the panel. A new name creates the database, and everything is backed up first.
- Removing a project backs up its database first and moves the folder to the Recycle Bin.

### Versions and settings in the panel

- Apache 2.4.72, PHP 8.5.13 and MariaDB 12.3.4 LTS, with phpMyAdmin, Adminer, Composer and Mailpit.
- Download and switch to another PHP or MariaDB version with a click. Switching MariaDB takes your databases along.
- Upload size, memory, time limit, error display and extensions are set from the panel. The defaults handle large WordPress imports, and uploads over 1 GB reach PHP. Xdebug is a checkbox.
- `php`, `composer`, `node` and `npm` work in every terminal. Node.js LTS is downloaded the first time you turn it on.
- Mail sent by your projects never leaves the PC; it lands in the inbox built into the panel.

### Stays out of your way

- A port already in use? The panel names the program holding it and offers a free port.
- Runs from the tray, starts with Windows if you want, and has a dark theme.
- Installs for your account only, no admin rights needed. `C:\ZenLocal` is open only to your Windows account, SYSTEM and Administrators.
- Updates are signed and checked before they run. ZenLocal stops the servers, installs the update and starts again by itself.
- Updating or uninstalling leaves your projects and databases where they are.
