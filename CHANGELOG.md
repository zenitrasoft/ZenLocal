# Changelog

## 1.0.1

Security

- `C:\ZenLocal` is open only to the Windows account that set it up, plus SYSTEM and Administrators. Before, every account on the PC could change the files there. Other accounts, administrators included, get a message instead of taking the folder over.
- MariaDB reads and writes files only in `tmp\mysql-files`.
- Shared projects hide dot files such as `.env` and `.git` under any name, and answer only at the IP address the panel shows.
- The Mailpit inbox answers only to `127.0.0.1` and `localhost`.

Fixes

- Uninstalling no longer deletes folders that are linked into the projects folder.
- PHP code that connects to `localhost` no longer waits about two seconds each time.
- The installer adds the Visual C++ runtime when it's missing, and the panel says so when Apache or PHP can't load it.
- Laravel, Symfony, CodeIgniter 4 and Drupal projects are served from their `public` or `web` folder.
- Backups go on when one database can't be dumped. They keep one backup a day for two weeks, and the last backup of a database that was deleted.
- Restore preselects one database instead of all of them.
- When MariaDB still won't start after a recovery, the old data is put back.
- Removing a MariaDB version asks first and moves its data to the Recycle Bin.
- Removing a project no longer offers to drop a database that other projects use, and the box starts unticked.
- Copying a Laravel project clears its config cache, and the panel says when the copy would share the database.
- Changing the MariaDB port updates `DB_PORT` only in Laravel apps that use this server.
- A damaged settings file is reported and kept aside instead of silently resetting everything.
- Uploads over 1 GB reach PHP.
- New databases get `utf8mb4_unicode_ci` on MariaDB 11.2 and later, which older versions and MySQL also know.
- Your own vhosts in `vhosts\*.conf` come before ZenLocal's.
- Projects folders with brackets in their path work.
- Switching to an older MariaDB writes a `my.ini` that version understands.
- When another program holds Mailpit's ports, the Inbox button names it instead of showing that program's mail.
- Servers left running are found and stopped under user folders with non-English letters in their name.

## 1.0.0

- Bundled Apache 2.4.72, PHP 8.5.13 and MariaDB 12.3.4, plus phpMyAdmin, Adminer, Composer and Mailpit.
- Each folder in the projects folder is served at `name.localhost` or `name.test`.
- Optional HTTPS through a local CA, trusted by browsers, curl, PHP and Node.js after a single prompt.
- New projects can start blank or set up WordPress, Laravel or MyBB with the database created.
- Copy or remove a project together with its database.
- Open a project on a phone on the same network via QR code.
- Daily database backups, restorable from the panel.
- Recovery from the newest backup when MariaDB won't start; the old data folder is kept aside.
- Import of `.sql` files of any size.
- PHP upload size, memory, time limit, error display and extensions are set from the panel; Xdebug is a checkbox.
- Other PHP and MariaDB versions can be downloaded from the panel.
- `php`, `composer`, `node` and `npm` on PATH for any terminal.
- Outgoing mail from projects is caught by Mailpit and shown in a built-in inbox.
- When a port is taken, the program holding it is named and a free port is offered.
- Runs from the tray, can start with Windows, and has a built-in updater.
