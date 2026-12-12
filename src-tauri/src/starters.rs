//! New-project starters. Each one downloads the app, creates its database and fills in
//! the config. WordPress and MyBB then finish in their own web installer; Laravel is
//! migrated here and ready to use.

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rand::distr::{Alphanumeric, SampleString};
use serde::Deserialize;
use sha1::Sha1;
use sha2::Sha256;

use crate::backup;
use crate::config::Paths;
use crate::versions;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum App {
    Wordpress,
    Laravel,
    Mybb,
}

pub struct Site {
    pub url: String,
    pub db_port: u16,
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct Download {
    version: String,
    url: String,
    hash: Hash,
}

enum Hash {
    Sha1(String),
    Sha256(String),
}

/// Returns the path of the app's web installer relative to the project URL, or an
/// empty string for Laravel, which doesn't have one.
pub async fn install(
    paths: &Paths,
    app: App,
    dir: &Path,
    site: &Site,
    progress: impl Fn(u64, Option<u64>),
) -> Result<String, String> {
    if let App::Laravel = app {
        return laravel(paths, dir, site, progress);
    }
    let zip = download(paths, app, progress).await?;
    let inner = match app {
        App::Mybb => "Upload",
        _ => "wordpress",
    };
    unpack(&zip, dir, inner)?;

    let project = dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let db = match create_database(paths, &project) {
        Ok(db) => db,
        Err(e) => {
            let _ = fs::remove_dir_all(dir);
            return Err(e);
        }
    };
    let result = match app {
        App::Wordpress => write_wp_config(dir, &db).map(|()| "wp-admin/install.php".to_string()),
        App::Laravel => unreachable!("Laravel comes from Composer"),
        // The installer takes its fields from the query string, so this opens it on the
        // database step already filled in. The port is left out because
        // mysqli.default_port in php.ini follows MariaDB port changes.
        App::Mybb => Ok(format!(
            "install/index.php?action=database_info&dbengine=mysqli\
             &config[mysqli][dbhost]=127.0.0.1&config[mysqli][dbuser]=root\
             &config[mysqli][dbname]={db}&config[mysqli][encoding]=utf8mb4"
        )),
    };
    if result.is_err() {
        undo(paths, dir, &db);
    }
    result
}

fn undo(paths: &Paths, dir: &Path, db: &str) {
    let _ = fs::remove_dir_all(dir);
    let mut cmd = backup::client(paths, "mariadb.exe");
    cmd.args(["-e", &format!("DROP DATABASE `{db}`")]);
    let _ = backup::run(cmd);
}

/// Creates the project with `composer create-project`, which picks the newest Laravel
/// the active PHP supports, then switches it from SQLite to MariaDB and migrates.
fn laravel(
    paths: &Paths,
    dir: &Path,
    site: &Site,
    progress: impl Fn(u64, Option<u64>),
) -> Result<String, String> {
    let www = dir.parent().ok_or("No projects folder.")?;
    let composer_phar = paths.stack.join("composer").join("composer.phar");
    let mut create = php(paths, www);
    create
        .arg(&composer_phar)
        .args(["create-project", "laravel/laravel"])
        .arg(dir)
        .args([
            "--no-install",
            "--no-scripts",
            "--no-interaction",
            "--no-ansi",
        ]);
    let mut install = php(paths, dir);
    install.arg(&composer_phar).args([
        "install",
        "--no-autoloader",
        "--no-scripts",
        "--prefer-dist",
        "--no-interaction",
        "--no-ansi",
    ]);
    let result = composer(create, |_, _| {})
        .and_then(|()| composer(install, progress))
        .and_then(|()| plain_autoloader(paths, dir, &composer_phar));
    if let Err(e) = result {
        let _ = fs::remove_dir_all(dir);
        return Err(e);
    }

    let project = dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let db = match create_database(paths, &project) {
        Ok(db) => db,
        Err(e) => {
            let _ = fs::remove_dir_all(dir);
            return Err(e);
        }
    };
    let result = (|| {
        let example = fs::read_to_string(dir.join(".env.example")).map_err(crate::io_text)?;
        fs::write(dir.join(".env"), laravel_env(&example, site, &db)).map_err(crate::io_text)?;
        fs::write(dir.join(".htaccess"), LARAVEL_HTACCESS).map_err(crate::io_text)?;
        artisan(paths, dir, &["key:generate"])?;
        artisan(paths, dir, &["migrate", "--force"])
    })();
    if let Err(e) = result {
        undo(paths, dir, &db);
        return Err(e);
    }
    Ok(String::new())
}

const LARAVEL_HTACCESS: &str = "\
# ZenLocal: Laravel answers from its public folder. Everything else here,
# .env included, stays out of reach.
<IfModule mod_rewrite.c>
    RewriteEngine On
    RewriteRule ^(.*)$ public/$1 [L]
</IfModule>
";

/// Runs `dump-autoload` with `optimize-autoloader` taken out. The optimized classmap
/// opens all ~7000 freshly unpacked files and Defender scans every one of them, which
/// was about 2 of the 3 install minutes. The setting is removed from a temporary copy
/// of composer.json passed in through COMPOSER, so the project's own file is untouched.
fn plain_autoloader(paths: &Paths, dir: &Path, composer_phar: &Path) -> Result<(), String> {
    let json = fs::read_to_string(dir.join("composer.json")).map_err(crate::io_text)?;
    let mut json: serde_json::Value = serde_json::from_str(&json).map_err(|e| e.to_string())?;
    if let Some(config) = json["config"].as_object_mut() {
        config.remove("optimize-autoloader");
    }
    let copy = dir.join(".zenlocal-composer.json");
    fs::write(&copy, json.to_string()).map_err(crate::io_text)?;
    let mut cmd = php(paths, dir);
    cmd.arg(composer_phar)
        .args(["dump-autoload", "--no-scripts", "--no-ansi"])
        .env("COMPOSER", &copy);
    let result = composer(cmd, |_, _| {});
    let _ = fs::remove_file(&copy);
    result
}

/// Turns .env.example into a .env for MariaDB. Laravel 11 and later ship the DB_ lines
/// commented out; Laravel 10 has them with other values.
fn laravel_env(example: &str, site: &Site, db: &str) -> String {
    let url = site.url.trim_end_matches('/');
    let port = site.db_port.to_string();
    let values = [
        ("APP_URL", url),
        ("DB_CONNECTION", "mysql"),
        ("DB_HOST", "127.0.0.1"),
        ("DB_PORT", &port),
        ("DB_DATABASE", db),
        ("DB_USERNAME", "root"),
        ("DB_PASSWORD", ""),
    ];
    let mut env: Vec<String> = example.lines().map(String::from).collect();
    for (key, value) in values {
        let line = format!("{key}={value}");
        let found = env.iter_mut().find(|l| {
            let l = l.trim_start_matches('#').trim_start();
            l.split('=').next() == Some(key)
        });
        match found {
            Some(l) => *l = line,
            None => env.push(line),
        }
    }
    env.join("\n") + "\n"
}

/// Builds a command for the active php.exe with the same PHPRC, scan dir and
/// OPENSSL_CONF that ZenLocal's terminals use.
fn php(paths: &Paths, dir: &Path) -> Command {
    let mut cmd = Command::new(paths.php().join("php.exe"));
    cmd.env("PHPRC", paths.conf())
        .env("PHP_INI_SCAN_DIR", paths.conf().join("php.d"))
        .env("OPENSSL_CONF", paths.openssl_conf())
        .current_dir(dir)
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn artisan(paths: &Paths, dir: &Path, args: &[&str]) -> Result<(), String> {
    let mut cmd = php(paths, dir);
    cmd.arg("artisan")
        .args(args)
        .args(["--no-interaction", "--no-ansi"]);
    let out = cmd.output().map_err(crate::io_text)?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    Err(format!(
        "Laravel's {} didn't work: {}",
        args[0],
        last_lines(&text)
    ))
}

fn composer(mut cmd: Command, progress: impl Fn(u64, Option<u64>)) -> Result<(), String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(crate::io_text)?;
    // Composer logs to stderr. Drain stdout on a thread so a full pipe can't block it.
    let stdout = child
        .stdout
        .take()
        .map(|out| std::thread::spawn(move || std::io::read_to_string(out).unwrap_or_default()));
    let mut log = String::new();
    let (mut done, mut total) = (0, None);
    for line in BufReader::new(child.stderr.take().unwrap())
        .lines()
        .map_while(Result::ok)
    {
        let line = line.trim();
        // Package operations: 110 installs, 0 updates, 0 removals
        if let Some(rest) = line.strip_prefix("Package operations: ") {
            total = rest.split(' ').next().and_then(|n| n.parse().ok());
        } else if line.starts_with("- Installing ") && total.is_some() {
            done += 1;
            progress(done, total);
        }
        log.push_str(line);
        log.push('\n');
    }
    let status = child.wait().map_err(crate::io_text)?;
    if let Some(out) = stdout.and_then(|t| t.join().ok()) {
        log.push_str(&out);
    }
    if status.success() {
        return Ok(());
    }
    Err(composer_error(&log))
}

fn composer_error(log: &str) -> String {
    // laravel/framework v12.0.0 requires ext-fileinfo * -> it is missing from your system.
    let missing = log.lines().find_map(|l| {
        let ext = l.split("requires ext-").nth(1)?;
        l.contains("missing")
            .then(|| ext.split(' ').next().unwrap_or_default().to_string())
    });
    if let Some(ext) = missing {
        return format!(
            "Laravel needs PHP's {ext} extension. Turn it on in PHP settings and try again."
        );
    }
    if log.contains("Could not resolve host") || log.contains("curl error 6") {
        return "Couldn't reach packagist.org. Laravel comes from there, check the internet connection.".into();
    }
    format!("Composer couldn't install Laravel: {}", last_lines(log))
}

// Tools usually print the actual error in the last few lines.
fn last_lines(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines[lines.len().saturating_sub(3)..].join(" ")
}

async fn latest(app: App) -> Result<Download, String> {
    let client = versions::client()?;
    match app {
        App::Wordpress => {
            let json =
                versions::get_json(&client, "https://api.wordpress.org/core/version-check/1.7/")
                    .await?;
            let offer = &json["offers"][0];
            let (Some(version), Some(url)) =
                (offer["current"].as_str(), offer["download"].as_str())
            else {
                return Err("wordpress.org sent something we didn't expect.".into());
            };
            let sha1 = get_text(&client, &format!("{url}.sha1")).await?;
            Ok(Download {
                version: version.into(),
                url: url.into(),
                hash: Hash::Sha1(sha1),
            })
        }
        App::Laravel => Err("Laravel comes from Composer.".into()),
        App::Mybb => {
            let json = versions::get_json(
                &client,
                "https://api.github.com/repos/mybb/mybb/releases/latest",
            )
            .await?;
            let asset = json["assets"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|a| {
                    a["name"]
                        .as_str()
                        .is_some_and(|n| n.starts_with("mybb_") && n.ends_with(".zip"))
                })
                .ok_or("Couldn't find MyBB's download.")?;
            let (Some(name), Some(url), Some(digest)) = (
                asset["name"].as_str(),
                asset["browser_download_url"].as_str(),
                asset["digest"]
                    .as_str()
                    .and_then(|d| d.strip_prefix("sha256:")),
            ) else {
                return Err("Couldn't find MyBB's download.".into());
            };
            Ok(Download {
                version: name
                    .trim_start_matches("mybb_")
                    .trim_end_matches(".zip")
                    .into(),
                url: url.into(),
                hash: Hash::Sha256(digest.into()),
            })
        }
    }
}

// Only the first token is returned, since checksum files look like "<hash>  <file name>".
async fn get_text(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let text = client
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    Ok(text
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string())
}

/// Returns the latest release zip from `<root>\cache`, downloading it first if needed.
/// A new download removes the older cached versions.
async fn download(
    paths: &Paths,
    app: App,
    progress: impl Fn(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let name = match app {
        App::Wordpress => "wordpress",
        App::Laravel => "laravel",
        App::Mybb => "mybb",
    };
    let latest = latest(app)
        .await
        .map_err(|e| format!("Couldn't get {name}: {e}"))?;
    let cache = paths.root.join("cache");
    fs::create_dir_all(&cache).map_err(crate::io_text)?;
    let zip = cache.join(format!("{name}-{}.zip", latest.version));
    if zip.exists() {
        return Ok(zip);
    }

    let part = zip.with_extension("part");
    let result = match &latest.hash {
        Hash::Sha1(h) => versions::fetch::<Sha1>(&latest.url, &part, h, progress).await,
        Hash::Sha256(h) => versions::fetch::<Sha256>(&latest.url, &part, h, progress).await,
    };
    if let Err(e) = result {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    let prefix = format!("{name}-");
    for entry in fs::read_dir(&cache).into_iter().flatten().flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        if file.starts_with(&prefix) && file.ends_with(".zip") {
            let _ = fs::remove_file(entry.path());
        }
    }
    crate::rename(&part, &zip).map_err(crate::io_text)?;
    Ok(zip)
}

/// Extracts next to `dir` so that moving `inner` into place is a rename on the same
/// volume.
fn unpack(zip: &Path, dir: &Path, inner: &str) -> Result<(), String> {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.with_file_name(format!(".{name}-unpack"));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(crate::io_text)?;
    let result = versions::extract(zip, &tmp)
        .and_then(|()| crate::rename(&tmp.join(inner), dir).map_err(crate::io_text));
    let _ = fs::remove_dir_all(&tmp);
    result
}

fn database_name(project: &str, taken: &[String]) -> String {
    let base: String = project
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(56)
        .collect();
    let mut name = base.clone();
    let mut n = 2;
    while taken.contains(&name) {
        name = format!("{base}_{n}");
        n += 1;
    }
    name
}

fn create_database(paths: &Paths, project: &str) -> Result<String, String> {
    let mut cmd = backup::client(paths, "mariadb.exe");
    cmd.args(["-N", "-B", "-e", "SHOW DATABASES"]);
    let taken: Vec<String> = backup::run(cmd)
        .map_err(|e| format!("Couldn't reach MariaDB: {e}"))?
        .lines()
        .map(|l| l.trim().to_lowercase())
        .collect();
    let db = database_name(project, &taken);
    let mut cmd = backup::client(paths, "mariadb.exe");
    cmd.args([
        "-e",
        &format!("CREATE DATABASE `{db}` CHARACTER SET utf8mb4"),
    ]);
    backup::run(cmd).map_err(|e| format!("Couldn't create the database: {e}"))?;
    Ok(db)
}

fn write_wp_config(dir: &Path, db: &str) -> Result<(), String> {
    let sample = fs::read_to_string(dir.join("wp-config-sample.php")).map_err(crate::io_text)?;
    let mut config = sample
        .replace("'database_name_here'", &format!("'{db}'"))
        .replace("'username_here'", "'root'")
        .replace("'password_here'", "''")
        // Leave the port out; mysqli.default_port in php.ini follows MariaDB port changes.
        .replace("define( 'DB_HOST', 'localhost' );", "define( 'DB_HOST', '127.0.0.1' );")
        // FS_METHOD 'direct' stops WordPress asking for FTP details when installing
        // plugins and themes. WP_HOME and WP_SITEURL come from the request so the site
        // works on .localhost and .test, over http and https.
        .replace(
            "/* That's all, stop editing!",
            "define( 'FS_METHOD', 'direct' );\n\n\
             if ( isset( $_SERVER['HTTP_HOST'] ) ) {\n\
             \t$zenlocal_url = ( ( $_SERVER['HTTPS'] ?? 'off' ) !== 'off' ? 'https://' : 'http://' ) . $_SERVER['HTTP_HOST'];\n\
             \tdefine( 'WP_HOME', $zenlocal_url );\n\
             \tdefine( 'WP_SITEURL', $zenlocal_url );\n\
             }\n\n/* That's all, stop editing!",
        );
    while config.contains("put your unique phrase here") {
        let key = Alphanumeric.sample_string(&mut rand::rng(), 64);
        config = config.replacen("put your unique phrase here", &key, 1);
    }
    fs::write(dir.join("wp-config.php"), config).map_err(crate::io_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_names_are_safe_and_free() {
        assert_eq!(database_name("My-Blog.v2", &[]), "my_blog_v2");
        let taken = vec!["shop".to_string(), "shop_2".to_string()];
        assert_eq!(database_name("shop", &taken), "shop_3");
    }

    #[test]
    fn wp_config_has_database_and_fresh_keys() {
        let dir = std::env::temp_dir().join("zenlocal-wp-config-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("wp-config-sample.php"),
            "define( 'DB_NAME', 'database_name_here' );\ndefine( 'DB_USER', 'username_here' );\n\
             define( 'DB_PASSWORD', 'password_here' );\ndefine( 'DB_HOST', 'localhost' );\n\
             define( 'AUTH_KEY', 'put your unique phrase here' );\n\
             define( 'NONCE_KEY', 'put your unique phrase here' );\n\
             /* That's all, stop editing! Happy publishing. */\n",
        )
        .unwrap();
        write_wp_config(&dir, "blog").unwrap();
        let config = fs::read_to_string(dir.join("wp-config.php")).unwrap();
        assert!(config.contains("'DB_NAME', 'blog'"));
        assert!(config.contains("'DB_PASSWORD', ''"));
        assert!(config.contains("'DB_HOST', '127.0.0.1'"));
        assert!(config.contains("FS_METHOD"));
        assert!(!config.contains("unique phrase"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn laravel_env_points_at_mariadb() {
        let site = Site {
            url: "http://shop.test/".into(),
            db_port: 3307,
        };
        // Laravel 12's example uses SQLite and has the DB_ lines commented out.
        let new = "APP_URL=http://localhost\nDB_CONNECTION=sqlite\n# DB_HOST=127.0.0.1\n# DB_PORT=3306\n\
                   # DB_DATABASE=laravel\n# DB_USERNAME=root\n# DB_PASSWORD=\nSESSION_DRIVER=database\n";
        // Laravel 10's uses MySQL, with values of its own.
        let old =
            "APP_URL=http://localhost\nDB_CONNECTION=mysql\nDB_HOST=127.0.0.1\nDB_PORT=3306\n\
                   DB_DATABASE=laravel\nDB_USERNAME=root\nDB_PASSWORD=\n";
        for example in [new, old] {
            let env = laravel_env(example, &site, "shop");
            for line in [
                "APP_URL=http://shop.test",
                "DB_CONNECTION=mysql",
                "DB_PORT=3307",
                "DB_DATABASE=shop",
                "DB_PASSWORD=",
            ] {
                assert_eq!(
                    env.lines().filter(|l| *l == line).count(),
                    1,
                    "{line} in\n{env}"
                );
            }
            assert!(!env.contains("sqlite") && !env.contains('#'), "{env}");
        }
        assert!(laravel_env(new, &site, "shop").contains("SESSION_DRIVER=database"));
    }

    #[test]
    fn composer_errors_say_what_to_do() {
        let log = "Your requirements could not be resolved to an installable set of packages.\n\
                   - laravel/framework v12.0.0 requires ext-fileinfo * -> it is missing from your system.";
        assert!(composer_error(log).contains("fileinfo extension"));
        assert!(composer_error("curl error 6 while downloading").contains("packagist.org"));
        assert!(composer_error("a\nb\nc\nd").ends_with("b c d"));
    }

    #[test]
    #[ignore = "needs the stack from `npm run fetch-stack` and network access for Composer"]
    fn laravel_installs_and_opens_from_public() {
        use crate::config::Settings;
        use crate::service::{Service, Services};

        let root = std::env::temp_dir().join("zenlocal-laravel-test");
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack"),
            root.clone(),
        );
        let settings = Settings {
            db_port: 3318,
            http_port: 8188,
            ..Default::default()
        };
        crate::config::prepare(&paths, &settings, true).unwrap();
        let mut services = Services::default();
        services.start(Service::Mariadb, &paths, &settings).unwrap();

        let dir = root.join("www").join("my-app");
        let site = Site {
            url: "http://my-app.test/".into(),
            db_port: 3318,
        };
        let steps = std::cell::Cell::new(0);
        let result = tauri::async_runtime::block_on(install(
            &paths,
            App::Laravel,
            &dir,
            &site,
            |_, total| {
                assert!(total.is_some());
                steps.set(steps.get() + 1);
            },
        ));
        let tables = {
            let mut cmd = backup::client(&paths, "mariadb.exe");
            cmd.args(["-N", "-e", "SHOW TABLES FROM my_app"]);
            backup::run(cmd)
        };
        // The welcome page keeps its session in the database, so a 200 also shows that
        // PHP under Apache reached MariaDB.
        let apache = services
            .start(Service::Apache, &paths, &settings)
            .map_err(|e| e.message);
        let get = |path: &str| {
            apache.clone()?;
            let client = versions::client().unwrap();
            tauri::async_runtime::block_on(async {
                let r = client
                    .get(format!("http://127.0.0.1:8188{path}"))
                    .header("Host", "my-app.localhost")
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                let status = r.status().as_u16();
                Ok::<_, String>((status, r.text().await.unwrap_or_default()))
            })
        };
        let home = get("/");
        let env_file = get("/.env");
        let sessions = {
            let mut cmd = backup::client(&paths, "mariadb.exe");
            cmd.args(["-N", "-e", "SELECT COUNT(*) FROM my_app.sessions"]);
            backup::run(cmd)
        };
        services.stop(Service::Apache, &paths);
        services.stop(Service::Mariadb, &paths);

        assert_eq!(result, Ok(String::new()));
        assert!(steps.get() > 20, "only {} packages counted", steps.get());
        let env = fs::read_to_string(dir.join(".env")).unwrap();
        assert!(
            env.contains("DB_DATABASE=my_app") && env.contains("APP_KEY=base64:"),
            "{env}"
        );
        assert!(fs::read_to_string(dir.join(".htaccess"))
            .unwrap()
            .contains("public/$1"));
        let tables = tables.unwrap();
        assert!(
            tables.contains("users") && tables.contains("migrations"),
            "{tables}"
        );
        let (status, page) = home.unwrap();
        assert!(
            status == 200 && page.contains("Laravel"),
            "{status}: {}",
            &page[..page.len().min(400)]
        );
        let (status, page) = env_file.unwrap();
        assert!(
            status == 404 && !page.contains("APP_KEY"),
            "/.env gave {status}"
        );
        assert_ne!(sessions.unwrap().trim(), "0");
        let _ = fs::remove_dir_all(&root);
    }

    // Needs the internet.
    #[test]
    fn every_app_has_a_download() {
        for app in [App::Wordpress, App::Mybb] {
            let d = tauri::async_runtime::block_on(latest(app)).unwrap();
            let hash = match d.hash {
                Hash::Sha1(h) => h.len() == 40,
                Hash::Sha256(h) => h.len() == 64,
            };
            assert!(
                hash && d.url.starts_with("https://") && versions::valid(&d.version),
                "{}",
                d.url
            );
        }
    }
}
