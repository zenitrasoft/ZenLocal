use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::net::TcpListener;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock, RwLock};

use serde::{Deserialize, Serialize};

const HTTPD_CONF: &str = include_str!("../templates/httpd.conf");
const PHP_INI: &str = include_str!("../templates/php.ini");
const MY_INI: &str = include_str!("../templates/my.ini");
const SSL_CONF: &str = include_str!("../templates/ssl.conf");
const SSL_VHOSTS: &str = include_str!("../templates/ssl_vhosts.conf");

/// `stack` holds the bundled binaries and is read-only. Everything the user creates
/// (sites, databases, logs) lives under `root`.
#[derive(Clone)]
pub struct Paths {
    pub stack: PathBuf,
    pub root: PathBuf,
    selected: Arc<RwLock<Selected>>,
}

#[derive(Clone, Default)]
pub struct Selected {
    pub php: Option<String>,
    pub mariadb: Option<String>,
}

impl Paths {
    pub fn new(stack: PathBuf, root: PathBuf) -> Self {
        Paths {
            stack: strip_unc(stack),
            root,
            selected: Arc::default(),
        }
    }

    pub fn selected(&self) -> Selected {
        self.selected.read().unwrap().clone()
    }
    pub fn select(&self, selected: Selected) {
        *self.selected.write().unwrap() = selected;
    }

    pub fn versions(&self, kind: &str) -> PathBuf {
        self.root.join("versions").join(kind)
    }

    pub fn apache(&self) -> PathBuf {
        self.stack.join("apache")
    }
    pub fn php(&self) -> PathBuf {
        match self.selected().php {
            Some(v) => self.versions("php").join(v),
            None => self.stack.join("php"),
        }
    }
    pub fn mariadb(&self) -> PathBuf {
        match self.selected().mariadb {
            Some(v) => self.versions("mariadb").join(v),
            None => self.stack.join("mariadb"),
        }
    }
    pub fn default_www(&self) -> PathBuf {
        self.root.join("www")
    }
    pub fn conf(&self) -> PathBuf {
        self.root.join("conf")
    }
    /// Each MariaDB version has its own data dir. On a version switch the databases are
    /// carried over by a backup and restore.
    pub fn data(&self) -> PathBuf {
        let name = match self.selected().mariadb {
            Some(v) => format!("mariadb-{v}"),
            None => "mariadb".to_string(),
        };
        self.root.join("data").join(name)
    }
    pub fn openssl_conf(&self) -> PathBuf {
        self.conf().join("openssl.cnf")
    }
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }
    pub fn tmp(&self) -> PathBuf {
        self.root.join("tmp")
    }
}

// resource_dir() may return a \\?\ verbatim path, which Apache can't parse.
fn strip_unc(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(s) => PathBuf::from(s),
        None => p,
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub http_port: u16,
    pub db_port: u16,
    pub start_servers: bool,
    pub www: Option<PathBuf>,
    pub test_domains: bool,
    pub https: bool,
    pub https_port: u16,
    pub php_in_path: bool,
    /// Puts node and npm on the user PATH (see node.rs).
    pub node: bool,
    pub shared: BTreeMap<String, u16>,
    /// Every port a project has ever been shared on. These are never given to another
    /// project, because clients cache redirects (WordPress's, for example) per origin.
    pub lan_ports: BTreeMap<String, u16>,
    pub php: PhpSettings,
    /// None means the bundled version, here and in `mariadb_version`.
    pub php_version: Option<String>,
    pub mariadb_version: Option<String>,
}

/// A limit of 0 means no limit.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PhpSettings {
    pub upload_mb: u32,
    pub memory_mb: u32,
    pub max_seconds: u32,
    pub show_errors: bool,
    pub extensions: Vec<String>,
    pub xdebug: bool,
}

impl Default for PhpSettings {
    fn default() -> Self {
        PhpSettings {
            upload_mb: 256,
            memory_mb: 512,
            max_seconds: 120,
            show_errors: true,
            extensions: [
                "bz2",
                "curl",
                "exif",
                "fileinfo",
                "gd",
                "gettext",
                "intl",
                "mbstring",
                "mysqli",
                "openssl",
                "pdo_mysql",
                "pdo_sqlite",
                "sodium",
                "sqlite3",
                "zip",
            ]
            .map(String::from)
            .to_vec(),
            xdebug: false,
        }
    }
}

// The test modules are never offered, and neither are database drivers whose client
// libraries aren't bundled, opcache (it's a zend_extension), snmp (it creates C:\usr\snmp
// when loaded), enchant (no dictionaries) or phpdbg_webhelper (7.4/8.0, phpdbg only).
const HIDDEN_EXTENSIONS: [&str; 12] = [
    "dl_test",
    "zend_test",
    "pdo_firebird",
    "interbase",
    "oci8_12c",
    "oci8_19",
    "pdo_oci",
    "sybase_ct",
    "opcache",
    "snmp",
    "enchant",
    "phpdbg_webhelper",
];

// gd was named gd2 up to PHP 7.4.
pub fn same_extension(a: &str, b: &str) -> bool {
    a == b || matches!((a, b), ("gd", "gd2") | ("gd2", "gd"))
}

/// The selected extensions the active PHP actually has, named the way that PHP names them.
pub fn extensions_in_use(paths: &Paths, settings: &Settings) -> Vec<String> {
    php_extensions(paths)
        .into_iter()
        .filter(|have| {
            settings
                .php
                .extensions
                .iter()
                .any(|e| same_extension(e, have))
        })
        .collect()
}

pub fn php_extensions(paths: &Paths) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(paths.php().join("ext"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().to_string_lossy().to_lowercase();
            let name = file.strip_prefix("php_")?.strip_suffix(".dll")?.to_string();
            (!HIDDEN_EXTENSIONS.contains(&name.as_str())).then_some(name)
        })
        .collect();
    names.sort();
    names
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Runs php.exe once with the rendered ini, so that startup errors show up in the
/// settings window instead of on every page.
pub fn check_php(paths: &Paths, settings: &Settings) -> Result<(), String> {
    fs::create_dir_all(paths.tmp()).map_err(crate::io_text)?;
    let ini = paths
        .tmp()
        .join(format!("php-check-{:08x}.ini", rand::random::<u32>()));
    fs::write(&ini, render(PHP_INI, &vars(paths, settings))).map_err(crate::io_text)?;
    let out = Command::new(paths.php().join("php.exe"))
        .arg("-c")
        .arg(&ini)
        .args(["-d", "display_startup_errors=1", "-d", "log_errors=0"])
        // Otherwise Xdebug would connect to a listening IDE.
        .args(["-d", "xdebug.mode=off"])
        .args(["-r", ""])
        // Leave the user's php.d overrides out of the check.
        .env("PHP_INI_SCAN_DIR", "")
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let _ = fs::remove_file(&ini);
    let out = out.map_err(crate::io_text)?;
    if let Some(message) = crate::service::runtime_missing("PHP", out.status.code()) {
        return Err(message);
    }
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty()) else {
        return Ok(());
    };
    // An extension that fails to load shows up as
    // Warning: PHP Startup: Unable to load dynamic library 'name' (tried: ...)
    match line.split('\'').nth(1) {
        Some(name) if line.contains("Unable to load") => {
            Err(format!("PHP couldn't load the {name} extension."))
        }
        _ => Err(format!("PHP didn't accept these settings: {line}")),
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            http_port: 80,
            db_port: 3306,
            start_servers: false,
            www: None,
            test_domains: false,
            https: false,
            https_port: 443,
            php_in_path: false,
            node: false,
            shared: BTreeMap::new(),
            lan_ports: BTreeMap::new(),
            php: PhpSettings::default(),
            php_version: None,
            mariadb_version: None,
        }
    }
}

impl Settings {
    pub fn www(&self, paths: &Paths) -> PathBuf {
        self.www.clone().unwrap_or_else(|| paths.default_www())
    }

    fn file(paths: &Paths) -> PathBuf {
        paths.root.join("zenlocal.json")
    }

    /// Falls back to the defaults, with a message for the user, when the file is there but
    /// can't be used. Without one, a reset MariaDB version would look like a version nobody
    /// uses, and removing it would take the real data.
    pub fn load(paths: &Paths) -> (Settings, Option<String>) {
        let file = Self::file(paths);
        let error = match fs::read_to_string(&file) {
            Err(e) if e.kind() == ErrorKind::NotFound => return (Settings::default(), None),
            Err(e) => crate::io_text(e),
            Ok(text) => match serde_json::from_str(&text) {
                Ok(settings) => return (settings, None),
                Err(e) => e.to_string(),
            },
        };
        let bak = file.with_extension("json.bak");
        let mut message = format!(
            "ZenLocal couldn't read its settings in {}: {error}\n\nIt started with the default \
             settings.",
            file.display()
        );
        if fs::copy(&file, &bak).is_ok() {
            message.push_str(&format!(" The old file is saved as {}.", bak.display()));
        }
        (Settings::default(), Some(message))
    }

    pub fn save(&self, paths: &Paths) -> std::io::Result<()> {
        let file = Self::file(paths);
        let tmp = file.with_extension("json.tmp");
        // Flushed before the rename, so a power cut can't leave an empty file behind.
        let mut f = File::create(&tmp)?;
        f.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &file)
    }
}

/// Windows resolves localhost to ::1 first, and a refused loopback connect takes about two
/// seconds to fail. Code that connects to "localhost" would wait that long every time if
/// the servers only listened on 127.0.0.1.
pub fn ipv6_loopback() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| TcpListener::bind(("::1", 0)).is_ok())
}

fn listen(port: u16) -> String {
    let mut lines = format!("Listen 127.0.0.1:{port}");
    if ipv6_loopback() {
        lines.push_str(&format!("\nListen [::1]:{port}"));
    }
    lines
}

/// None is the bundled version, the newest.
fn mariadb_at_least(mariadb: Option<&str>, version: (u32, u32)) -> bool {
    mariadb.map_or(true, |v| {
        let mut n = v.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
        (n.next().unwrap_or(0), n.next().unwrap_or(0)) >= version
    })
}

fn timezone() -> String {
    iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".to_string())
}

pub fn slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// PHP reads php.ini in the ANSI code page rather than UTF-8, so with the stack under
/// C:\Users\Şükrü no extension loads. A non-ASCII install path is reached through a
/// junction at <root>\stack instead.
pub fn ascii_stack(stack: PathBuf, root: &Path) -> PathBuf {
    if stack.to_str().is_some_and(|s| s.is_ascii()) {
        return stack;
    }
    let link = root.join("stack");
    let target = fs::canonicalize(&stack).ok();
    if target.is_some() && fs::canonicalize(&link).ok() == target {
        return link;
    }
    // The junction may still point at a previous install location. A real directory
    // here is left alone; mklink then fails and the original path is used.
    if fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()) {
        let _ = fs::remove_dir(&link);
    }
    let _ = fs::create_dir_all(root);
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&stack)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|s| s.success());
    if made {
        link
    } else {
        stack
    }
}

/// Pass `site_cert = false` while Apache is running. Apache keeps the certificate it
/// loaded at start, and site.names has to keep matching it.
pub fn prepare(paths: &Paths, settings: &Settings, site_cert: bool) -> std::io::Result<()> {
    let www = settings.www(paths);
    // A custom www can be on a drive that isn't available right now, like a USB stick or a
    // network drive before logon. That isn't fatal here; Apache reports it when it starts.
    if settings.www.is_some() {
        let _ = fs::create_dir_all(&www);
    } else {
        fs::create_dir_all(&www)?;
    }
    for dir in [
        paths.conf(),
        paths.conf().join("php.d"),
        paths.conf().join("my.d"),
        paths.root.join("data"),
        paths.logs(),
        paths.tmp().join("phpmyadmin"),
        paths.tmp().join("mysql-files"),
        paths.root.join("vhosts"),
    ] {
        fs::create_dir_all(dir)?;
    }

    fs::write(
        paths.conf().join("shared.php"),
        include_str!("../templates/shared.php"),
    )?;
    fs::write(
        paths.openssl_conf(),
        include_str!("../templates/openssl.cnf"),
    )?;

    let index = www.join("index.php");
    if settings.www.is_none() && (!index.exists() || is_old_welcome_page(&index)) {
        fs::write(index, include_str!("../templates/index.php"))?;
    }

    let secret = paths.conf().join("phpmyadmin.secret");
    if !secret.exists() {
        let bytes: [u8; 32] = rand::random();
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        fs::write(secret, hex)?;
    }

    if settings.https && site_cert {
        crate::ssl::make_site_cert(paths, &crate::projects(&www), settings.http_port)
            .map_err(std::io::Error::other)?;
    }

    let vars = vars(paths, settings);
    fs::write(paths.conf().join("httpd.conf"), render(HTTPD_CONF, &vars))?;
    fs::write(paths.conf().join("php.ini"), render(PHP_INI, &vars))?;
    fs::write(paths.conf().join("my.ini"), render(MY_INI, &vars))?;
    Ok(())
}

/// Called as soon as PHP settings change, because terminal php rereads php.ini on every
/// run. Apache only reads it at start.
pub fn write_php_ini(paths: &Paths, settings: &Settings) -> std::io::Result<()> {
    fs::write(
        paths.conf().join("php.ini"),
        render(PHP_INI, &vars(paths, settings)),
    )
}

// SHA-256 of the welcome pages shipped in earlier releases, hashed with CRs stripped.
const OLD_WELCOME_PAGES: [&str; 2] = [
    "52f7335d49c4212a1c4228a9a4c1fde767c9d3c58e8dca8f3e8b2573c24dbdd8", // 1.0.0-beta.1
    "8804054296f9d995208bef08f8e47f999810e051b91d4bc5267f780daf8f3d34", // 1.0.0-beta.2
];

fn is_old_welcome_page(file: &Path) -> bool {
    use sha2::{Digest, Sha256};
    let Ok(mut bytes) = fs::read(file) else {
        return false;
    };
    bytes.retain(|&b| b != b'\r');
    let hash: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    OLD_WELCOME_PAGES.contains(&hash.as_str())
}

fn megabytes(mb: u32) -> String {
    if mb == 0 {
        "-1".to_string()
    } else {
        format!("{mb}M")
    }
}

fn vars(paths: &Paths, settings: &Settings) -> Vec<(&'static str, String)> {
    let www = settings.www(paths);
    let php = &settings.php;
    // Leave out extensions this PHP doesn't have, so a version switch doesn't cause
    // load warnings.
    let extensions: Vec<String> = extensions_in_use(paths, settings)
        .iter()
        .map(|e| format!("extension = {e}"))
        .collect();
    // Not settings.mariadb_version: a switch starts the new version before saving it.
    let mariadb = paths.selected().mariadb;
    let mariadb = mariadb.as_deref();
    let php_module = if paths.php().join("php7apache2_4.dll").exists() {
        format!(
            "LoadModule php7_module \"{}/php7apache2_4.dll\"",
            slash(&paths.php())
        )
    } else {
        format!(
            "LoadModule php_module \"{}/php8apache2_4.dll\"",
            slash(&paths.php())
        )
    };
    let mut vars = vec![
        ("{root}", slash(&paths.root)),
        ("{root_pattern}", as_pattern(&slash(&paths.root))),
        ("{stack}", slash(&paths.stack)),
        ("{stack_pattern}", as_pattern(&slash(&paths.stack))),
        ("{apache}", slash(&paths.apache())),
        ("{php}", slash(&paths.php())),
        ("{mariadb}", slash(&paths.mariadb())),
        ("{www}", slash(&www)),
        ("{www_pattern}", as_pattern(&slash(&www))),
        ("{conf}", slash(&paths.conf())),
        ("{data}", slash(&paths.data())),
        ("{logs}", slash(&paths.logs())),
        ("{tmp}", slash(&paths.tmp())),
        ("{http_port}", settings.http_port.to_string()),
        ("{listen_http}", listen(settings.http_port)),
        ("{db_port}", settings.db_port.to_string()),
        ("{timezone}", timezone()),
        ("{memory_limit}", megabytes(php.memory_mb)),
        ("{max_time}", php.max_seconds.to_string()),
        // -1 makes PHP use max_execution_time.
        ("{max_input_time}", "-1".to_string()),
        // 8 MB on top of the upload limit for the rest of the form.
        (
            "{post_max}",
            match php.upload_mb {
                0 => "0".to_string(),
                mb => megabytes(mb + 8),
            },
        ),
        ("{upload_max}", megabytes(php.upload_mb)),
        (
            "{show_errors}",
            if php.show_errors { "On" } else { "Off" }.to_string(),
        ),
        ("{extensions}", extensions.join("\n")),
        (
            "{xdebug}",
            match crate::xdebug::dll(paths) {
                Some(dll) if php.xdebug => crate::xdebug::ini(&slash(&dll)),
                _ => String::new(),
            },
        ),
        ("{php_module}", php_module),
        ("{https_port}", settings.https_port.to_string()),
        ("{listen_https}", listen(settings.https_port)),
        (
            "{project_vhosts}",
            project_vhosts(&www, settings.http_port, false),
        ),
        (
            "{project_vhosts_ssl}",
            project_vhosts(&www, settings.https_port, true),
        ),
        (
            "{db_bind}",
            // A list from 10.11 on.
            if ipv6_loopback() && mariadb_at_least(mariadb, (10, 11)) {
                "127.0.0.1,::1"
            } else {
                "127.0.0.1"
            }
            .to_string(),
        ),
        (
            "{db_collations}",
            // From 11.2 on, CREATE DATABASE ... CHARACTER SET utf8mb4 takes its collation
            // from here rather than collation-server, and 11.5 made that uca1400_ai_ci.
            if mariadb_at_least(mariadb, (11, 2)) {
                "character_set_collations = utf8mb4=utf8mb4_unicode_ci"
            } else {
                ""
            }
            .to_string(),
        ),
        (
            "{cacert}",
            if settings.https && crate::ssl::bundle(paths).exists() {
                slash(&crate::ssl::bundle(paths))
            } else {
                format!("{}/cacert/cacert.pem", slash(&paths.stack))
            },
        ),
        ("{crl}", slash(&crate::ssl::crl(paths))),
        ("{crl_url}", crate::ssl::CRL_URL_PATH.to_string()),
    ];
    // ssl.conf has placeholders of its own, so it has to be rendered before it goes in.
    let (ssl, ssl_vhosts) = if settings.https {
        (render(SSL_CONF, &vars), render(SSL_VHOSTS, &vars))
    } else {
        Default::default()
    };
    vars.push(("{ssl}", ssl));
    vars.push(("{ssl_vhosts}", ssl_vhosts));
    vars.push(("{shared}", shared_projects(&www, &paths.conf(), settings)));
    vars
}

/// Laravel, Symfony, CodeIgniter 4, Drupal and Craft keep their front controller in a
/// subfolder and have no index file at the top. Such a project is served from that folder.
pub fn web_root(project: &Path) -> Option<&'static str> {
    if ["index.php", "index.html"]
        .iter()
        .any(|f| project.join(f).is_file())
    {
        return None;
    }
    ["public", "web", "public_html"]
        .into_iter()
        .find(|dir| project.join(dir).join("index.php").is_file())
}

/// Whether a project needs a vhost of its own rather than the *.localhost one: for its web
/// root, or for capitals in its folder name. Apache maps the lowercased host to www/shopapi
/// while Windows reports the real www/ShopApi, and mod_rewrite turns that mismatch into a 400.
pub fn own_vhost(www: &Path, name: &str) -> bool {
    crate::hosts::valid(name)
        && (name.bytes().any(|b| b.is_ascii_uppercase()) || web_root(&www.join(name)).is_some())
}

pub fn own_vhost_projects(www: &Path) -> Vec<String> {
    crate::projects(www)
        .into_iter()
        .filter(|name| own_vhost(www, name))
        .collect()
}

/// These have to come before the *.localhost vhost, which would match first.
fn project_vhosts(www: &Path, port: u16, ssl: bool) -> String {
    let mut conf = String::new();
    for name in own_vhost_projects(www) {
        let dir = www.join(&name);
        let root = match web_root(&dir) {
            Some(sub) => slash(&dir.join(sub)),
            None => slash(&dir),
        };
        let host = name.to_ascii_lowercase();
        conf.push_str(&format!(
            "\n<VirtualHost *:{port}>\n    ServerName {host}.localhost\n    ServerAlias {host}.test\n    DocumentRoot \"{root}\"\n{}</VirtualHost>\n",
            if ssl { "    SSLEngine on\n" } else { "" }
        ));
    }
    conf
}

/// Each shared project gets its own port because other devices on the LAN can't resolve
/// *.localhost. Only private address ranges are let in and the database tools are denied.
/// Directory listings and dotfiles (.env, .git) are off as well, since untrusted networks
/// such as café Wi-Fi use private ranges too.
fn shared_projects(www: &Path, conf: &Path, settings: &Settings) -> String {
    let prepend = slash(&conf.join("shared.php"));
    let mut conf = String::new();
    for (name, port) in &settings.shared {
        let dir = www.join(name);
        if name.starts_with('.') || name.contains(['/', '\\']) || !dir.is_dir() {
            continue;
        }
        let dir = match web_root(&dir) {
            Some(sub) => slash(&dir.join(sub)),
            None => slash(&dir),
        };
        let pattern = as_pattern(&dir);
        let dir_regex = as_regex(&dir);
        conf.push_str(&format!(
            r#"
# {name}, shared with other devices on the network from the panel.
Listen 0.0.0.0:{port}
<VirtualHost *:{port}>
    DocumentRoot "{dir}"
    <Directory "{pattern}">
        Options FollowSymLinks
        AllowOverride All
        Require ip 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 169.254.0.0/16 127.0.0.1
        <FilesMatch "^\.">
            Require all denied
        </FilesMatch>
    </Directory>
    # Matched on the files themselves: Windows also opens .env as ENV~1, and a rule on the
    # address alone lets that through.
    <DirectoryMatch "(?i)^{dir_regex}/(.+/)?\.">
        Require all denied
    </DirectoryMatch>
    php_admin_value auto_prepend_file "{prepend}"
    # Only the IP address the panel shows. Any other name pointed at this PC is a web page
    # reaching in through the browser (DNS rebinding). Added to the project's .htaccess
    # rules, which can't lift it and keep what they close.
    <Location />
        AuthMerging And
        Require expr "req('Host') =~ /^(\d+\.\d+\.\d+\.\d+|localhost)(:\d+)?$/i"
    </Location>
    <LocationMatch "^/(phpmyadmin|adminer)(/|$)|/\.">
        Require all denied
    </LocationMatch>
</VirtualHost>
"#
        ));
    }
    conf
}

/// `<Directory>` and `Include` take a path with a [...] pair in it for a pattern, which then
/// no longer matches the folder. `?` matches the bracket, and Windows names can't hold `?`
/// or `*`.
fn as_pattern(path: &str) -> String {
    path.replace(['[', ']'], "?")
}

fn as_regex(path: &str) -> String {
    let mut regex = String::with_capacity(path.len());
    for c in path.chars() {
        if r"\.+*?()|[]{}^$".contains(c) {
            regex.push('\\');
        }
        regex.push(c);
    }
    regex
}

fn render(tpl: &str, vars: &[(&str, String)]) -> String {
    vars.iter()
        .fold(tpl.to_string(), |s, (k, v)| s.replace(k, v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timezone_is_an_iana_name() {
        let tz = timezone();
        assert!(tz == "UTC" || tz.contains('/'), "{tz}");
    }

    #[test]
    fn some_projects_get_a_vhost_of_their_own() {
        let www = std::env::temp_dir().join("zenlocal-web-root-test");
        let _ = fs::remove_dir_all(&www);
        let project = |name: &str, files: &[&str]| {
            for file in files {
                let path = www.join(name).join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "").unwrap();
            }
            www.join(name)
        };
        let laravel = project("laravel", &["artisan", "public/index.php"]);
        let drupal = project("drupal", &["web/index.php", "composer.json"]);
        let legacy = project("legacy", &["index.php", "public/index.php"]);
        let assets = project("assets", &["index.html", "public/index.php"]);
        let plain = project("plain", &["about.php"]);
        let clone = project("ShopApi", &["index.php"]);

        assert_eq!(web_root(&laravel), Some("public"));
        assert_eq!(web_root(&drupal), Some("web"));
        assert_eq!(web_root(&legacy), None);
        assert_eq!(web_root(&assets), None);
        assert_eq!(web_root(&plain), None);
        assert_eq!(own_vhost_projects(&www), ["drupal", "laravel", "ShopApi"]);

        let conf = project_vhosts(&www, 8443, true);
        assert!(conf.contains("ServerName laravel.localhost"), "{conf}");
        assert!(conf.contains(&format!("DocumentRoot \"{}/public\"", slash(&laravel))));
        assert!(conf.contains("ServerName shopapi.localhost"), "{conf}");
        assert!(conf.contains(&format!("DocumentRoot \"{}\"", slash(&clone))));
        assert_eq!(conf.matches("SSLEngine on").count(), 3);
        let _ = fs::remove_dir_all(&www);
    }

    #[test]
    fn unreadable_settings_are_kept_and_reported() {
        let root = std::env::temp_dir().join("zenlocal-settings-test");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let paths = Paths::new(PathBuf::new(), root.clone());
        assert!(
            Settings::load(&paths).1.is_none(),
            "a missing file is a first start"
        );

        fs::write(root.join("zenlocal.json"), [0u8; 64]).unwrap();
        let (settings, message) = Settings::load(&paths);
        assert_eq!(settings.mariadb_version, None);
        let message = message.unwrap();
        assert!(message.contains("zenlocal.json.bak"), "{message}");
        assert_eq!(fs::read(root.join("zenlocal.json.bak")).unwrap(), [0u8; 64]);

        settings.save(&paths).unwrap();
        assert!(Settings::load(&paths).1.is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn my_ini_suits_the_mariadb_being_started() {
        // As in a switch, where the settings still name the version being left.
        let paths = paths();
        let settings = Settings::default();
        paths.select(Selected {
            mariadb: Some("10.6.21".into()),
            ..Default::default()
        });
        let ini = render(MY_INI, &vars(&paths, &settings));
        assert!(ini.contains("bind-address = 127.0.0.1\n"), "{ini}");
        assert!(!ini.contains("character_set_collations"));

        paths.select(Selected::default());
        let ini = render(MY_INI, &vars(&paths, &settings));
        assert!(ini.contains("character_set_collations = utf8mb4=utf8mb4_unicode_ci"));
    }

    #[test]
    fn mariadb_versions_compare_by_number() {
        let at_least = |v| mariadb_at_least(v, (10, 11));
        assert!(at_least(None));
        assert!(at_least(Some("10.11.14")));
        assert!(at_least(Some("12.3.4")));
        assert!(!at_least(Some("10.6.21")));
        assert!(!at_least(Some("10.5.27")));
        assert!(!mariadb_at_least(Some("11.1.6"), (11, 2)));
    }

    #[test]
    fn non_ascii_install_path_uses_junction() {
        let base = std::env::temp_dir().join("zenlocal-ascii-test");
        let _ = fs::remove_dir(base.join("root").join("stack"));
        let _ = fs::remove_dir_all(&base);
        let stack = base.join("Şükrü Işık").join("stack");
        fs::create_dir_all(stack.join("php")).unwrap();
        let root = base.join("root");

        let plain = base.join("plain");
        assert_eq!(ascii_stack(plain.clone(), &root), plain);
        let link = ascii_stack(stack.clone(), &root);
        assert_eq!(link, root.join("stack"));
        assert!(link.join("php").is_dir());
        assert_eq!(ascii_stack(stack.clone(), &root), link);
        let moved = base.join("Ömer").join("stack");
        fs::create_dir_all(moved.join("apache")).unwrap();
        assert_eq!(ascii_stack(moved, &root), link);
        assert!(link.join("apache").is_dir() && stack.join("php").is_dir());

        fs::remove_dir(&link).unwrap();
        let _ = fs::remove_dir_all(&base);
    }

    fn paths() -> Paths {
        Paths::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack"),
            std::env::temp_dir().join("zenlocal-php-test"),
        )
    }

    #[test]
    fn every_listed_extension_loads() {
        let paths = paths();
        let mut settings = Settings::default();
        settings.php.extensions = php_extensions(&paths);
        assert!(settings.php.extensions.contains(&"intl".to_string()));
        assert!(!settings.php.extensions.contains(&"snmp".to_string()));
        check_php(&paths, &settings).unwrap();
    }

    #[test]
    fn unusable_extensions_stay_out_of_php_ini() {
        let mut settings = Settings::default();
        settings.php.extensions.push("pdo_firebird".into());
        settings.php.extensions.push("not_there".into());
        check_php(&paths(), &settings).unwrap();
        let ini = render(PHP_INI, &vars(&paths(), &settings));
        assert!(!ini.contains("pdo_firebird") && !ini.contains("not_there"));
    }

    #[test]
    fn https_block_only_when_turned_on() {
        let mut settings = Settings::default();
        let conf = render(HTTPD_CONF, &vars(&paths(), &settings));
        assert!(!conf.contains("ssl_module") && !conf.contains('{'));
        settings.https = true;
        settings.https_port = 8443;
        let conf = render(HTTPD_CONF, &vars(&paths(), &settings));
        assert!(conf.contains("Listen 127.0.0.1:8443"));
        assert!(conf.contains("<VirtualHost *:8443>"));
        assert!(conf.contains("SSLSessionCache \"shmcb:") && !conf.contains("{tmp}"));
        assert_eq!(conf.matches("php_admin_flag display_errors off").count(), 2);
        assert!(!conf.contains('{'), "a placeholder was left in httpd.conf");
    }

    #[test]
    fn shared_project_gets_port_but_no_db_tools() {
        let www = std::env::temp_dir().join("zenlocal-share-test");
        fs::create_dir_all(www.join("blog")).unwrap();
        let mut settings = Settings {
            www: Some(www.clone()),
            ..Default::default()
        };
        let conf = render(HTTPD_CONF, &vars(&paths(), &settings));
        assert!(!conf.contains("0.0.0.0"), "nothing is shared until asked");

        settings.shared.insert("blog".into(), 8101);
        settings.shared.insert("gone".into(), 8102);
        settings.shared.insert("..".into(), 8103);
        let conf = render(HTTPD_CONF, &vars(&paths(), &settings));
        assert!(conf.contains("Listen 0.0.0.0:8101"));
        assert!(conf.contains(&format!("DocumentRoot \"{}/blog\"", slash(&www))));
        assert!(conf.contains("(phpmyadmin|adminer)"));
        assert!(conf.contains("auto_prepend_file"));
        // "gone" has no folder and ".." points outside www, so neither gets a port.
        assert!(!conf.contains("8102") && !conf.contains("8103"));
        assert!(
            conf.contains(r"|/\.")
                && !conf.contains(
                    "Options Indexes FollowSymLinks\n        AllowOverride All\n        Require ip"
                )
        );
        assert!(!conf.contains('{'), "a placeholder was left in httpd.conf");
        let _ = fs::remove_dir_all(&www);
    }

    #[test]
    fn current_and_edited_pages_are_not_old() {
        let dir = std::env::temp_dir().join("zenlocal-welcome-test");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("index.php");
        let current = include_str!("../templates/index.php");
        fs::write(&file, current).unwrap();
        assert!(!is_old_welcome_page(&file));
        fs::write(&file, "<?php echo 'mine';").unwrap();
        assert!(!is_old_welcome_page(&file));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gd_keeps_its_old_name_for_php_7() {
        assert!(same_extension("gd", "gd2"));
        assert!(same_extension("gd2", "gd"));
        assert!(!same_extension("gd", "gmp"));
    }

    #[test]
    fn limits_reach_php_ini() {
        let mut settings = Settings::default();
        settings.php.upload_mb = 1024;
        settings.php.memory_mb = 0;
        settings.php.show_errors = false;
        let ini = render(PHP_INI, &vars(&paths(), &settings));
        assert!(ini.contains("upload_max_filesize = 1024M"));
        assert!(ini.contains("post_max_size = 1032M"));
        assert!(ini.contains("memory_limit = -1"));
        assert!(ini.contains("display_errors = Off"));
        assert!(ini.contains("extension = intl\nextension = mbstring"));
        assert!(!ini.contains('{'), "a placeholder was left in php.ini");
    }
}
