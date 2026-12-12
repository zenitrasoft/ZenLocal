//! Copying and removing projects together with their database, as named in
//! wp-config.php, Laravel's .env or MyBB's inc/config.php.

use std::fs;
use std::path::Path;

use crate::backup;
use crate::config::Paths;

const WORDPRESS: &str = "wp-config.php";
const LARAVEL: &str = ".env";
const MYBB: &str = "inc/config.php";

/// Lines outside comments. Of a line that opens a /* comment only the part before it
/// counts, which is enough for configs with one setting per line.
fn live_lines(text: &str) -> impl Iterator<Item = &str> {
    let mut in_block = false;
    text.lines().filter_map(move |mut line| {
        if in_block {
            line = &line[line.find("*/")? + 2..];
            in_block = false;
        }
        if let Some(start) = line.find("/*") {
            in_block = !line[start..].contains("*/");
            line = &line[..start];
        }
        let code = line.trim_start();
        (!code.is_empty() && !code.starts_with("//") && !code.starts_with('#')).then_some(line)
    })
}

fn quoted_after(text: &str, key: &str) -> Option<String> {
    live_lines(text).find_map(|line| {
        let rest = &line[line.find(key)? + key.len()..];
        let start = rest.find(['\'', '"'])?;
        let quote = rest[start..].chars().next()?;
        let value = &rest[start + 1..];
        Some(value[..value.find(quote)?].to_string())
    })
}

fn env_value(text: &str, key: &str) -> Option<String> {
    live_lines(text).find_map(|line| {
        let value = line.trim().strip_prefix(key)?.strip_prefix('=')?;
        Some(value.trim().trim_matches(['"', '\'']).to_string())
    })
}

/// Returns the database the project's config names, or `None` if there isn't one,
/// it isn't MySQL/MariaDB, or the name fails `backup::valid_name`.
pub fn database(dir: &Path) -> Option<String> {
    let read = |file: &str| fs::read_to_string(dir.join(file)).ok();
    let db = if let Some(text) = read(WORDPRESS) {
        quoted_after(&text, "'DB_NAME'")
    } else if let Some(text) = read(LARAVEL) {
        let mysql =
            env_value(&text, "DB_CONNECTION").is_some_and(|c| c == "mysql" || c == "mariadb");
        // DB_URL overrides DB_DATABASE, and a copy would keep using its database.
        let url = env_value(&text, "DB_URL").is_some_and(|u| !u.is_empty());
        env_value(&text, "DB_DATABASE").filter(|_| mysql && !url)
    } else if let Some(text) = read(MYBB) {
        quoted_after(&text, "['database']['database']")
    } else {
        None
    };
    db.filter(|db| backup::valid_name(db))
}

/// Whether the config uses this ZenLocal's MariaDB rather than another server or port.
/// WordPress and MyBB connect through mysqli, which php.ini points at our port when the
/// host names none. Laravel always passes DB_PORT, 3306 when .env leaves it out.
pub fn uses_this_server(dir: &Path, db_port: u16) -> bool {
    let read = |file: &str| fs::read_to_string(dir.join(file)).ok();
    let (host, port) = if let Some(text) = read(WORDPRESS) {
        let host = quoted_after(&text, "'DB_HOST'").unwrap_or_default();
        let (host, port) = split_port(&host, db_port);
        (host.to_string(), port)
    } else if let Some(text) = read(LARAVEL) {
        let host = env_value(&text, "DB_HOST").unwrap_or_else(|| "127.0.0.1".into());
        let port = env_value(&text, "DB_PORT").and_then(|p| p.parse().ok());
        (host, port.unwrap_or(3306))
    } else if let Some(text) = read(MYBB) {
        let host = quoted_after(&text, "['database']['hostname']").unwrap_or_default();
        let (host, port) = split_port(&host, db_port);
        (host.to_string(), port)
    } else {
        return false;
    };
    let local = ["", "localhost", "127.0.0.1", "::1"].contains(&host.to_lowercase().as_str());
    local && port == db_port
}

/// "localhost:3307", "[::1]:3307", or a bare "::1", which has no port.
fn split_port(host: &str, default: u16) -> (&str, u16) {
    let port = |p: &str| p.parse().unwrap_or(default);
    if let Some(rest) = host.strip_prefix('[') {
        return match rest.split_once(']') {
            Some((ip, tail)) => (ip, tail.strip_prefix(':').map_or(default, port)),
            None => (host, default),
        };
    }
    match host.split_once(':') {
        Some((name, p)) if !p.contains(':') => (name, port(p)),
        _ => (host, default),
    }
}

/// The config is for a MySQL database that ZenLocal can't copy, because the name couldn't
/// be read or it is on another server. A copy of the folder would share it.
pub fn shared_database(dir: &Path, db_port: u16) -> bool {
    let mysql = dir.join(WORDPRESS).is_file()
        || dir.join(MYBB).is_file()
        || fs::read_to_string(dir.join(LARAVEL)).is_ok_and(|text| {
            env_value(&text, "DB_CONNECTION").is_some_and(|c| c == "mysql" || c == "mariadb")
        });
    mysql && !(database(dir).is_some() && uses_this_server(dir, db_port))
}

/// The other projects whose config names `db`.
pub fn database_users(www: &Path, db: &str, except: &str) -> Vec<String> {
    crate::projects(www)
        .into_iter()
        .filter(|name| !name.eq_ignore_ascii_case(except))
        .filter(|name| database(&www.join(name)).is_some_and(|d| d.eq_ignore_ascii_case(db)))
        .collect()
}

/// Points the copied config at `new_db` and `url`. WordPress and MyBB also keep
/// the site URL in the database, so that is updated in `new_db` as well.
fn repoint(paths: &Paths, dir: &Path, old_db: &str, new_db: &str, url: &str) -> Result<(), String> {
    let url = url.trim_end_matches('/');
    let edit = |file: &str, change: &dyn Fn(&str) -> String| -> Result<(), String> {
        let path = dir.join(file);
        let text = fs::read_to_string(&path).map_err(crate::io_text)?;
        fs::write(&path, change(&text)).map_err(crate::io_text)
    };
    // Only replace the name on the `key` line, not wherever else it appears.
    let swap_db = |text: &str, key: &str| -> String {
        let mut out: Vec<String> = Vec::new();
        for line in text.split_inclusive('\n') {
            if line.contains(key) {
                out.push(
                    line.replacen(&format!("'{old_db}'"), &format!("'{new_db}'"), 1)
                        .replacen(&format!("\"{old_db}\""), &format!("\"{new_db}\""), 1),
                );
            } else {
                out.push(line.to_string());
            }
        }
        out.concat()
    };
    let sql = |query: String| -> Result<(), String> {
        let mut cmd = backup::client(paths, "mariadb.exe");
        cmd.arg(new_db).arg("-e").arg(query);
        backup::run(cmd).map(|_| ())
    };

    if dir.join(WORDPRESS).is_file() {
        edit(WORDPRESS, &|t| swap_db(t, "'DB_NAME'"))?;
        let config = fs::read_to_string(dir.join(WORDPRESS)).unwrap_or_default();
        let prefix = quoted_after(&config, "$table_prefix").unwrap_or_else(|| "wp_".into());
        // Errors are ignored because there's no options table until the WordPress
        // installer has run.
        let _ = sql(format!(
            "UPDATE `{prefix}options` SET option_value = '{url}' WHERE option_name IN ('siteurl', 'home')"
        ));
    } else if dir.join(LARAVEL).is_file() {
        edit(LARAVEL, &|t| {
            t.split_inclusive('\n')
                .map(|line| {
                    let end = if line.ends_with("\r\n") {
                        "\r\n"
                    } else if line.ends_with('\n') {
                        "\n"
                    } else {
                        ""
                    };
                    if line.starts_with("DB_DATABASE=") {
                        format!("DB_DATABASE={new_db}{end}")
                    } else if line.starts_with("APP_URL=") {
                        format!("APP_URL={url}{end}")
                    } else {
                        line.to_string()
                    }
                })
                .collect()
        })?;
    } else if dir.join(MYBB).is_file() {
        edit(MYBB, &|t| swap_db(t, "['database']['database']"))?;
        let config = fs::read_to_string(dir.join(MYBB)).unwrap_or_default();
        let prefix =
            quoted_after(&config, "['database']['table_prefix']").unwrap_or_else(|| "mybb_".into());
        // With an empty cookiedomain MyBB uses the request's host.
        let _ = sql(format!(
            "UPDATE `{prefix}settings` SET value = '{url}' WHERE name = 'bburl'; \
             UPDATE `{prefix}settings` SET value = '' WHERE name = 'cookiedomain'"
        ));
        // MyBB reads its settings from this cached copy rather than the table.
        let _ = edit("inc/settings.php", &|t| {
            t.split_inclusive('\n')
                .map(|line| {
                    let end = if line.ends_with("\r\n") {
                        "\r\n"
                    } else if line.ends_with('\n') {
                        "\n"
                    } else {
                        ""
                    };
                    if line.starts_with("$settings['bburl']") {
                        format!("$settings['bburl'] = \"{url}\";{end}")
                    } else if line.starts_with("$settings['cookiedomain']") {
                        format!("$settings['cookiedomain'] = \"\";{end}")
                    } else {
                        line.to_string()
                    }
                })
                .collect()
        });
    }
    Ok(())
}

/// Updates a Laravel .env. APP_URL becomes `new` only if it is currently one of `ours`,
/// the URLs ZenLocal gives the project, and DB_PORT changes from `db_port.0` to
/// `db_port.1` only if it still has the old port, so values the user set by hand are
/// left alone. Returns true if the file was rewritten.
pub fn follow_settings(dir: &Path, ours: &[String], new: &str, db_port: (u16, u16)) -> bool {
    let new = new.trim_end_matches('/');
    // A .env can belong to Docker Compose or point at another server on the same port.
    let our_db = dir.join("artisan").is_file()
        && database(dir).is_some()
        && uses_this_server(dir, db_port.0);
    let (old_port, new_port) = (db_port.0.to_string(), db_port.1.to_string());
    let path = dir.join(LARAVEL);
    let Ok(text) = fs::read_to_string(&path) else {
        return false;
    };
    let mut changed = false;
    let out: String = text
        .split_inclusive('\n')
        .map(|line| {
            let end = &line[line.trim_end().len()..];
            let value = |key: &str| {
                line.trim_end()
                    .strip_prefix(key)
                    .map(|v| v.trim_matches(['"', '\'']))
            };
            let url = value("APP_URL=").map(|v| v.trim_end_matches('/'));
            let known = url.is_some_and(|v| {
                ours.iter()
                    .any(|o| o.trim_end_matches('/').eq_ignore_ascii_case(v))
            });
            if known && url != Some(new) {
                changed = true;
                format!("APP_URL={new}{end}")
            } else if our_db && value("DB_PORT=") == Some(&old_port) && old_port != new_port {
                changed = true;
                format!("DB_PORT={new_port}{end}")
            } else {
                line.to_string()
            }
        })
        .collect();
    // .env holds APP_KEY and is rarely in git, so it is never left half written.
    let tmp = dir.join(".env.zenlocal");
    changed && fs::write(&tmp, out).is_ok() && fs::rename(&tmp, &path).is_ok()
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn free_database(paths: &Paths, project: &str) -> Result<String, String> {
    let taken: Vec<String> = backup::databases(paths)?
        .iter()
        .map(|d| d.to_lowercase())
        .collect();
    let base: String = project
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(56)
        .collect();
    let mut name = base.clone();
    let mut n = 2;
    while taken.contains(&name) || !backup::valid_name(&name) {
        name = format!("{base}_{n}");
        n += 1;
    }
    Ok(name)
}

/// Copies the project folder and its database, if it has one. MariaDB must be
/// running. If anything fails, the new folder and database are removed again.
pub fn copy(paths: &Paths, from: &Path, to: &Path, url: &str, db_port: u16) -> Result<(), String> {
    let old_db = database(from).filter(|_| uses_this_server(from, db_port));
    if let Err(e) = copy_dir(from, to) {
        let _ = fs::remove_dir_all(to);
        return Err(format!("Couldn't copy the folder: {}", crate::io_text(e)));
    }
    if to.join("artisan").is_file() {
        clear_laravel_caches(to);
    }
    let Some(old_db) = old_db else {
        return Ok(());
    };
    let project = to
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let result = (|| {
        let new_db = free_database(paths, &project)?;
        let dump = paths.tmp().join(format!("copy-{new_db}.sql"));
        fs::create_dir_all(paths.tmp()).map_err(crate::io_text)?;
        let mut cmd = backup::client(paths, "mariadb-dump.exe");
        cmd.args([
            "--single-transaction",
            "--routines",
            "--events",
            "--triggers",
            "--hex-blob",
        ])
        .arg(format!("--result-file={}", dump.display()))
        .arg(&old_db);
        let dumped =
            backup::run(cmd).map_err(|e| format!("Couldn't copy the {old_db} database: {e}"));
        let imported = dumped.and_then(|_| backup::import(paths, &dump, &new_db, |_, _| {}));
        let _ = fs::remove_file(&dump);
        if let Err(e) = imported.and_then(|()| repoint(paths, to, &old_db, &new_db, url)) {
            drop_database(paths, &new_db);
            return Err(e);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(to);
    }
    result
}

/// `artisan config:cache` and `optimize` leave these behind. Laravel then ignores .env, and
/// the cached paths point into the original folder.
fn clear_laravel_caches(dir: &Path) {
    let cache = dir.join("bootstrap").join("cache");
    for entry in fs::read_dir(&cache).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "config.php" || name == "events.php" || name.starts_with("routes-") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn drop_database(paths: &Paths, db: &str) {
    let mut cmd = backup::client(paths, "mariadb.exe");
    cmd.args(["-e", &format!("DROP DATABASE IF EXISTS `{db}`")]);
    let _ = backup::run(cmd);
}

/// Takes no backup itself; callers are expected to make one first.
pub fn remove_database(paths: &Paths, db: &str) -> Result<(), String> {
    let mut cmd = backup::client(paths, "mariadb.exe");
    // Same lock_wait_timeout reasoning as in `backup::restore`.
    cmd.arg("-e").arg(format!(
        "SET SESSION lock_wait_timeout = 15; DROP DATABASE IF EXISTS `{db}`"
    ));
    backup::run(cmd).map(|_| ()).map_err(|e| {
        if e.contains("ERROR 1205") {
            format!("Couldn't delete {db}: something still has it open, phpMyAdmin or a running script. Close that and try again.")
        } else {
            format!("Couldn't delete {db}: {e}")
        }
    })
}

/// Moves `dir` to the Recycle Bin. FOF_WANTNUKEWARNING matters here: when the bin
/// can't take the folder (a removable drive, or the bin is turned off), Windows would
/// otherwise delete it permanently without asking. `owner` is the parent window of
/// that prompt.
pub fn to_recycle_bin(dir: &Path, owner: *mut std::ffi::c_void) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW,
    };
    // pFrom is a double-null-terminated list.
    let from: Vec<u16> = dir.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut op = SHFILEOPSTRUCTW {
        hwnd: owner,
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO
            | FOF_NOCONFIRMATION
            | FOF_NOERRORUI
            | FOF_SILENT
            | FOF_WANTNUKEWARNING) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    if code == 0 && op.fAnyOperationsAborted != 0 && dir.exists() {
        return Err(format!("{} was kept.", dir.display()));
    }
    if code != 0 || op.fAnyOperationsAborted != 0 || dir.exists() {
        return Err(format!(
            "Couldn't move {} to the Recycle Bin. A file in it may be open in another program.",
            dir.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with(name: &str, file: &str, text: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
        fs::write(dir.join(file), text).unwrap();
        dir
    }

    #[test]
    fn block_comments_are_skipped() {
        let text = "/*\ndefine( 'DB_NAME', 'old' );\n*/\n/* x */ \ndefine( 'DB_NAME', 'blog' ); /* note\nstill */\n";
        assert_eq!(quoted_after(text, "'DB_NAME'").as_deref(), Some("blog"));
    }

    #[test]
    fn only_configs_for_this_server_count() {
        let wp = |host: &str| {
            let text =
                format!("<?php\ndefine( 'DB_NAME', 'blog' );\ndefine( 'DB_HOST', '{host}' );\n");
            uses_this_server(&dir_with("zenlocal-server-wp", WORDPRESS, &text), 3307)
        };
        assert!(wp("localhost") && wp("127.0.0.1:3307") && wp("[::1]:3307") && wp("::1"));
        assert!(!wp("localhost:3306") && !wp("db.example.com") && !wp("192.168.1.5"));

        let env =
            |text: &str| uses_this_server(&dir_with("zenlocal-server-env", LARAVEL, text), 3306);
        assert!(env("DB_CONNECTION=mysql\nDB_DATABASE=shop\n"));
        assert!(env("DB_HOST=localhost\nDB_PORT=3306\n"));
        assert!(
            !env("DB_HOST=mysql\nDB_PORT=3306\n"),
            "a Docker service name"
        );
        assert!(!env("DB_HOST=127.0.0.1\nDB_PORT=3307\n"));
    }

    #[test]
    fn copies_that_would_share_the_database_are_flagged() {
        let env = |text: &str| dir_with("zenlocal-shared-env", LARAVEL, text);
        assert!(!shared_database(
            &env("DB_CONNECTION=mysql\nDB_DATABASE=shop\n"),
            3306
        ));
        assert!(!shared_database(&env("DB_CONNECTION=sqlite\n"), 3306));
        let url = env("DB_CONNECTION=mysql\nDB_URL=mysql://root@127.0.0.1/shop\nDB_DATABASE=x\n");
        assert_eq!(database(&url), None);
        assert!(shared_database(&url, 3306));
        assert!(shared_database(&env("DB_CONNECTION=mysql\n"), 3306));
        let wp = "<?php\ndefine( 'DB_NAME', 'blog' );\ndefine( 'DB_HOST', 'db.example.com' );\n";
        assert!(shared_database(
            &dir_with("zenlocal-shared-wp", WORDPRESS, wp),
            3306
        ));
    }

    #[test]
    fn a_copied_laravel_app_drops_its_config_cache() {
        let from = dir_with(
            "zenlocal-copy-from",
            "bootstrap/cache/config.php",
            "<?php return [];",
        );
        for file in [
            "artisan",
            "bootstrap/cache/routes-v7.php",
            "bootstrap/cache/packages.php",
        ] {
            fs::write(from.join(file), "").unwrap();
        }
        fs::write(from.join(LARAVEL), "DB_CONNECTION=sqlite\n").unwrap();
        let to = std::env::temp_dir().join("zenlocal-copy-to");
        let _ = fs::remove_dir_all(&to);
        let paths = Paths::new(Path::new("").into(), std::env::temp_dir());

        copy(&paths, &from, &to, "http://copy.localhost", 3306).unwrap();

        let cache = to.join("bootstrap/cache");
        assert!(!cache.join("config.php").exists() && !cache.join("routes-v7.php").exists());
        assert!(cache.join("packages.php").exists());
        assert!(from.join("bootstrap/cache/config.php").exists());
        let _ = fs::remove_dir_all(&to);
    }

    #[test]
    fn projects_sharing_a_database_are_found() {
        let www = std::env::temp_dir().join("zenlocal-shared-db");
        let _ = fs::remove_dir_all(&www);
        for (name, db) in [("shop", "laravel"), ("shop2", "Laravel"), ("blog", "blog")] {
            fs::create_dir_all(www.join(name)).unwrap();
            let env = format!("DB_CONNECTION=mysql\nDB_DATABASE={db}\n");
            fs::write(www.join(name).join(LARAVEL), env).unwrap();
        }
        assert_eq!(database_users(&www, "laravel", "shop"), ["shop2"]);
        assert!(database_users(&www, "blog", "blog").is_empty());
        let _ = fs::remove_dir_all(&www);
    }

    #[test]
    fn finds_the_database_in_each_config() {
        let wp = dir_with(
            "zenlocal-project-wp",
            WORDPRESS,
            "<?php\n// define( 'DB_NAME', 'old' );\ndefine( 'DB_NAME', 'blog' );\n$table_prefix = 'wp_';\n",
        );
        assert_eq!(database(&wp).as_deref(), Some("blog"));

        let laravel = dir_with(
            "zenlocal-project-laravel",
            LARAVEL,
            "APP_URL=http://shop.test\nDB_CONNECTION=mysql\n# DB_DATABASE=x\nDB_DATABASE=shop\n",
        );
        assert_eq!(database(&laravel).as_deref(), Some("shop"));
        let sqlite = dir_with(
            "zenlocal-project-sqlite",
            LARAVEL,
            "DB_CONNECTION=sqlite\nDB_DATABASE=shop\n",
        );
        assert_eq!(database(&sqlite), None);

        let mybb = dir_with(
            "zenlocal-project-mybb",
            MYBB,
            "<?php\n$config['database']['type'] = 'mysqli';\n$config['database']['database'] = \"forum\";\n",
        );
        assert_eq!(database(&mybb).as_deref(), Some("forum"));

        let ours = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let shop = ours(&[
            "http://shop.test/",
            "https://shop.test/",
            "http://shop.localhost/",
            "https://shop.localhost/",
        ]);
        assert!(follow_settings(
            &laravel,
            &shop,
            "https://shop.localhost/",
            (3306, 3306)
        ));
        let env = fs::read_to_string(laravel.join(LARAVEL)).unwrap();
        assert!(
            env.starts_with("APP_URL=https://shop.localhost\nDB_CONNECTION=mysql\n"),
            "{env}"
        );
        assert!(!follow_settings(
            &laravel,
            &shop,
            "https://shop.localhost/",
            (3306, 3306)
        ));
        fs::write(
            laravel.join(LARAVEL),
            "APP_URL=\"https://shop.localhost\"\r\nDB_DATABASE=shop\r\n",
        )
        .unwrap();
        assert!(follow_settings(
            &laravel,
            &shop,
            "http://shop.test/",
            (3306, 3306)
        ));
        assert_eq!(
            fs::read_to_string(laravel.join(LARAVEL)).unwrap(),
            "APP_URL=http://shop.test\r\nDB_DATABASE=shop\r\n"
        );
        let env =
            "APP_URL=http://shop.test\nDB_CONNECTION=mysql\nDB_DATABASE=shop\nDB_PORT=3306\r\n";
        fs::write(laravel.join(LARAVEL), env).unwrap();
        let port_changed = || follow_settings(&laravel, &shop, "http://shop.test/", (3306, 3307));
        assert!(!port_changed(), "not a Laravel app without artisan");
        fs::write(laravel.join("artisan"), "").unwrap();
        assert!(port_changed());
        assert_eq!(
            fs::read_to_string(laravel.join(LARAVEL)).unwrap(),
            env.replace("3306", "3307")
        );
        assert!(!laravel.join(".env.zenlocal").exists());
        fs::write(
            laravel.join(LARAVEL),
            env.replace("DB_PORT", "DB_HOST=mysql\nDB_PORT"),
        )
        .unwrap();
        assert!(!port_changed(), "a Docker database");
        fs::write(laravel.join(LARAVEL), "DB_PORT=3310\n").unwrap();
        assert!(!follow_settings(
            &laravel,
            &shop,
            "http://shop.test/",
            (3306, 3307)
        ));
        fs::write(laravel.join(LARAVEL), "APP_URL=https://my-own.dev\n").unwrap();
        assert!(!follow_settings(
            &laravel,
            &shop,
            "https://shop.localhost/",
            (3306, 3306)
        ));

        let plain = dir_with("zenlocal-project-plain", "index.php", "<?php echo 1;");
        assert_eq!(database(&plain), None);
        let odd = dir_with(
            "zenlocal-project-odd",
            WORDPRESS,
            "define('DB_NAME', 'a`b');",
        );
        assert_eq!(database(&odd), None);

        for d in [wp, laravel, sqlite, mybb, plain, odd] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    #[ignore = "needs MariaDB from `npm run fetch-stack` and uses the real Recycle Bin"]
    fn copy_and_remove_with_the_database() {
        use crate::config::Settings;
        use crate::service::{Service, Services};

        let root = std::env::temp_dir().join("zenlocal-project-copy-test");
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::new(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack"),
            root.clone(),
        );
        let settings = Settings {
            db_port: 3316,
            ..Default::default()
        };
        let mut services = Services::default();
        services.start(Service::Mariadb, &paths, &settings).unwrap();
        let sql = |q: &str| {
            let mut cmd = backup::client(&paths, "mariadb.exe");
            cmd.args(["-N", "-B", "-e", q]);
            backup::run(cmd).unwrap().trim().to_string()
        };

        let result = std::panic::catch_unwind(|| {
            let www = root.join("www");
            let blog = www.join("blog");
            fs::create_dir_all(blog.join("wp-content")).unwrap();
            fs::write(blog.join("wp-content").join("photo.jpg"), [1u8, 2, 3]).unwrap();
            fs::write(
                blog.join(WORDPRESS),
                "<?php\ndefine( 'DB_NAME', 'blog' );\ndefine( 'DB_USER', 'root' );\n$table_prefix = 'wp_';\n",
            )
            .unwrap();
            sql("CREATE DATABASE blog; CREATE TABLE blog.wp_options (option_name VARCHAR(64), option_value TEXT); \
                 INSERT INTO blog.wp_options VALUES ('siteurl', 'https://blog.test'), ('home', 'https://blog.test'), ('blogname', 'Günlük')");
            // Take blog_copy so the copy has to fall back to blog_copy_2.
            sql("CREATE DATABASE blog_copy");

            let copy = www.join("blog-copy");
            super::copy(
                &paths,
                &blog,
                &copy,
                "https://blog-copy.test/",
                settings.db_port,
            )
            .unwrap();
            assert_eq!(
                fs::read(copy.join("wp-content").join("photo.jpg")).unwrap(),
                [1, 2, 3]
            );
            assert_eq!(database(&copy).as_deref(), Some("blog_copy_2"));
            assert_eq!(
                sql("SELECT GROUP_CONCAT(option_value ORDER BY option_name) FROM blog_copy_2.wp_options"),
                "Günlük,https://blog-copy.test,https://blog-copy.test"
            );
            assert_eq!(
                sql("SELECT option_value FROM blog.wp_options WHERE option_name = 'home'"),
                "https://blog.test"
            );

            let broken = www.join("broken");
            fs::create_dir_all(&broken).unwrap();
            fs::write(broken.join(WORDPRESS), "define( 'DB_NAME', 'not_there' );").unwrap();
            assert!(super::copy(
                &paths,
                &broken,
                &www.join("broken-copy"),
                "https://broken-copy.test/",
                settings.db_port,
            )
            .is_err());
            assert!(!www.join("broken-copy").exists());
            assert!(!sql("SHOW DATABASES")
                .lines()
                .any(|d| d.starts_with("broken")));

            remove_database(&paths, "blog_copy_2").unwrap();
            assert!(!sql("SHOW DATABASES").lines().any(|d| d == "blog_copy_2"));
            to_recycle_bin(&copy, std::ptr::null_mut()).unwrap();
            assert!(!copy.exists() && blog.exists());
        });
        services.stop(Service::Mariadb, &paths);
        let _ = fs::remove_dir_all(&root);
        if let Err(e) = result {
            std::panic::resume_unwind(e);
        }
    }
}
