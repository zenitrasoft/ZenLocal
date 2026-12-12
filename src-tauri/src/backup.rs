//! Database backups in `<root>\backups\<timestamp>\<db>.sql`, and streaming import
//! for .sql files too large for phpMyAdmin's upload.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use serde::Serialize;

use crate::config::Paths;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const KEEP: usize = 10;

pub const DAILY: Duration = Duration::from_secs(20 * 60 * 60);

const SYSTEM_DATABASES: [&str; 4] = ["information_schema", "mysql", "performance_schema", "sys"];

// `names` sorts backups as plain strings, so this has to sort chronologically.
const NAME_FORMAT: &str = "%Y-%m-%d_%H-%M-%S";

#[derive(Serialize)]
pub struct Backup {
    pub name: String,
    pub label: String,
    pub databases: Vec<String>,
    pub size: u64,
}

pub fn dir(paths: &Paths) -> PathBuf {
    paths.root.join("backups")
}

pub(crate) fn client(paths: &Paths, exe: &str) -> Command {
    let mut cmd = Command::new(paths.mariadb().join("bin").join(exe));
    // --defaults-file has to be the first argument. The [client] section of
    // my.ini supplies host, port and user.
    cmd.arg(format!(
        "--defaults-file={}",
        paths.conf().join("my.ini").display()
    ))
    .stdin(Stdio::null())
    .creation_flags(CREATE_NO_WINDOW);
    cmd
}

pub(crate) fn run(mut cmd: Command) -> Result<String, String> {
    let out = cmd.output().map_err(crate::io_text)?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn quote(db: &str) -> String {
    format!("`{}`", db.replace('`', "``"))
}

pub fn databases(paths: &Paths) -> Result<Vec<String>, String> {
    let mut cmd = client(paths, "mariadb.exe");
    cmd.args(["-N", "-B", "-e", "SHOW DATABASES"]);
    let out = run(cmd).map_err(|e| format!("Couldn't list the databases: {e}"))?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|db| !db.is_empty() && !SYSTEM_DATABASES.contains(db))
        .map(String::from)
        .collect())
}

/// Returns the new backup's folder name, or `None` when there is nothing to back up.
pub fn create(paths: &Paths) -> Result<Option<String>, String> {
    let mut dbs = databases(paths)?;
    // MariaDB creates a `test` database on install. Leave it out while it's still empty.
    if dbs.iter().any(|db| db == "test") {
        let mut cmd = client(paths, "mariadb.exe");
        cmd.args([
            "-N",
            "-B",
            "-e",
            "SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'test'",
        ]);
        if run(cmd).is_ok_and(|n| n.trim() == "0") {
            dbs.retain(|db| db != "test");
        }
    }
    if dbs.is_empty() {
        return Ok(None);
    }

    let name = chrono::Local::now().format(NAME_FORMAT).to_string();
    // Dump into a dot-prefixed folder and rename it at the end, so a half-written
    // backup never shows up in the list.
    let partial = dir(paths).join(format!(".{name}"));
    fs::create_dir_all(&partial).map_err(|e| write_error(paths, e))?;

    for db in &dbs {
        let mut cmd = client(paths, "mariadb-dump.exe");
        cmd.args([
            "--single-transaction",
            "--routines",
            "--events",
            "--triggers",
            "--hex-blob",
        ])
        .arg(format!(
            "--result-file={}",
            partial.join(format!("{db}.sql")).display()
        ))
        .arg(db);
        if let Err(e) = run(cmd) {
            let _ = fs::remove_dir_all(&partial);
            return Err(format!("Couldn't back up {db}: {e}"));
        }
    }

    crate::rename(&partial, &dir(paths).join(&name)).map_err(|e| write_error(paths, e))?;
    Ok(Some(name))
}

fn write_error(paths: &Paths, e: std::io::Error) -> String {
    format!(
        "Couldn't write to {}: {}",
        dir(paths).display(),
        crate::io_text(e)
    )
}

fn is_backup_name(name: &str) -> bool {
    taken(name).is_some()
}

fn names(paths: &Paths) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir(paths))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_backup_name(n))
        .collect();
    names.sort();
    names.reverse();
    names
}

/// Newest first.
pub fn list(paths: &Paths) -> Vec<Backup> {
    names(paths)
        .into_iter()
        .map(|name| {
            let folder = dir(paths).join(&name);
            let mut databases = Vec::new();
            let mut size = 0;
            for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
                let file = entry.file_name().to_string_lossy().into_owned();
                if let Some(db) = file.strip_suffix(".sql") {
                    databases.push(db.to_string());
                    size += entry.metadata().map(|m| m.len()).unwrap_or(0);
                }
            }
            databases.sort_by_key(|d| d.to_lowercase());
            Backup {
                label: label(&name),
                name,
                databases,
                size,
            }
        })
        .collect()
}

fn taken(name: &str) -> Option<chrono::NaiveDateTime> {
    chrono::NaiveDateTime::parse_from_str(name, NAME_FORMAT).ok()
}

fn label(name: &str) -> String {
    taken(name)
        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| name.to_string())
}

/// Returns `(name, label)` for the newest backup.
pub fn newest(paths: &Paths) -> Option<(String, String)> {
    let name = names(paths).into_iter().next()?;
    let label = label(&name);
    Some((name, label))
}

pub fn due(paths: &Paths) -> bool {
    let Some((name, _)) = newest(paths) else {
        return true;
    };
    let when = taken(&name)
        .and_then(|t| t.and_local_timezone(chrono::Local).earliest())
        .map(SystemTime::from);
    match when.and_then(|t| t.elapsed().ok()) {
        Some(age) => age > DAILY,
        None => false,
    }
}

pub fn prune(paths: &Paths) {
    for name in names(paths).into_iter().skip(KEEP) {
        let _ = fs::remove_dir_all(dir(paths).join(name));
    }
}

fn file(paths: &Paths, backup: &str, db: &str) -> Result<PathBuf, String> {
    let path = dir(paths).join(backup).join(format!("{db}.sql"));
    // Both names come from the UI, so don't let either one point outside the backups folder.
    if !is_backup_name(backup) || db.contains(['/', '\\']) || !path.is_file() {
        return Err(format!("{backup} has no backup of {db}."));
    }
    Ok(path)
}

/// Drops `db` and reloads it from `backup`.
pub fn restore(paths: &Paths, backup: &str, db: &str) -> Result<(), String> {
    let sql = file(paths, backup, db)?;

    // DROP DATABASE waits for open transactions (phpMyAdmin, a running script), and
    // lock_wait_timeout defaults to a year. With 15 s it fails with ERROR 1205 instead.
    let mut cmd = client(paths, "mariadb.exe");
    cmd.arg("-e").arg(format!(
        "SET SESSION lock_wait_timeout = 15; DROP DATABASE IF EXISTS {0}; CREATE DATABASE {0}",
        quote(db)
    ));
    run(cmd).map_err(|e| {
        if e.contains("ERROR 1205") {
            format!("Couldn't restore {db}: something still has it open, phpMyAdmin or a running script. Close that and try again.")
        } else {
            format!("Couldn't restore {db}: {e}")
        }
    })?;

    let mut cmd = client(paths, "mariadb.exe");
    cmd.arg(db).stdin(File::open(&sql).map_err(crate::io_text)?);
    run(cmd).map_err(|e| format!("Couldn't restore {db}: {e}"))?;
    Ok(())
}

pub fn valid_name(db: &str) -> bool {
    // mariadb and mariadb-dump would read a name starting with '-' as an option.
    !db.is_empty()
        && !db.starts_with('-')
        && db.len() <= 64
        && db
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !SYSTEM_DATABASES.contains(&db.to_lowercase().as_str())
}

/// `progress` is called with `(sent, total)` in bytes.
pub fn import(
    paths: &Paths,
    sql: &Path,
    db: &str,
    progress: impl Fn(u64, u64),
) -> Result<(), String> {
    let file_name = sql
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut file = File::open(sql).map_err(crate::io_text)?;
    let total = file.metadata().map_err(crate::io_text)?.len();

    let mut cmd = client(paths, "mariadb.exe");
    cmd.arg("-e").arg(format!(
        "CREATE DATABASE IF NOT EXISTS {} CHARACTER SET utf8mb4",
        quote(db)
    ));
    run(cmd).map_err(|e| format!("Couldn't create {db}: {e}"))?;

    // A dump can create a table before the table its foreign key refers to.
    let mut cmd = client(paths, "mariadb.exe");
    cmd.arg("--init-command=SET foreign_key_checks = 0")
        .arg(db)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(crate::io_text)?;
    let mut stderr = child.stderr.take().unwrap();
    let errors = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });

    let mut stdin = child.stdin.take().unwrap();
    let mut buf = vec![0; 1 << 20];
    let mut sent = 0;
    loop {
        let n = file.read(&mut buf).map_err(crate::io_text)?;
        // The client exits on the first SQL error and writes start failing. The
        // reason ends up on stderr, so just stop sending.
        if n == 0 || stdin.write_all(&buf[..n]).is_err() {
            break;
        }
        sent += n as u64;
        progress(sent, total);
    }
    drop(stdin);
    let status = child.wait().map_err(crate::io_text)?;
    let errors = errors.join().unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    let error = errors
        .lines()
        .find(|l| l.starts_with("ERROR"))
        .unwrap_or(errors.trim());
    Err(format!("{file_name} stopped partway: {error}"))
}

/// Moves the data directory aside as `<name>-<why>-<timestamp>` so that MariaDB
/// initializes a fresh one. Nothing is deleted.
pub fn set_aside_data(paths: &Paths, why: &str) -> Result<PathBuf, String> {
    let data = paths.data();
    let stamp = chrono::Local::now().format(NAME_FORMAT);
    let name = data.file_name().unwrap_or_default().to_string_lossy();
    let aside = data.with_file_name(format!("{name}-{why}-{stamp}"));
    crate::rename(&data, &aside)
        .map_err(|e| format!("Couldn't move {}: {}", data.display(), crate::io_text(e)))?;
    Ok(aside)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::service::{Service, Services};
    use tauri::async_runtime::block_on;

    fn temp_paths(name: &str) -> Paths {
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        Paths::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack"),
            root,
        )
    }

    // Reproduces create()'s first write failing because a file sits where the
    // backups folder should be.
    #[test]
    fn a_failed_backup_says_where_in_english() {
        let paths = temp_paths("zenlocal-backup-error-test");
        fs::create_dir_all(&paths.root).unwrap();
        fs::write(dir(&paths), "").unwrap();
        let err = fs::create_dir_all(dir(&paths).join(".x"))
            .map_err(|e| write_error(&paths, e))
            .unwrap_err();
        assert!(
            err.starts_with(&format!("Couldn't write to {}", dir(&paths).display())),
            "{err}"
        );
        assert!(
            err.ends_with(')') && err.contains("(Windows error "),
            "{err}"
        );
        assert!(err.is_ascii(), "Windows' own text got through: {err}");
        let _ = fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn prune_keeps_the_newest() {
        let paths = temp_paths("zenlocal-prune-test");
        for day in 1..=13 {
            fs::create_dir_all(dir(&paths).join(format!("2026-12-{day:02}_10-00-00"))).unwrap();
        }
        fs::create_dir_all(dir(&paths).join("my own folder")).unwrap();

        prune(&paths);

        let left = names(&paths);
        assert_eq!(left.len(), KEEP);
        assert_eq!(left[0], "2026-12-13_10-00-00");
        assert_eq!(left[KEEP - 1], "2026-12-04_10-00-00");
        assert!(dir(&paths).join("my own folder").exists());
        let _ = fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn names_from_the_panel_stay_inside_backups() {
        let paths = temp_paths("zenlocal-names-test");
        let backup = dir(&paths).join("2026-12-10_10-00-00");
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join("shop.sql"), "").unwrap();

        assert!(file(&paths, "2026-12-10_10-00-00", "shop").is_ok());
        assert!(file(&paths, "..", "shop").is_err());
        assert!(file(&paths, "2026-12-10_10-00-00", "../shop").is_err());
        assert!(file(&paths, "2026-12-10_10-00-00", "missing").is_err());
        let _ = fs::remove_dir_all(&paths.root);
    }

    fn sql(paths: &Paths, query: &str) -> String {
        let mut cmd = client(paths, "mariadb.exe");
        cmd.args(["-N", "-B", "-e", query]);
        run(cmd).unwrap().trim().to_string()
    }

    #[test]
    fn import_names_are_checked() {
        assert!(valid_name("shop_2026-12") && valid_name("Shop"));
        assert!(!valid_name("") && !valid_name("a b") && !valid_name("x`y") && !valid_name("../x"));
        assert!(!valid_name("mysql") && !valid_name("Information_Schema"));
        assert!(!valid_name(&"a".repeat(65)) && !valid_name("--version"));
    }

    #[test]
    #[ignore = "needs MariaDB from `npm run fetch-stack` and writes a ~100 MB dump"]
    fn big_sql_files_import_in_pieces() {
        let paths = temp_paths("zenlocal-import-test");
        let settings = Settings {
            db_port: 3317,
            ..Default::default()
        };
        let mut services = Services::default();
        services.start(Service::Mariadb, &paths, &settings).unwrap();

        let result = std::panic::catch_unwind(|| {
            let dump = paths.root.join("shop.sql");
            let mut f = std::io::BufWriter::new(File::create(&dump).unwrap());
            writeln!(f, "CREATE TABLE orders (id INT PRIMARY KEY, item INT, note TEXT, FOREIGN KEY (item) REFERENCES items(id));").unwrap();
            writeln!(
                f,
                "CREATE TABLE items (id INT PRIMARY KEY, name VARCHAR(50));"
            )
            .unwrap();
            writeln!(f, "INSERT INTO items VALUES (1, 'Çay bardağı şık');").unwrap();
            let note = "ğüşıöç ".repeat(60);
            for chunk in 0..2600 {
                let rows: Vec<String> = (0..50)
                    .map(|i| format!("({}, 1, '{note}')", chunk * 50 + i))
                    .collect();
                writeln!(f, "INSERT INTO orders VALUES {};", rows.join(",")).unwrap();
            }
            drop(f);
            let total = fs::metadata(&dump).unwrap().len();
            assert!(total > 90_000_000, "{total}");

            let calls = std::cell::Cell::new(0u64);
            let last = std::cell::Cell::new(0u64);
            import(&paths, &dump, "shop", |sent, of| {
                assert_eq!(of, total);
                calls.set(calls.get() + 1);
                last.set(sent);
            })
            .unwrap();
            assert!(calls.get() > 50 && last.get() == total);
            assert_eq!(sql(&paths, "SELECT COUNT(*) FROM shop.orders"), "130000");
            assert_eq!(
                sql(&paths, "SELECT name FROM shop.items"),
                "Çay bardağı şık"
            );

            let broken = paths.root.join("broken.sql");
            fs::write(&broken, "CREATE TABLE a (id INT);\nINSERT INTO a VALUES (1);\nINSERT INTO nope VALUES (2);\n").unwrap();
            let err = import(&paths, &broken, "other", |_, _| {}).unwrap_err();
            assert!(
                err.starts_with("broken.sql stopped partway: ERROR 1146")
                    && err.contains("at line 3"),
                "{err}"
            );
        });
        services.stop(Service::Mariadb, &paths);
        let _ = fs::remove_dir_all(&paths.root);
        if let Err(e) = result {
            std::panic::resume_unwind(e);
        }
    }

    #[test]
    #[ignore = "needs MariaDB from `npm run fetch-stack`"]
    fn backup_restore_and_recover() {
        let paths = temp_paths("zenlocal-backup-test");
        let settings = Settings {
            db_port: 3318,
            ..Default::default()
        };
        let mut services = Services::default();
        services.start(Service::Mariadb, &paths, &settings).unwrap();

        let result = std::panic::catch_unwind(|| {
            sql(&paths, "DROP DATABASE test");
            assert_eq!(create(&paths).unwrap(), None, "nothing to back up yet");

            sql(&paths, "CREATE DATABASE shop; CREATE TABLE shop.items (name VARCHAR(20)); INSERT INTO shop.items VALUES ('çay')");
            sql(
                &paths,
                "CREATE DATABASE `my-blog`; CREATE TABLE `my-blog`.posts (id INT)",
            );
            // The name has to reach the server as UTF-8, not in the ANSI code page.
            sql(&paths, "CREATE DATABASE müşteri; CREATE TABLE müşteri.ürünler (ad VARCHAR(20)); INSERT INTO müşteri.ürünler VALUES ('çay')");
            let hex: String = "müşteri".bytes().map(|b| format!("{b:02X}")).collect();
            assert_eq!(sql(&paths, "SELECT HEX(SCHEMA_NAME) FROM information_schema.SCHEMATA WHERE SCHEMA_NAME LIKE 'm%teri'"), hex);
            let name = create(&paths).unwrap().unwrap();
            let list = list(&paths);
            assert_eq!(list[0].databases, ["my-blog", "müşteri", "shop"]);
            sql(&paths, "DROP DATABASE müşteri");
            restore(&paths, &name, "müşteri").unwrap();
            assert_eq!(sql(&paths, "SELECT ad FROM müşteri.ürünler"), "çay");
            assert!(!due(&paths));

            sql(
                &paths,
                "UPDATE shop.items SET name = 'broken'; CREATE TABLE shop.extra (x INT)",
            );
            restore(&paths, &name, "shop").unwrap();
            assert_eq!(sql(&paths, "SELECT name FROM shop.items"), "çay");
            assert_eq!(sql(&paths, "SHOW TABLES FROM shop"), "items");

            // With a transaction open on another connection, restore should give up at
            // lock_wait_timeout rather than hang.
            let mut open = client(&paths, "mariadb.exe")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            use std::io::Write;
            writeln!(
                open.stdin.as_mut().unwrap(),
                "BEGIN; SELECT * FROM shop.items;"
            )
            .unwrap();
            std::thread::sleep(Duration::from_secs(1));
            let started = std::time::Instant::now();
            let err = restore(&paths, &name, "shop").unwrap_err();
            let _ = open.kill();
            let _ = open.wait();
            assert!(err.contains("something still has it open"), "{err}");
            assert!(started.elapsed() < Duration::from_secs(30));
            assert_eq!(sql(&paths, "SELECT name FROM shop.items"), "çay");
            name
        });

        services.stop(Service::Mariadb, &paths);
        let name = result.unwrap();
        let aside = set_aside_data(&paths, "broken").unwrap();
        assert!(aside.join("shop").exists());
        services.start(Service::Mariadb, &paths, &settings).unwrap();
        let recovered = std::panic::catch_unwind(|| {
            assert_eq!(sql(&paths, "SHOW DATABASES LIKE 'shop'"), "");
            for db in ["my-blog", "shop"] {
                restore(&paths, &name, db).unwrap();
            }
            sql(&paths, "SELECT name FROM shop.items")
        });
        services.stop_all(&paths);
        assert_eq!(recovered.unwrap(), "çay");
        let _ = fs::remove_dir_all(&paths.root);
    }

    #[test]
    #[ignore = "needs MariaDB from `npm run fetch-stack` and downloads MariaDB 10.11"]
    fn databases_move_to_an_older_mariadb() {
        use crate::config::Selected;
        use crate::versions::{self, Kind};

        let paths = temp_paths("zenlocal-move-test");
        let settings = Settings {
            db_port: 3319,
            ..Default::default()
        };
        let mut services = Services::default();
        services.start(Service::Mariadb, &paths, &settings).unwrap();
        sql(&paths, "CREATE DATABASE shop; CREATE TABLE shop.items (name VARCHAR(20)) CHARACTER SET utf8mb4 COLLATE utf8mb4_uca1400_ai_ci; INSERT INTO shop.items VALUES ('çay')");
        let name = create(&paths).unwrap().unwrap();
        services.stop(Service::Mariadb, &paths);

        let list = block_on(versions::available(Kind::Mariadb)).unwrap();
        let old = list
            .iter()
            .find(|r| r.version.starts_with("10.11."))
            .unwrap();
        block_on(versions::download(&paths, Kind::Mariadb, old, |_, _| {})).unwrap();
        paths.select(Selected {
            mariadb: Some(old.version.clone()),
            ..Default::default()
        });
        services.start(Service::Mariadb, &paths, &settings).unwrap();
        let moved = std::panic::catch_unwind(|| {
            assert!(sql(&paths, "SELECT VERSION()").starts_with("10.11."));
            restore(&paths, &name, "shop").unwrap();
            sql(&paths, "SELECT name FROM shop.items")
        });
        services.stop_all(&paths);
        assert_eq!(moved.unwrap(), "çay");
        let _ = fs::remove_dir_all(&paths.root);
    }
}
