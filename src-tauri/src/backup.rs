//! Database backups in `<root>\backups\<timestamp>\<db>.sql`, and streaming import
//! for .sql files too large for phpMyAdmin's upload.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use serde::Serialize;

use crate::config::{Paths, Settings};
use crate::service::{Service, Services};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const KEEP: usize = 10;

/// On top of the newest KEEP, the newest backup of each of the last this many days stays,
/// so a busy day of imports and restores can't push out the daily history.
const DAYS: i64 = 14;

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
        // The client warns about this on every passwordless login over TCP.
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = stderr
            .lines()
            .filter(|l| !l.starts_with("WARNING: option --ssl-verify-server-cert"))
            .collect();
        return Err(lines.join("\n").trim().to_string());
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

/// Database names can hold characters a Windows file name can't, and con or nul.x would be a
/// device. Those characters become @ and four hex digits, like in MariaDB's own folders.
fn file_name(db: &str) -> String {
    const DEVICES: [&str; 22] = [
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
        "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    ];
    let base = db.split('.').next().unwrap_or_default().trim_end();
    let device = DEVICES.contains(&base.to_lowercase().as_str());
    let mut name = String::new();
    for (i, c) in db.chars().enumerate() {
        if "<>:\"/\\|?*@".contains(c) || c.is_control() || (i == 0 && device) {
            name.push_str(&format!("@{:04x}", c as u32));
        } else {
            name.push(c);
        }
    }
    name + ".sql"
}

fn db_name(file_name: &str) -> Option<String> {
    let stem = file_name.strip_suffix(".sql")?;
    let mut name = String::new();
    let mut rest = stem;
    while let Some(at) = rest.find('@') {
        name.push_str(&rest[..at]);
        let code = rest.get(at + 1..at + 5);
        match code
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .and_then(char::from_u32)
        {
            Some(c) => {
                name.push(c);
                rest = &rest[at + 5..];
            }
            None => {
                name.push('@');
                rest = &rest[at + 1..];
            }
        }
    }
    name.push_str(rest);
    Some(name)
}

/// mariadb-dump writes this last, so a dump without it stopped partway.
fn finished(dump: &Path) -> bool {
    let Ok(mut f) = File::open(dump) else {
        return false;
    };
    let mut tail = Vec::new();
    f.seek(SeekFrom::End(-256))
        .or_else(|_| f.seek(SeekFrom::Start(0)))
        .is_ok()
        && f.read_to_end(&mut tail).is_ok()
        && String::from_utf8_lossy(&tail).contains("-- Dump completed")
}

#[derive(Debug, Default)]
pub struct Created {
    /// None when there are no databases or none of them could be dumped.
    pub name: Option<String>,
    /// Databases left out because their dump stopped partway.
    pub missing: Vec<String>,
    /// mariadb-dump's first error for each database that had one. --force carries a dump on
    /// past a broken view or table, so most of these are in the backup, minus that object.
    pub errors: Vec<(String, String)>,
}

impl Created {
    /// For the panel, None when everything was backed up.
    pub fn problem(&self) -> Option<String> {
        if self.errors.is_empty() {
            return None;
        }
        let what = if self.name.is_none() {
            "Nothing could be backed up."
        } else if self.missing.is_empty() {
            "The backup skipped things it couldn't read."
        } else {
            "Some databases couldn't be backed up."
        };
        let details: Vec<String> = self
            .errors
            .iter()
            .map(|(db, e)| format!("{db}: {e}"))
            .collect();
        Some(format!("{what}\n{}", details.join("\n")))
    }

    /// For the backup taken before databases are dropped or overwritten. The ones
    /// `at_risk` has to be in it; other databases failing doesn't stop anything.
    pub fn require(self, at_risk: impl Fn(&str) -> bool) -> Result<Option<String>, String> {
        if let Some(db) = self.missing.iter().find(|db| at_risk(db)) {
            let error = self
                .errors
                .iter()
                .find(|(d, _)| d == db)
                .map_or("", |(_, e)| e.as_str());
            return Err(format!(
                "Couldn't back up {db} first, so nothing was changed.\n{error}"
            ));
        }
        Ok(self.name)
    }
}

pub fn create(paths: &Paths) -> Result<Created, String> {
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
        return Ok(Created::default());
    }

    let name = chrono::Local::now().format(NAME_FORMAT).to_string();
    // Dump into a dot-prefixed folder and rename it at the end, so a half-written
    // backup never shows up in the list.
    let partial = dir(paths).join(format!(".{name}"));
    fs::create_dir_all(&partial).map_err(|e| write_error(paths, e))?;

    let mut created = Created::default();
    for db in &dbs {
        let dump = partial.join(file_name(db));
        let mut cmd = client(paths, "mariadb-dump.exe");
        cmd.args([
            "--single-transaction",
            "--routines",
            "--events",
            "--triggers",
            "--hex-blob",
            "--comments",
            "--force",
        ])
        .arg(format!("--result-file={}", dump.display()))
        .arg("--")
        .arg(db);
        let Err(e) = run(cmd) else {
            continue;
        };
        if !finished(&dump) {
            let _ = fs::remove_file(&dump);
            created.missing.push(db.clone());
        }
        let first = e.lines().next().unwrap_or_default();
        let first = first.strip_prefix("mariadb-dump.exe: ").unwrap_or(first);
        created.errors.push((db.clone(), first.to_string()));
    }

    if created.missing.len() == dbs.len() {
        let _ = fs::remove_dir_all(&partial);
        return Ok(created);
    }
    crate::rename(&partial, &dir(paths).join(&name)).map_err(|e| write_error(paths, e))?;
    created.name = Some(name);
    Ok(created)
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
            let mut databases = list_databases(&folder);
            let size = fs::read_dir(&folder)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".sql"))
                .map(|e| e.metadata().map_or(0, |m| m.len()))
                .sum();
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
    // Without the list, a backup could hold the last copy of a deleted database.
    let Ok(live) = databases(paths) else {
        return;
    };
    let names = names(paths);
    let today = chrono::Local::now().date_naive();
    let contents = |name: &str| list_databases(&dir(paths).join(name));
    for name in to_prune(&names, contents, &live, today) {
        let _ = fs::remove_dir_all(dir(paths).join(name));
    }
}

/// `names` is newest first. The newest backup that has a database which no longer exists
/// is that database's only copy, so it stays.
fn to_prune(
    names: &[String],
    contents: impl Fn(&str) -> Vec<String>,
    live: &[String],
    today: chrono::NaiveDate,
) -> Vec<String> {
    let mut days = std::collections::HashSet::new();
    let mut gone = std::collections::HashSet::new();
    let mut drop = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let mut keep = i < KEEP;
        if let Some(day) = taken(name).map(|t| t.date()) {
            keep |= (today - day).num_days() < DAYS && days.insert(day);
        }
        for db in contents(name) {
            let db = db.to_lowercase();
            if !live.iter().any(|l| l.to_lowercase() == db) {
                keep |= gone.insert(db);
            }
        }
        if !keep {
            drop.push(name.clone());
        }
    }
    drop
}

fn list_databases(folder: &Path) -> Vec<String> {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| db_name(&e.file_name().to_string_lossy()))
        .collect()
}

fn file(paths: &Paths, backup: &str, db: &str) -> Result<PathBuf, String> {
    let path = dir(paths).join(backup).join(file_name(db));
    // The backup name comes from the UI, so it mustn't point outside the backups folder.
    // file_name() already encodes slashes in the database name.
    if !is_backup_name(backup) || !path.is_file() {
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
    cmd.arg(format!("--database={db}"))
        .stdin(File::open(&sql).map_err(crate::io_text)?);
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

/// Moves the datadir aside and starts MariaDB on a new one. If it won't start, the datadir
/// goes back. Otherwise the next start would quietly set up an empty server in its place.
pub fn start_on_new_data(
    paths: &Paths,
    services: &mut Services,
    settings: &Settings,
) -> Result<PathBuf, String> {
    let aside = set_aside_data(paths, "broken")?;
    if let Err(e) = services.start(Service::Mariadb, paths, settings) {
        services.stop(Service::Mariadb, paths);
        let data = paths.data();
        let _ = fs::remove_dir_all(&data);
        return Err(match crate::rename(&aside, &data) {
            Ok(()) => format!("{}\nThe data was left as it was.", e.message),
            Err(_) => format!("{}\nThe old data is in {}.", e.message, aside.display()),
        });
    }
    Ok(aside)
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn prune_keeps_recent_days_and_last_copies() {
        let day = |d: u32| chrono::NaiveDate::from_ymd_opt(2026, 12, d).unwrap();
        // Twelve backups on the 30th from imports and restores, one a day before that.
        let mut names: Vec<String> = (0..12)
            .map(|h| format!("2026-12-30_{:02}-00-00", 20 - h))
            .collect();
        names.extend((1..=29).rev().map(|d| format!("2026-12-{d:02}_10-00-00")));
        let contents = |name: &str| -> Vec<String> {
            if name == "2026-12-05_10-00-00" || name == "2026-12-04_10-00-00" {
                vec!["shop".into(), "Old".into()]
            } else {
                vec!["shop".into()]
            }
        };
        let live = vec!["shop".to_string()];

        let dropped = to_prune(&names, contents, &live, day(30));

        let kept: Vec<&String> = names.iter().filter(|n| !dropped.contains(n)).collect();
        assert_eq!(kept.len(), KEEP + 13 + 1, "{kept:?}");
        assert_eq!(kept[KEEP], "2026-12-29_10-00-00");
        assert!(kept.contains(&&"2026-12-17_10-00-00".to_string()));
        assert!(dropped.contains(&"2026-12-16_10-00-00".to_string()));
        assert!(
            kept.contains(&&"2026-12-05_10-00-00".to_string()),
            "last copy of Old"
        );
        assert!(dropped.contains(&"2026-12-04_10-00-00".to_string()));
    }

    #[test]
    fn prune_without_mariadb_keeps_everything() {
        let paths = temp_paths("zenlocal-prune-test");
        for day in 1..=13 {
            fs::create_dir_all(dir(&paths).join(format!("2026-12-{day:02}_10-00-00"))).unwrap();
        }
        prune(&paths);
        assert_eq!(names(&paths).len(), 13);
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
    fn any_database_name_makes_a_file_name() {
        for db in [
            "shop",
            "a:b",
            "con",
            "Nul.x",
            "x@y",
            "müşteri",
            "a/b\\c",
            "-dash",
            "q?*\"|<>",
        ] {
            let file = file_name(db);
            assert!(
                !file.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*']),
                "{file}"
            );
            assert_eq!(db_name(&file).as_deref(), Some(db), "{file}");
        }
        assert_eq!(file_name("con"), "@0063on.sql");
        assert_eq!(file_name("shop"), "shop.sql");
        assert_eq!(db_name("shop.sql").as_deref(), Some("shop"));
        assert_eq!(db_name("a@zz.sql").as_deref(), Some("a@zz"));
        assert_eq!(db_name("notes.txt"), None);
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
    fn recovery_puts_the_data_back_when_mariadb_wont_start() {
        let paths = temp_paths("zenlocal-recover-test");
        let settings = Settings {
            db_port: 3320,
            ..Default::default()
        };
        let mut services = Services::default();
        services.start(Service::Mariadb, &paths, &settings).unwrap();
        sql(&paths, "CREATE DATABASE shop");
        services.stop(Service::Mariadb, &paths);
        // mariadbd refuses to run with a setting it doesn't know, after the new datadir is
        // already set up.
        let bad = paths.conf().join("my.d").join("bad.cnf");
        fs::write(&bad, "[mysqld]\nno_such_setting = 1\n").unwrap();

        let result = start_on_new_data(&paths, &mut services, &settings);

        let running = services.is_running(Service::Mariadb);
        services.stop_all(&paths);
        let err = result.unwrap_err();
        assert!(!running);
        assert!(
            paths.data().join("shop").is_dir(),
            "the data didn't come back: {err}"
        );
        assert!(err.contains("left as it was"), "{err}");
        let left: Vec<String> = fs::read_dir(paths.data().parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!left.iter().any(|n| n.contains("-broken-")), "{left:?}");

        fs::remove_file(&bad).unwrap();
        services.start(Service::Mariadb, &paths, &settings).unwrap();
        let shop = std::panic::catch_unwind(|| sql(&paths, "SHOW DATABASES LIKE 'shop'"));
        services.stop_all(&paths);
        assert_eq!(shop.unwrap(), "shop");
        let _ = fs::remove_dir_all(&paths.root);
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
            assert_eq!(create(&paths).unwrap().name, None, "nothing to back up yet");
            sql(&paths, "CREATE DATABASE c CHARACTER SET utf8mb4");
            assert_eq!(
                sql(&paths, "SELECT DEFAULT_COLLATION_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = 'c'"),
                "utf8mb4_unicode_ci"
            );
            sql(&paths, "DROP DATABASE c");

            sql(&paths, "CREATE DATABASE shop; CREATE TABLE shop.items (name VARCHAR(20)); INSERT INTO shop.items VALUES ('çay')");
            sql(
                &paths,
                "CREATE DATABASE `my-blog`; CREATE TABLE `my-blog`.posts (id INT)",
            );
            // The name has to reach the server as UTF-8, not in the ANSI code page.
            sql(&paths, "CREATE DATABASE müşteri; CREATE TABLE müşteri.ürünler (ad VARCHAR(20)); INSERT INTO müşteri.ürünler VALUES ('çay')");
            let hex: String = "müşteri".bytes().map(|b| format!("{b:02X}")).collect();
            assert_eq!(sql(&paths, "SELECT HEX(SCHEMA_NAME) FROM information_schema.SCHEMATA WHERE SCHEMA_NAME LIKE 'm%teri'"), hex);
            // A view left behind by a dropped table, and names Windows won't take as files.
            sql(&paths, "CREATE TABLE shop.gone (id INT); CREATE VIEW shop.old AS SELECT id FROM shop.gone; DROP TABLE shop.gone");
            sql(&paths, "CREATE DATABASE `a:b`; CREATE TABLE `a:b`.t (id INT); INSERT INTO `a:b`.t VALUES (7)");
            sql(&paths, "CREATE DATABASE `-dash`; CREATE TABLE `-dash`.t (id INT); INSERT INTO `-dash`.t VALUES (8)");
            let created = create(&paths).unwrap();
            assert!(created.missing.is_empty(), "{created:?}");
            assert_eq!(created.errors.len(), 1, "{created:?}");
            assert!(created.errors[0].0 == "shop" && created.errors[0].1.contains("(1356)"));
            assert!(created.problem().unwrap().contains("skipped"));
            let name = created.require(|_| true).unwrap().unwrap();
            let list = list(&paths);
            assert_eq!(
                list[0].databases,
                ["-dash", "a:b", "my-blog", "müşteri", "shop"]
            );
            for (db, value) in [("a:b", "7"), ("-dash", "8")] {
                sql(&paths, &format!("DROP DATABASE `{db}`"));
                restore(&paths, &name, db).unwrap();
                assert_eq!(sql(&paths, &format!("SELECT id FROM `{db}`.t")), value);
            }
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

            for day in 1..=12 {
                let old = dir(&paths).join(format!("2026-01-{day:02}_10-00-00"));
                fs::create_dir_all(&old).unwrap();
                fs::write(old.join("shop.sql"), "").unwrap();
                if day <= 3 {
                    fs::write(old.join("gone.sql"), "").unwrap();
                }
            }
            prune(&paths);
            let left = names(&paths);
            assert_eq!(left.len(), KEEP + 1, "{left:?}");
            assert_eq!(left[KEEP], "2026-01-03_10-00-00", "the last copy of gone");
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
        let name = create(&paths).unwrap().name.unwrap();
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
