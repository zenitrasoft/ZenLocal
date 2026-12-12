# Changelog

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
