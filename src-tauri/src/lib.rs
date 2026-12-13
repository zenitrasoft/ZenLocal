mod acl;
mod backup;
mod config;
mod firewall;
mod hosts;
mod mail;
mod node;
mod procs;
mod project;
mod service;
mod share;
mod ssl;
mod starters;
mod terminal;
mod versions;
mod xdebug;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, State, WindowEvent};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::{Update, UpdaterExt};

use config::{Paths, PhpSettings, Selected, Settings};
use service::{Service, Services, StartError};
use versions::{Kind, Release};

const RELEASES_URL: &str = "https://github.com/zenitrasoft/ZenLocal/releases/latest";

const MINIMIZED_ARG: &str = "--minimized";

struct AppState {
    paths: Paths,
    versions: HashMap<String, String>,
    settings: Mutex<Settings>,
    services: Mutex<Services>,
    // Held by everything that dumps or restores databases, not just backups: the daily
    // backup, restores, imports, project copies and MariaDB switches.
    backup: Mutex<()>,
    backup_error: Mutex<Option<String>>,
    // The user declined the UAC prompt for the hosts file. Projects use .localhost
    // until the user asks again.
    hosts_declined: AtomicBool,
    downloaded: Mutex<Option<(Update, Vec<u8>)>>,
    // Release lists from the last fetch, used when offline and to look up downloads.
    releases: Mutex<HashMap<Kind, Vec<Release>>>,
}

/// Like `fs::rename`, but keeps retrying for about two seconds on access-denied and
/// sharing violations, which Defender or the search indexer cause by briefly holding a file.
pub(crate) fn rename(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) && tries < 10 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            other => return other,
        }
    }
}

/// English text for common Win32 errors, since the OS message comes in the system language.
pub(crate) fn io_text(e: std::io::Error) -> String {
    let Some(code) = e.raw_os_error() else {
        return e.to_string();
    };
    let text = match code {
        2 => "file not found",
        3 => "folder not found",
        5 => "access denied",
        15 | 21 => "the drive isn't there",
        32 | 33 => "a program has it open",
        39 | 112 => "the disk is full",
        80 | 183 => "something with that name is already there",
        123 => "the name isn't valid",
        145 => "the folder isn't empty",
        206 => "the path is too long",
        _ => return format!("{} (Windows error {code})", e.kind()),
    };
    format!("{text} (Windows error {code})")
}

fn cant_save(e: std::io::Error) -> String {
    format!("Couldn't save the settings: {}", io_text(e))
}

fn origin(host: &str, settings: &Settings) -> String {
    let (scheme, port, usual) = if settings.https {
        ("https", settings.https_port, 443)
    } else {
        ("http", settings.http_port, 80)
    };
    if port == usual {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{port}")
    }
}

fn project_url(name: &str, tld: &str, settings: &Settings) -> String {
    if !hosts::valid(name) {
        return format!("{}/{}/", origin("localhost", settings), encode(name));
    }
    format!(
        "{}/",
        origin(&format!("{}.{tld}", name.to_lowercase()), settings)
    )
}

fn tld(settings: &Settings, state: &AppState) -> &'static str {
    if settings.test_domains && !state.hosts_declined.load(Ordering::Relaxed) {
        "test"
    } else {
        "localhost"
    }
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

impl AppState {
    fn base_url(&self) -> String {
        origin("localhost", &self.settings.lock().unwrap())
    }

    fn www(&self) -> PathBuf {
        self.settings.lock().unwrap().www(&self.paths)
    }
}

#[derive(Serialize)]
struct Server {
    running: bool,
    crashed: bool,
    port: u16,
}

#[derive(Serialize)]
struct Status {
    apache: Server,
    mariadb: Server,
    versions: HashMap<String, String>,
    www: String,
    root: String,
    base_url: String,
    tld: &'static str,
    projects: Vec<Project>,
    last_backup: Option<String>,
    backup_error: Option<String>,
    hosts_declined: bool,
    /// None unless HTTPS is on. The panel uses it to work out whether a port conflict is
    /// on the HTTPS port.
    https_port: Option<u16>,
    /// Number of unread Mailpit messages, None when Mailpit isn't running.
    mail: Option<u64>,
    mail_problem: Option<String>,
}

#[derive(Serialize)]
struct Project {
    name: String,
    url: String,
    shared: bool,
}

fn projects(www: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(www)
        .into_iter()
        .flatten()
        .flatten()
        // Not file_type(), which doesn't follow junctions or symlinks.
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names
}

#[tauri::command]
async fn status(app: AppHandle, state: State<'_, AppState>) -> Result<Status, String> {
    let base_url = state.base_url();
    let www = state.www();
    let settings = state.settings.lock().unwrap().clone();
    let projects = projects(&www)
        .into_iter()
        .map(|name| Project {
            url: project_url(&name, tld(&settings, &state), &settings),
            shared: settings.shared.contains_key(&name),
            name,
        })
        .collect();
    let (apache, mariadb, mail_problem) = {
        let mut services = state.services.lock().unwrap();
        let mut server = |svc, port| Server {
            running: services.is_running(svc),
            crashed: services.crashed(svc),
            port,
        };
        (
            server(Service::Apache, settings.http_port),
            server(Service::Mariadb, settings.db_port),
            services.mail_problem().map(str::to_owned),
        )
    };
    // Mailpit is queried after the services lock is dropped. A slow response there
    // shouldn't hold up start and stop.
    let status = Status {
        mail: if apache.running && mail_problem.is_none() {
            mail::unread()
        } else {
            None
        },
        mail_problem,
        apache,
        mariadb,
        versions: versions_in_use(&state),
        www: www.display().to_string(),
        root: state.paths.root.display().to_string(),
        base_url,
        tld: tld(&settings, &state),
        hosts_declined: settings.test_domains && state.hosts_declined.load(Ordering::Relaxed),
        https_port: settings.https.then_some(settings.https_port),
        projects,
        last_backup: backup::newest(&state.paths).map(|(_, label)| label),
        backup_error: state.backup_error.lock().unwrap().clone(),
    };

    if let Some(tray) = app.tray_by_id("main") {
        let tip = match (status.apache.running, status.mariadb.running) {
            (true, true) => "ZenLocal: running",
            (false, false) => "ZenLocal: stopped",
            _ => "ZenLocal: partly running",
        };
        let _ = tray.set_tooltip(Some(tip));
    }
    Ok(status)
}

#[tauri::command]
async fn start(name: String, state: State<'_, AppState>) -> Result<(), StartError> {
    let svc = Service::parse(&name).expect("panel sent an unknown service");
    let settings = state.settings.lock().unwrap().clone();
    state
        .services
        .lock()
        .unwrap()
        .start(svc, &state.paths, &settings)?;
    if svc == Service::Apache {
        // Picks up new folders. It runs after the start because the UAC prompt may sit
        // unanswered, at login for example, and Apache shouldn't wait for it.
        let _ = sync_hosts(&state, &settings);
    }
    Ok(())
}

fn sync_hosts(state: &AppState, settings: &Settings) -> Result<(), String> {
    if !settings.test_domains || state.hosts_declined.load(Ordering::Relaxed) {
        return Ok(());
    }
    ask_for_hosts(state, &projects(&settings.www(&state.paths)))
}

/// Prompts even if the user declined before, so call it only from an explicit user action.
fn ask_for_hosts(state: &AppState, names: &[String]) -> Result<(), String> {
    let result = hosts::sync(names);
    state.hosts_declined.store(
        matches!(result, Err(hosts::Error::Declined)),
        Ordering::Relaxed,
    );
    result.map_err(String::from)
}

/// Keeps the inbox from reading another program that has Mailpit's port.
fn mail_ready(state: &AppState) -> Result<(), String> {
    match state.services.lock().unwrap().mail_problem() {
        Some(problem) => Err(problem.to_owned()),
        None => Ok(()),
    }
}

#[tauri::command]
async fn mail_list(state: State<'_, AppState>) -> Result<Vec<mail::Summary>, String> {
    mail_ready(&state)?;
    mail::list().await
}

#[tauri::command]
async fn mail_message(id: String, state: State<'_, AppState>) -> Result<mail::Message, String> {
    mail_ready(&state)?;
    mail::message(&id).await
}

#[tauri::command]
async fn mail_delete_all(state: State<'_, AppState>) -> Result<(), String> {
    mail_ready(&state)?;
    mail::delete_all().await
}

/// The banner's "Ask again" button. Declining again leaves the banner up instead of
/// showing an error.
#[tauri::command]
async fn allow_test_domains(state: State<'_, AppState>) -> Result<(), String> {
    let settings = state.settings.lock().unwrap().clone();
    let result = ask_for_hosts(&state, &projects(&settings.www(&state.paths)));
    if state.hosts_declined.load(Ordering::Relaxed) {
        return Ok(());
    }
    result
}

#[tauri::command]
async fn stop(name: String, state: State<'_, AppState>) -> Result<(), String> {
    let svc = Service::parse(&name)?;
    state.services.lock().unwrap().stop(svc, &state.paths);
    Ok(())
}

#[derive(Serialize)]
struct Shared {
    url: Option<String>,
    qr: Option<String>,
    /// True when wp-config.php hardcodes WP_HOME. WordPress then redirects LAN clients
    /// to a host they can't resolve.
    fixed_address: bool,
}

#[tauri::command]
async fn share_project(name: String, state: State<'_, AppState>) -> Result<Shared, String> {
    project_dir(&state, &name)?;
    // The settings lock must be dropped before restart_apache takes the services lock.
    // save_options locks services first and then settings.
    let (settings, added) = {
        let mut settings = state.settings.lock().unwrap();
        let added = !settings.shared.contains_key(&name);
        if added {
            let port = share::port_for(&name, &settings).ok_or("No free port left for sharing.")?;
            settings.shared.insert(name.clone(), port);
            settings.lan_ports.insert(name.clone(), port);
            settings.save(&state.paths).map_err(cant_save)?;
        }
        (settings.clone(), added)
    };
    if added {
        restart_apache(&state, &settings)?;
    }
    let port = settings.shared[&name];
    let Some(ip) = share::lan_ip() else {
        return Ok(Shared {
            url: None,
            qr: None,
            fixed_address: false,
        });
    };
    let url = format!("http://{ip}:{port}/");
    let wp_config = settings.www(&state.paths).join(&name).join("wp-config.php");
    Ok(Shared {
        qr: Some(share::qr_svg(&url)?),
        url: Some(url),
        fixed_address: fs::read_to_string(wp_config)
            .is_ok_and(|c| c.contains("WP_HOME") && !c.contains("HTTP_HOST")),
    })
}

/// Called after the share dialog opens, since asking the firewall takes a few seconds.
#[tauri::command]
async fn share_blocked(state: State<'_, AppState>) -> Result<Option<String>, String> {
    let httpd = firewall::httpd(&state.paths);
    let blocked = tauri::async_runtime::spawn_blocking(move || {
        share::lan_ip().and_then(|ip| firewall::blocking_profile(&httpd, ip))
    });
    Ok(blocked.await.unwrap_or(None))
}

#[tauri::command]
async fn allow_sharing(state: State<'_, AppState>) -> Result<(), String> {
    let httpd = firewall::httpd(&state.paths);
    tauri::async_runtime::spawn_blocking(move || {
        match share::lan_ip().and_then(|ip| firewall::blocking_profile(&httpd, ip)) {
            Some(profile) => firewall::allow(&httpd, &profile),
            None => Ok(()),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn unshare_project(name: String, state: State<'_, AppState>) -> Result<(), String> {
    let settings = {
        let mut settings = state.settings.lock().unwrap();
        if settings.shared.remove(&name).is_none() {
            return Ok(());
        }
        settings.save(&state.paths).map_err(cant_save)?;
        settings.clone()
    };
    restart_apache(&state, &settings)
}

fn restart_apache(state: &AppState, settings: &Settings) -> Result<(), String> {
    let mut services = state.services.lock().unwrap();
    if !services.is_running(Service::Apache) {
        return Ok(());
    }
    services.stop(Service::Apache, &state.paths);
    services
        .start(Service::Apache, &state.paths, settings)
        .map_err(|e| e.message)
}

#[derive(Serialize, Deserialize)]
struct Options {
    http_port: u16,
    db_port: u16,
    start_servers: bool,
    run_at_login: bool,
    www: String,
    default_www: String,
    test_domains: bool,
    https: bool,
    https_port: u16,
    php_in_path: bool,
    #[serde(skip_deserializing)]
    php_shadowed_by: Option<String>,
    node: bool,
    #[serde(skip_deserializing)]
    node_version: Option<String>,
    #[serde(skip_deserializing)]
    node_shadowed_by: Option<String>,
}

#[tauri::command]
async fn get_options(app: AppHandle, state: State<'_, AppState>) -> Result<Options, String> {
    let settings = state.settings.lock().unwrap().clone();
    Ok(Options {
        http_port: settings.http_port,
        db_port: settings.db_port,
        start_servers: settings.start_servers,
        run_at_login: app.autolaunch().is_enabled().unwrap_or(false),
        www: settings.www(&state.paths).display().to_string(),
        default_www: state.paths.default_www().display().to_string(),
        test_domains: settings.test_domains,
        https: settings.https,
        https_port: settings.https_port,
        php_in_path: settings.php_in_path,
        php_shadowed_by: settings
            .php_in_path
            .then(|| terminal::shadowed_by(&state.paths))
            .flatten(),
        node: settings.node,
        node_version: node::installed(&state.paths)
            .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned())),
        node_shadowed_by: node::installed(&state.paths)
            .filter(|_| settings.node)
            .and_then(|d| terminal::node_shadowed_by(&d)),
    })
}

#[tauri::command]
async fn save_options(
    options: Options,
    on_progress: Channel<Progress>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    if options.http_port == 0 || options.db_port == 0 || options.https_port == 0 {
        return Err("Enter a port between 1 and 65535.".into());
    }
    if options.http_port == options.db_port {
        return Err("Apache and MariaDB need different ports.".into());
    }
    if options.https_port == options.http_port || options.https_port == options.db_port {
        return Err("HTTPS needs a port of its own.".into());
    }

    let www = PathBuf::from(options.www.trim());
    if !www.is_dir() {
        return Err(format!("{} isn't a folder.", www.display()));
    }
    let www_dir = www.clone();
    let www = (www != state.paths.default_www()).then_some(www);

    // Download Node before touching anything else. If that fails, the settings stay as they were.
    let node_dir = if options.node {
        Some(
            node::get(&state.paths, |downloaded, total| {
                let _ = on_progress.send(Progress { downloaded, total });
            })
            .await?,
        )
    } else {
        None
    };

    let (test_domains, https, old) = {
        let mut services = state.services.lock().unwrap();
        let settings = state.settings.lock().unwrap();
        let apache = services.is_running(Service::Apache);
        if apache && options.http_port != settings.http_port {
            return Err("Stop Apache before changing its port.".into());
        }
        if apache && www != settings.www {
            return Err("Stop Apache before changing the projects folder.".into());
        }
        if services.is_running(Service::Mariadb) && options.db_port != settings.db_port {
            return Err("Stop MariaDB before changing its port.".into());
        }
        (settings.test_domains, settings.https, settings.clone())
    };

    // Kept outside the locks because it waits on the UAC prompt.
    if options.test_domains != test_domains {
        let names = if options.test_domains {
            projects(&www_dir)
        } else {
            Vec::new()
        };
        ask_for_hosts(&state, &names)?;
    }
    // Windows shows its root CA trust prompt here.
    if options.https && !https {
        ssl::trust(&state.paths)?;
    }
    if options.https != https {
        terminal::trust_in_node(&ssl::ca_cert(&state.paths), options.https);
    }
    if options.php_in_path && !old.php_in_path {
        terminal::write(&state.paths).map_err(io_text)?;
        terminal::add_to_path(&state.paths)?;
    } else if !options.php_in_path && old.php_in_path {
        terminal::remove_from_path(&state.paths)?;
    }
    match &node_dir {
        Some(dir) => terminal::add(dir)?,
        None => {
            if let Some(dir) = node::installed(&state.paths) {
                terminal::remove(&dir)?;
            }
        }
    }

    let autolaunch = app.autolaunch();
    if options.run_at_login != autolaunch.is_enabled().unwrap_or(false) {
        let result = if options.run_at_login {
            autolaunch.enable()
        } else {
            autolaunch.disable()
        };
        result.map_err(|e| format!("Couldn't change the Windows startup setting: {e}"))?;
    }

    let settings = {
        let mut settings = state.settings.lock().unwrap();
        settings.http_port = options.http_port;
        settings.db_port = options.db_port;
        settings.start_servers = options.start_servers;
        settings.www = www;
        settings.test_domains = options.test_domains;
        settings.https = options.https;
        settings.https_port = options.https_port;
        settings.php_in_path = options.php_in_path;
        settings.node = options.node;
        settings.save(&state.paths).map_err(cant_save)?;
        settings.clone()
    };
    follow_in_laravel(&state, &settings, &old);
    restart_apache_if_changed(&state, &settings, &old)
}

/// Updates APP_URL and DB_PORT in Laravel projects. APP_URL is only replaced when it is a
/// URL ZenLocal could have generated (old or new ports, either scheme, either TLD).
fn follow_in_laravel(state: &AppState, settings: &Settings, old: &Settings) {
    let new_tld = tld(settings, state);
    let www = settings.www(&state.paths);
    for name in projects(&www) {
        let mut ours = Vec::new();
        for base in [old, settings] {
            for https in [false, true] {
                let s = Settings {
                    https,
                    ..base.clone()
                };
                ours.push(project_url(&name, "test", &s));
                ours.push(project_url(&name, "localhost", &s));
            }
        }
        project::follow_settings(
            &www.join(&name),
            &ours,
            &project_url(&name, new_tld, settings),
            (old.db_port, settings.db_port),
        );
    }
}

/// Apache only reads the DB port (through php.ini and phpMyAdmin) and the HTTPS settings
/// at startup.
fn restart_apache_if_changed(
    state: &AppState,
    settings: &Settings,
    old: &Settings,
) -> Result<(), String> {
    let changed = settings.db_port != old.db_port
        || settings.https != old.https
        || (settings.https && settings.https_port != old.https_port);
    if !changed {
        return Ok(());
    }
    restart_apache(state, settings)
}

#[derive(Serialize)]
struct PhpOptions {
    settings: PhpSettings,
    extensions: Vec<String>,
}

#[tauri::command]
async fn php_options(state: State<'_, AppState>) -> Result<PhpOptions, String> {
    Ok(PhpOptions {
        settings: {
            let settings = state.settings.lock().unwrap();
            PhpSettings {
                // Normalized to the extension names of the active PHP version.
                extensions: config::extensions_in_use(&state.paths, &settings),
                xdebug: settings.php.xdebug && xdebug::dll(&state.paths).is_some(),
                ..settings.php.clone()
            }
        },
        extensions: config::php_extensions(&state.paths),
    })
}

/// Doesn't restart Apache itself; the panel does that after saving.
#[tauri::command]
async fn save_php(php: PhpSettings, state: State<'_, AppState>) -> Result<(), String> {
    if php.upload_mb == 0 {
        return Err("Pick an upload size.".into());
    }
    if php.xdebug {
        xdebug::get(&state.paths).await?;
    }
    let known = config::php_extensions(&state.paths);
    let mut settings = state.settings.lock().unwrap().clone();
    settings.php = PhpSettings {
        extensions: php
            .extensions
            .into_iter()
            .filter(|e| known.contains(e))
            .collect(),
        ..php
    };
    config::check_php(&state.paths, &settings)?;
    settings.save(&state.paths).map_err(cant_save)?;
    let _ = config::write_php_ini(&state.paths, &settings);
    *state.settings.lock().unwrap() = settings;
    Ok(())
}

fn versions_in_use(state: &AppState) -> HashMap<String, String> {
    let mut versions = state.versions.clone();
    let selected = state.paths.selected();
    if let Some(v) = selected.php {
        versions.insert("php".into(), v);
    }
    if let Some(v) = selected.mariadb {
        versions.insert("mariadb".into(), v);
    }
    versions
}

#[derive(Serialize)]
struct VersionRow {
    version: String,
    note: Option<String>,
    bundled: bool,
    downloaded: bool,
    in_use: bool,
}

#[derive(Serialize)]
struct VersionList {
    rows: Vec<VersionRow>,
    error: Option<String>,
}

#[tauri::command]
async fn version_list(kind: Kind, state: State<'_, AppState>) -> Result<VersionList, String> {
    let fetched = versions::available(kind).await;
    let error = fetched
        .as_ref()
        .err()
        .map(|e| format!("Couldn't get the list of versions: {e}"));
    let releases = match fetched {
        Ok(list) => {
            state.releases.lock().unwrap().insert(kind, list.clone());
            list
        }
        Err(_) => state
            .releases
            .lock()
            .unwrap()
            .get(&kind)
            .cloned()
            .unwrap_or_default(),
    };

    let bundled = state
        .versions
        .get(kind.folder())
        .cloned()
        .unwrap_or_default();
    let in_use = versions_in_use(&state)
        .get(kind.folder())
        .cloned()
        .unwrap_or_default();
    let downloaded = versions::downloaded(&state.paths, kind);

    let mut all: Vec<String> = releases.iter().map(|r| r.version.clone()).collect();
    all.extend(downloaded.iter().cloned());
    all.push(bundled.clone());
    all.sort_by(|a, b| versions::compare(b, a));
    all.dedup();

    let rows = all
        .into_iter()
        .filter(|v| !v.is_empty())
        .map(|v| VersionRow {
            note: releases
                .iter()
                .find(|r| r.version == v)
                .and_then(|r| r.note.clone()),
            bundled: v == bundled,
            downloaded: downloaded.contains(&v),
            in_use: v == in_use,
            version: v,
        })
        .collect();
    Ok(VersionList { rows, error })
}

#[tauri::command]
async fn download_version(
    kind: Kind,
    version: String,
    on_progress: Channel<Progress>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let release = state
        .releases
        .lock()
        .unwrap()
        .get(&kind)
        .and_then(|list| list.iter().find(|r| r.version == version).cloned())
        .ok_or_else(|| format!("{version} isn't in the list of downloads."))?;
    versions::download(&state.paths, kind, &release, |downloaded, total| {
        let _ = on_progress.send(Progress { downloaded, total });
    })
    .await
}

/// After a PHP switch the panel restarts Apache. A MariaDB switch migrates the databases,
/// see `switch_mariadb`.
#[tauri::command]
async fn use_version(
    kind: Kind,
    version: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let bundled = state
        .versions
        .get(kind.folder())
        .cloned()
        .unwrap_or_default();
    let target = if version == bundled {
        None
    } else if versions::downloaded(&state.paths, kind).contains(&version) {
        Some(version)
    } else {
        return Err(format!("{version} isn't downloaded yet."));
    };
    match kind {
        Kind::Php => switch_php(&state, target),
        Kind::Mariadb => switch_mariadb(&state, target),
    }
}

fn switch_php(state: &AppState, target: Option<String>) -> Result<(), String> {
    let previous = state.paths.selected();
    state.paths.select(Selected {
        php: target.clone(),
        ..previous.clone()
    });
    let mut settings = state.settings.lock().unwrap().clone();
    if let Err(e) = config::check_php(&state.paths, &settings) {
        state.paths.select(previous);
        return Err(e);
    }
    settings.php_version = target;
    settings.save(&state.paths).map_err(cant_save)?;
    let _ = config::write_php_ini(&state.paths, &settings);
    if settings.php_in_path {
        let _ = terminal::write(&state.paths);
    }
    *state.settings.lock().unwrap() = settings;
    Ok(())
}

/// Each version has its own datadir, and an older MariaDB can't read a newer one's, so the
/// databases are moved over with a dump and restore into a fresh datadir. The old version's
/// datadir is never touched. If anything fails, the old version is selected again and
/// restarted if it was running.
fn switch_mariadb(state: &AppState, target: Option<String>) -> Result<(), String> {
    let _busy = state.backup.lock().unwrap();
    let mut settings = state.settings.lock().unwrap().clone();
    let paths = &state.paths;

    let was_running = state.services.lock().unwrap().is_running(Service::Mariadb);
    if !was_running {
        state
            .services
            .lock()
            .unwrap()
            .start(Service::Mariadb, paths, &settings)
            .map_err(|e| {
                format!(
                    "MariaDB has to run so its databases can move over.\n{}",
                    e.message
                )
            })?;
    }
    let moved = backup::create(paths).and_then(|c| c.require(|_| true));
    // If the dump failed, leave MariaDB running or stopped as it was.
    if moved.is_ok() || !was_running {
        state.services.lock().unwrap().stop(Service::Mariadb, paths);
    }
    let moved = moved?;

    let previous = paths.selected();
    paths.select(Selected {
        mariadb: target.clone(),
        ..previous.clone()
    });
    let data = paths.data();
    // A datadir left over from an earlier use of this version is stale. It gets moved
    // aside, not merged.
    let mut aside = None;
    // Becomes true once the datadir holds nothing but this switch's data. Only then is it
    // safe to delete on failure.
    let mut ours = false;
    let result = (|| -> Result<(), String> {
        if data.exists() {
            aside = Some(backup::set_aside_data(paths, "earlier")?);
        }
        ours = true;
        state
            .services
            .lock()
            .unwrap()
            .start(Service::Mariadb, paths, &settings)
            .map_err(|e| e.message)?;
        if let Some(name) = &moved {
            let dbs = backup::list(paths)
                .into_iter()
                .find(|b| &b.name == name)
                .map(|b| b.databases)
                .unwrap_or_default();
            for db in &dbs {
                backup::restore(paths, name, db)?;
            }
        }
        Ok(())
    })();

    if let Err(e) = result {
        let mut services = state.services.lock().unwrap();
        services.stop(Service::Mariadb, paths);
        if ours {
            let _ = std::fs::remove_dir_all(&data);
            if let Some(aside) = &aside {
                let _ = rename(aside, &data);
            }
        }
        paths.select(previous);
        if was_running {
            let _ = services.start(Service::Mariadb, paths, &settings);
        }
        return Err(e);
    }

    // Only the newest -earlier- copy is kept, otherwise repeated switches would fill the disk.
    if let Some(aside) = &aside {
        let earlier = format!(
            "{}-earlier-",
            data.file_name().unwrap_or_default().to_string_lossy()
        );
        for entry in std::fs::read_dir(data.parent().unwrap())
            .into_iter()
            .flatten()
            .flatten()
        {
            if entry.file_name().to_string_lossy().starts_with(&earlier) && entry.path() != *aside {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    backup::prune(paths);
    if !was_running {
        state.services.lock().unwrap().stop(Service::Mariadb, paths);
    }
    settings.mariadb_version = target;
    settings.save(paths).map_err(cant_save)?;
    state.settings.lock().unwrap().mariadb_version = settings.mariadb_version;
    Ok(())
}

#[tauri::command]
async fn remove_version(
    kind: Kind,
    version: String,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<(), String> {
    if versions_in_use(&state).get(kind.folder()) == Some(&version) {
        return Err(format!(
            "{version} is in use. Switch to another version first."
        ));
    }
    // The databases moved over when the user switched away, but user accounts and grants
    // didn't, and backups leave the mysql database out. So the datadirs go to the Recycle
    // Bin, after asking.
    let mut datadirs = Vec::new();
    if kind == Kind::Mariadb {
        let own = format!("mariadb-{version}");
        let earlier = format!("{own}-earlier-");
        for entry in fs::read_dir(state.paths.root.join("data"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == own || name.starts_with(&earlier) {
                datadirs.push(entry.path());
            }
        }
    }
    if !datadirs.is_empty() {
        use tauri_plugin_dialog::{MessageDialogButtons, MessageDialogKind};
        let remove = window
            .dialog()
            .message(format!(
                "MariaDB {version} keeps its own data folder, with the user accounts you added \
                 while you used it. It goes to the Recycle Bin along with the version."
            ))
            .title(format!("Remove MariaDB {version}?"))
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Remove".into(),
                "Cancel".into(),
            ))
            .parent(&window)
            .blocking_show();
        if !remove {
            return Ok(());
        }
        let owner = window.hwnd().map_or(std::ptr::null_mut(), |h| h.0);
        for dir in &datadirs {
            project::to_recycle_bin(dir, owner)?;
        }
    }
    versions::remove(&state.paths, kind, &version)
}

#[tauri::command]
async fn set_ports(
    http_port: u16,
    https_port: u16,
    db_port: u16,
    state: State<'_, AppState>,
) -> Result<(), String> {
    if http_port == 0 || db_port == 0 || https_port == 0 {
        return Err("Enter a port between 1 and 65535.".into());
    }
    if http_port == db_port || https_port == http_port || https_port == db_port {
        return Err("Apache, HTTPS and MariaDB need different ports.".into());
    }
    let (settings, old) = {
        let mut settings = state.settings.lock().unwrap();
        let old = settings.clone();
        settings.http_port = http_port;
        settings.https_port = https_port;
        settings.db_port = db_port;
        settings.save(&state.paths).map_err(cant_save)?;
        (settings.clone(), old)
    };
    follow_in_laravel(&state, &settings, &old);
    restart_apache_if_changed(&state, &settings, &old)
}

#[tauri::command]
async fn pick_folder(app: AppHandle, state: State<'_, AppState>) -> Result<Option<String>, String> {
    let picked = app
        .dialog()
        .file()
        .set_title("Choose your projects folder")
        .set_directory(state.www())
        .blocking_pick_folder();
    Ok(picked
        .and_then(|p| p.into_path().ok())
        .map(|p| p.display().to_string()))
}

fn new_project_dir(state: &AppState, name: &str) -> Result<PathBuf, String> {
    let name = &name.trim().to_ascii_lowercase();
    check_project_name(name)?;
    let dir = state.www().join(name);
    if dir.exists() {
        return Err(format!("There's already a project called {name}."));
    }
    Ok(dir)
}

/// A new project's name becomes its address, so it has to be a lowercase host name. With
/// capitals Apache's lowercased host and the real folder name differ, which mod_rewrite
/// answers with a 400. A name like my_blog opens at localhost/my_blog/, and WordPress, which
/// takes its address from the host alone, breaks there.
fn check_project_name(name: &str) -> Result<(), String> {
    if name.len() > 64 || name != name.to_ascii_lowercase() || !hosts::valid(name) {
        return Err("Use a-z, 0-9 and dashes. The name becomes the project's address.".into());
    }
    // Windows reserves the DOS device names, with or without an extension.
    let stem = name.split('.').next().unwrap_or_default();
    let reserved = ["con", "prn", "aux", "nul"].contains(&stem)
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        return Err(format!(
            "Windows keeps the name {name} for itself, pick another one."
        ));
    }
    Ok(())
}

#[tauri::command]
async fn new_project(name: String, state: State<'_, AppState>) -> Result<(), String> {
    let dir = new_project_dir(&state, &name)?;
    fs::create_dir_all(&dir).map_err(crate::io_text)?;
    fs::write(
        dir.join("index.php"),
        include_str!("../templates/project.php"),
    )
    .map_err(crate::io_text)?;

    let settings = state.settings.lock().unwrap().clone();
    let _ = sync_hosts(&state, &settings);
    Ok(())
}

/// The name comes from the panel and must stay a direct child of www, hence the checks
/// for separators and `..`.
fn project_dir(state: &AppState, name: &str) -> Result<PathBuf, String> {
    let dir = state.www().join(name);
    if name.is_empty() || name.contains(['/', '\\', ':']) || name.starts_with('.') || !dir.is_dir()
    {
        return Err(format!("There's no project called {name}."));
    }
    Ok(dir)
}

#[derive(Serialize)]
struct ProjectInfo {
    /// None when the config names no MySQL database or uses another server.
    database: Option<String>,
    /// Other projects whose config names the same database.
    database_users: Vec<String>,
    /// A copy would keep using the same database.
    shares_database: bool,
    copy_name: String,
}

#[tauri::command]
async fn project_info(name: String, state: State<'_, AppState>) -> Result<ProjectInfo, String> {
    let dir = project_dir(&state, &name)?;
    let www = state.www();
    let base = name.to_ascii_lowercase().replace(['_', ' '], "-");
    let mut copy_name = format!("{base}-copy");
    let mut n = 2;
    while www.join(&copy_name).exists() {
        copy_name = format!("{base}-copy-{n}");
        n += 1;
    }
    let db_port = state.settings.lock().unwrap().db_port;
    let database = project::database(&dir).filter(|_| project::uses_this_server(&dir, db_port));
    Ok(ProjectInfo {
        database_users: database
            .as_deref()
            .map(|db| project::database_users(&www, db, &name))
            .unwrap_or_default(),
        database,
        shares_database: project::shared_database(&dir, db_port),
        copy_name,
    })
}

#[tauri::command]
async fn copy_project(name: String, to: String, state: State<'_, AppState>) -> Result<(), String> {
    let from = project_dir(&state, &name)?;
    let dir = new_project_dir(&state, &to)?;
    if project::database(&from).is_some() {
        mariadb_running(&state)?;
    }
    let settings = state.settings.lock().unwrap().clone();
    let url = project_url(&to, tld(&settings, &state), &settings);
    {
        let _busy = state.backup.lock().unwrap();
        project::copy(&state.paths, &from, &dir, &url, settings.db_port)?;
    }
    let _ = sync_hosts(&state, &settings);
    Ok(())
}

#[tauri::command]
async fn remove_project(
    name: String,
    with_database: bool,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let dir = project_dir(&state, &name)?;
    let owner = window.hwnd().map_or(std::ptr::null_mut(), |h| h.0);
    let db_port = state.settings.lock().unwrap().db_port;
    let db = project::database(&dir)
        .filter(|_| with_database && project::uses_this_server(&dir, db_port));
    if let Some(db) = &db {
        let users = project::database_users(&state.www(), db, &name);
        if !users.is_empty() {
            return Err(format!(
                "{db} is also used by {}, so it can't be deleted with {name}.",
                users.join(", ")
            ));
        }
    }
    {
        let _busy = state.backup.lock().unwrap();
        if db.is_some() {
            mariadb_running(&state)?;
            backup::create(&state.paths)?.require(|d| db.as_deref() == Some(d))?;
            backup::prune(&state.paths);
        }
        // Move the folder first. If a file in it is locked, this fails before the database
        // is dropped.
        project::to_recycle_bin(&dir, owner)?;
        if let Some(db) = &db {
            project::remove_database(&state.paths, db)?;
        }
    }
    let unshared = {
        let mut settings = state.settings.lock().unwrap();
        if settings.shared.remove(&name).is_some() {
            settings.save(&state.paths).map_err(cant_save)?;
            Some(settings.clone())
        } else {
            None
        }
    };
    match unshared {
        Some(settings) => restart_apache(&state, &settings),
        None => Ok(()),
    }
}

/// Returns the installer page. MariaDB has to be running already, which the panel
/// makes sure of by starting the servers first.
#[tauri::command]
async fn new_app(
    name: String,
    app: starters::App,
    on_progress: Channel<Progress>,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let dir = new_project_dir(&state, &name)?;
    let settings = state.settings.lock().unwrap().clone();
    let site = starters::Site {
        url: project_url(&name, tld(&settings, &state), &settings),
        db_port: settings.db_port,
    };
    let page = starters::install(&state.paths, app, &dir, &site, |downloaded, total| {
        let _ = on_progress.send(Progress { downloaded, total });
    })
    .await?;
    let _ = sync_hosts(&state, &settings);
    Ok(page)
}

#[tauri::command]
async fn open(target: String, app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let base = state.base_url();
    let paths = &state.paths;
    let opener = app.opener();

    let url = |path: &str| {
        opener
            .open_url(format!("{base}/{path}"), None::<&str>)
            .map_err(|e| e.to_string())
    };
    let file = |p: &Path| {
        if !p.exists() {
            return Err("Nothing has been logged yet.".to_string());
        }
        opener
            .open_path(p.display().to_string(), None::<&str>)
            .map_err(|e| e.to_string())
    };

    // A link clicked inside a Mailpit message. Mail is untrusted, so only http(s) opens.
    if let Some(link) = target.strip_prefix("link:") {
        if !mail::is_web_link(link) {
            return Err("Only web links open from here.".into());
        }
        return opener
            .open_url(link, None::<&str>)
            .map_err(|e| e.to_string());
    }

    if let Some(name) = target.strip_prefix("project:") {
        let (name, page) = name.split_once('/').unwrap_or((name, ""));
        let settings = state.settings.lock().unwrap().clone();
        let mut tld = tld(&settings, &state);
        // A folder added while the app runs has no hosts entry yet. After an explicit click
        // a UAC prompt is acceptable; if the user declines, fall back to .localhost.
        if tld == "test"
            && hosts::valid(name)
            && !hosts::names().contains(&name.to_lowercase())
            && sync_hosts(&state, &settings).is_err()
        {
            tld = "localhost";
        }
        restart_for(&state, &settings, &[name.to_string()])?;
        return opener
            .open_url(
                format!("{}{page}", project_url(name, tld, &settings)),
                None::<&str>,
            )
            .map_err(|e| e.to_string());
    }
    match target.as_str() {
        "site" => url(""),
        "releases" => opener
            .open_url(RELEASES_URL, None::<&str>)
            .map_err(|e| e.to_string()),
        "phpmyadmin" => url("phpmyadmin/"),
        "mail" => mail_ready(&state).and_then(|()| {
            opener
                .open_url(mail::inbox_url(), None::<&str>)
                .map_err(|e| e.to_string())
        }),
        "adminer" => url("adminer/?username=root"),
        "www" => file(&state.www()),
        "root" => file(&paths.root),
        "conf" => file(&paths.conf()),
        "php.d" => file(&paths.conf().join("php.d")),
        "backups" => {
            fs::create_dir_all(backup::dir(paths)).map_err(crate::io_text)?;
            file(&backup::dir(paths))
        }
        "log:apache" => file(&paths.logs().join("apache_error.log")),
        "log:mariadb" => file(&paths.logs().join("mariadb_error.log")),
        _ => Err(format!("unknown target: {target}")),
    }
}

#[tauri::command]
async fn backups(state: State<'_, AppState>) -> Result<Vec<backup::Backup>, String> {
    Ok(backup::list(&state.paths))
}

fn mariadb_running(state: &AppState) -> Result<(), String> {
    if state.services.lock().unwrap().is_running(Service::Mariadb) {
        Ok(())
    } else {
        Err("Start MariaDB first.".into())
    }
}

#[tauri::command]
/// Returns what went wrong when some of it couldn't be backed up.
async fn back_up_now(state: State<'_, AppState>) -> Result<Option<String>, String> {
    mariadb_running(&state)?;
    let _busy = state.backup.lock().unwrap();
    let created = backup::create(&state.paths)?;
    if created.name.is_none() {
        return Err(created
            .problem()
            .unwrap_or_else(|| "There are no databases to back up yet.".into()));
    }
    backup::prune(&state.paths);
    let problem = created.problem();
    *state.backup_error.lock().unwrap() = problem.clone();
    Ok(problem)
}

#[tauri::command]
async fn restore_backup(
    name: String,
    db: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    mariadb_running(&state)?;
    let _busy = state.backup.lock().unwrap();
    let dbs = match db {
        Some(db) => vec![db],
        None => backup::list(&state.paths)
            .into_iter()
            .find(|b| b.name == name)
            .map(|b| b.databases)
            .unwrap_or_default(),
    };
    backup::create(&state.paths)?.require(|d| dbs.iter().any(|db| db == d))?;
    for db in &dbs {
        backup::restore(&state.paths, &name, db)?;
    }
    Ok(())
}

#[tauri::command]
async fn list_databases(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    mariadb_running(&state)?;
    backup::databases(&state.paths)
}

#[derive(Serialize)]
struct SqlFile {
    path: String,
    name: String,
    size: u64,
}

#[tauri::command]
async fn pick_sql(app: AppHandle) -> Result<Option<SqlFile>, String> {
    let picked = app
        .dialog()
        .file()
        .set_title("Choose a .sql file to import")
        .add_filter("SQL", &["sql"])
        .blocking_pick_file();
    let Some(path) = picked.and_then(|p| p.into_path().ok()) else {
        return Ok(None);
    };
    let size = fs::metadata(&path).map_err(crate::io_text)?.len();
    Ok(Some(SqlFile {
        name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        path: path.display().to_string(),
        size,
    }))
}

#[tauri::command]
async fn import_sql(
    path: String,
    db: String,
    on_progress: Channel<Progress>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    mariadb_running(&state)?;
    let db = db.trim();
    if !backup::valid_name(db) {
        return Err("Use letters, numbers, dashes or underscores for the database name.".into());
    }
    let _busy = state.backup.lock().unwrap();
    // Back up even when the target database is new. Dumps often carry USE or DROP
    // statements that hit existing databases.
    backup::create(&state.paths)?.require(|_| true)?;
    backup::prune(&state.paths);
    backup::import(&state.paths, Path::new(&path), db, |sent, total| {
        let _ = on_progress.send(Progress {
            downloaded: sent,
            total: Some(total),
        });
    })
}

/// For when MariaDB won't start on its current datadir.
#[tauri::command]
async fn recover_database(state: State<'_, AppState>) -> Result<String, StartError> {
    let fail = |message: String| StartError::new(Service::Mariadb, message);
    let _busy = state.backup.lock().unwrap();
    let (name, label) = backup::newest(&state.paths)
        .ok_or_else(|| fail("There is no backup to restore.".into()))?;
    let settings = state.settings.lock().unwrap().clone();
    // Missing binaries aren't a datadir problem. Leave the data where it is.
    if let Some(e) = service::mariadb_missing(&state.paths) {
        return Err(e);
    }

    let mut services = state.services.lock().unwrap();
    services.stop(Service::Mariadb, &state.paths);
    let aside = backup::start_on_new_data(&state.paths, &mut services, &settings).map_err(fail)?;
    drop(services);

    let dbs = backup::list(&state.paths)
        .into_iter()
        .find(|b| b.name == name)
        .map(|b| b.databases)
        .unwrap_or_default();
    for db in &dbs {
        backup::restore(&state.paths, &name, db)
            .map_err(|e| fail(format!("{e}\nThe old data is in {}.", aside.display())))?;
    }
    Ok(format!(
        "MariaDB is running again with the backup from {label}. The old data is in {}.",
        aside.display()
    ))
}

/// The certificate's SANs and the project vhosts are generated when Apache starts, so a
/// folder added since then needs a restart. Returns the folders Apache was restarted for.
fn restart_for(
    state: &AppState,
    settings: &Settings,
    names: &[String],
) -> Result<Vec<String>, String> {
    let www = settings.www(&state.paths);
    let candidates: Vec<(&String, bool)> = names
        .iter()
        .filter(|name| hosts::valid(name))
        .map(|name| (name, settings.https && !ssl::covers(&state.paths, name)))
        .filter(|(name, uncovered)| *uncovered || config::own_vhost(&www, name))
        .collect();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let mut services = state.services.lock().unwrap();
    if !services.is_running(Service::Apache) {
        return Ok(Vec::new());
    }
    let stale: Vec<String> = candidates
        .into_iter()
        .filter(|(name, uncovered)| *uncovered || !services.has_vhost(name))
        .map(|(name, _)| name.clone())
        .collect();
    if !stale.is_empty() {
        services.stop(Service::Apache, &state.paths);
        services
            .start(Service::Apache, &state.paths, settings)
            .map_err(|e| e.message)?;
    }
    Ok(stale)
}

/// Opening a project from the panel restarts Apache for a new folder, but its address can
/// also come from a bookmark or an editor. Until a restart, a folder with capitals gets a
/// 400 and a Laravel app its project root instead of public.
fn watch_new_projects(app: AppHandle) {
    // A folder that still looks new after its restart, such as one the certificate can't
    // cover, mustn't restart Apache every round.
    let mut tried: Vec<String> = Vec::new();
    loop {
        thread::sleep(Duration::from_secs(2));
        let state = app.state::<AppState>();
        if !state.services.lock().unwrap().is_running(Service::Apache) {
            continue;
        }
        let settings = state.settings.lock().unwrap().clone();
        let names = projects(&settings.www(&state.paths));
        tried.retain(|name| names.contains(name));
        let new: Vec<String> = names.into_iter().filter(|n| !tried.contains(n)).collect();
        // A failed restart leaves Apache stopped, as the panel shows. Starting it again
        // reports the error.
        if let Ok(restarted) = restart_for(&state, &settings, &new) {
            tried.extend(restarted);
        }
    }
}

fn daily_backups(app: AppHandle) {
    let mut last_try: Option<Instant> = None;
    loop {
        thread::sleep(Duration::from_secs(60));
        // Try at most once an hour. Otherwise a failing backup, or a server with no
        // databases yet, would be retried every minute.
        if last_try.is_some_and(|t| t.elapsed() < Duration::from_secs(60 * 60)) {
            continue;
        }
        let state = app.state::<AppState>();
        if !state.services.lock().unwrap().is_running(Service::Mariadb)
            || !backup::due(&state.paths)
        {
            continue;
        }
        let _busy = state.backup.lock().unwrap();
        last_try = Some(Instant::now());
        let problem = match backup::create(&state.paths) {
            Ok(created) => {
                if created.name.is_some() {
                    backup::prune(&state.paths);
                }
                created.problem()
            }
            Err(e) => Some(e),
        };
        *state.backup_error.lock().unwrap() = problem;
    }
}

#[derive(Serialize)]
struct UpdateInfo {
    version: String,
    notes: Option<String>,
    ready: bool,
}

/// The panel ignores errors from this, such as being offline or no release existing yet.
#[tauri::command]
async fn check_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<UpdateInfo>, String> {
    let update = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?;
    let downloaded = state.downloaded.lock().unwrap();
    let ready_version = downloaded.as_ref().map(|(u, _)| u.version.clone());
    Ok(update.map(|u| UpdateInfo {
        ready: ready_version.as_ref() == Some(&u.version),
        version: u.version,
        notes: u.body,
    }))
}

/// Progress in bytes, for imports as well as downloads. `total` is None when the size
/// isn't known.
#[derive(Clone, Serialize)]
struct Progress {
    downloaded: u64,
    total: Option<u64>,
}

#[tauri::command]
async fn download_update(
    on_progress: Channel<Progress>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let update = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| format!("Couldn't check for updates: {e}"))?
        .ok_or("ZenLocal is already up to date.")?;

    let mut downloaded = 0;
    let mut sent = 0;
    let on_chunk = |len: usize, total: Option<u64>| {
        downloaded += len as u64;
        // Throttled so the channel doesn't get a message for every chunk.
        let step = total.map_or(512 * 1024, |t| (t / 100).max(1));
        if downloaded - sent >= step || Some(downloaded) == total {
            sent = downloaded;
            let _ = on_progress.send(Progress { downloaded, total });
        }
    };
    let bytes = update.download(on_chunk, || {}).await.map_err(|e| {
        format!(
            "Couldn't download the update: {}",
            e.to_string().replace('`', "")
        )
    })?;
    *state.downloaded.lock().unwrap() = Some((update, bytes));
    Ok(())
}

// Has to be async. Sync commands run on the main thread, and stop_all blocks.
#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        install_downloaded(&app)?;
        app.restart()
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Starting the installer ends this process. An error means it didn't start: the servers
/// run as before and the update is still downloaded.
fn install_downloaded(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    // A backup, restore, import or copy finishes first. Poisoning only means one panicked.
    let _busy = state.backup.lock();
    // The installer overwrites everything in the stack folder, and Windows locks the files
    // of programs running from it.
    let others = procs::others_in_stack(&state.paths);
    if !others.is_empty() {
        let list: Vec<String> = others
            .iter()
            .map(|(pid, name)| format!("{name} (PID {pid})"))
            .collect();
        return Err(format!(
            "Close {} first: the update can't replace ZenLocal's files while they are in use. \
             Usually that is PHP, Composer or MariaDB running in a terminal.",
            list.join(", ")
        ));
    }
    let (update, bytes) = state
        .downloaded
        .lock()
        .unwrap()
        .take()
        .ok_or("The update isn't downloaded yet.")?;

    let was_running: Vec<Service> = {
        let mut services = state.services.lock().unwrap();
        let running = [Service::Mariadb, Service::Apache]
            .into_iter()
            .filter(|&svc| services.is_running(svc))
            .collect();
        services.stop_all(&state.paths);
        running
    };
    let Err(e) = update.install(&bytes) else {
        return Ok(());
    };

    let settings = state.settings.lock().unwrap().clone();
    let mut services = state.services.lock().unwrap();
    for svc in was_running {
        let _ = services.start(svc, &state.paths, &settings);
    }
    drop(services);
    *state.downloaded.lock().unwrap() = Some((update, bytes));
    Err(format!("Couldn't start the installer: {e}"))
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open ZenLocal", true, None::<&str>)?;
    let site = MenuItem::with_id(app, "site", "Open localhost", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit ZenLocal", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&open, &site, &PredefinedMenuItem::separator(app)?, &quit],
    )?;

    TrayIconBuilder::with_id("main")
        .icon(app.default_window_icon().unwrap().clone())
        .tooltip("ZenLocal")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_window(app),
            "site" => {
                let url = format!("{}/", app.state::<AppState>().base_url());
                let _ = app.opener().open_url(url, None::<&str>);
            }
            // The RunEvent::Exit handler stops the servers.
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

const UNINSTALL_ARG: &str = "--uninstall";

fn message_box(text: &str, icon: u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_OK};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(text).as_ptr(),
            wide("ZenLocal").as_ptr(),
            MB_OK | icon,
        );
    }
}

/// Startup errors get a message box because a windows-subsystem app has no console.
fn couldnt_start(error: &str) -> ! {
    use windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR;
    message_box(
        &format!(
            "ZenLocal couldn't start.\n\n{error}\n\nIt keeps its servers and projects in \
             C:\\ZenLocal. Check that this folder can be created and written to."
        ),
        MB_ICONERROR,
    );
    std::process::exit(1);
}

/// Errors go to `couldnt_start`. Returned from the setup hook, they would make Tauri panic,
/// and without a console nobody would see the message.
fn open_app(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(r"C:\ZenLocal");
    // acl::restrict leaves other accounts out, and each piece below would fail on its own
    // with a message that doesn't say why. An administrator could get in, but would take
    // the folder from the account it belongs to.
    if fs::read_dir(&root).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
        || acl::limited_to_another_account(&root)
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR;
        message_box(
            "C:\\ZenLocal belongs to another Windows account on this PC, and only that \
             account can open it.\n\nZenLocal keeps its servers, projects and databases \
             there, so it works for one account per PC. Sign in with that account to use it.",
            MB_ICONERROR,
        );
        std::process::exit(1);
    }
    // On a thread because the first run after an update re-ACLs every file under www.
    let locked = root.clone();
    std::thread::spawn(move || {
        if let Err(e) = acl::restrict(&locked) {
            use windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONWARNING;
            message_box(
                &format!(
                    "ZenLocal couldn't limit C:\\ZenLocal to your Windows account: {}\n\n\
                     Other accounts on this PC can change the files in it, and code they \
                     put there runs as you. This happens when the folder was made by \
                     another account or by a program run as administrator.",
                    io_text(e)
                ),
                MB_ICONWARNING,
            );
        }
    });
    let stack = config::ascii_stack(app.path().resource_dir()?.join("stack"), &root);
    let paths = Paths::new(stack, root);
    let (mut settings, unreadable) = Settings::load(&paths);
    if let Some(message) = unreadable {
        std::thread::spawn(move || {
            message_box(
                &message,
                windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONWARNING,
            )
        });
    }
    // A missing downloaded PHP falls back to the bundled one. MariaDB doesn't, because the
    // bundled datadir is stale and its backups would rotate out the real ones. It reports
    // the missing files when started instead.
    if settings
        .php_version
        .as_ref()
        .is_some_and(|v| !versions::downloaded(&paths, Kind::Php).contains(v))
    {
        settings.php_version = None;
    }
    // If the root CA is gone from the Windows store (uninstalled or removed by hand),
    // turn HTTPS off rather than serve certificate warnings.
    if settings.https && !ssl::trusted(&paths) {
        settings.https = false;
        let _ = settings.save(&paths);
    }
    terminal::trust_in_node(&ssl::ca_cert(&paths), settings.https);
    paths.select(Selected {
        php: settings.php_version.clone(),
        mariadb: settings.mariadb_version.clone(),
    });
    // Servers orphaned by a killed instance would still hold the ports.
    procs::stop_leftovers(&paths);
    // The panel's folder buttons need www and the rest before any server has started.
    config::prepare(&paths, &settings, true)?;
    // The launchers in bin are written up front as well. If the bin dir was taken out of
    // PATH outside ZenLocal, the setting is turned off instead.
    if settings.php_in_path {
        if terminal::in_path(&paths) {
            let _ = terminal::write(&paths);
        } else {
            settings.php_in_path = false;
            let _ = settings.save(&paths);
        }
    }
    if settings.node && !node::installed(&paths).is_some_and(|d| terminal::has(&d)) {
        settings.node = false;
        let _ = settings.save(&paths);
    }

    let versions = fs::read_to_string(paths.stack.join("versions.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    app.manage(AppState {
        paths,
        versions,
        settings: Mutex::new(settings),
        services: Mutex::new(Services::default()),
        backup: Mutex::new(()),
        backup_error: Mutex::new(None),
        hosts_declined: AtomicBool::new(false),
        downloaded: Mutex::new(None),
        releases: Mutex::default(),
    });

    let handle = app.handle().clone();
    thread::spawn(move || daily_backups(handle));
    let handle = app.handle().clone();
    thread::spawn(move || watch_new_projects(handle));

    build_tray(app)?;
    if !std::env::args().any(|a| a == MINIMIZED_ARG) {
        show_window(app.handle());
    }
    Ok(())
}

pub fn run() {
    // The servers inherit this. Without it a missing DLL, usually the Visual C++ runtime,
    // opens a system dialog and the server waits on it instead of exiting, so the start
    // looks fine and the panel can't say what went wrong.
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::SetErrorMode(
            windows_sys::Win32::System::Diagnostics::Debug::SEM_FAILCRITICALERRORS,
        );
    }
    // hosts::sync relaunches the exe elevated with this argument to write the hosts file.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(hosts::WRITE_ARG) {
        let code = match hosts::write(&args[2..]) {
            Ok(()) => 0,
            Err(_) => 1,
        };
        std::process::exit(code);
    }
    // Run by the NSIS uninstall hook, which updates don't trigger. Reverts PATH and
    // NODE_EXTRA_CA_CERTS.
    if args.get(1).map(String::as_str) == Some(UNINSTALL_ARG) {
        let paths = Paths::new(PathBuf::new(), PathBuf::from(r"C:\ZenLocal"));
        let _ = terminal::remove_from_path(&paths);
        let _ = fs::remove_dir_all(terminal::bin(&paths));
        if let Some(dir) = node::installed(&paths) {
            let _ = terminal::remove(&dir);
        }
        terminal::trust_in_node(&ssl::ca_cert(&paths), false);
        // "Also delete C:\ZenLocal" was ticked, so drop the hosts entries too. That needs UAC,
        // and if the user declines, the entries stay.
        if args.get(2).map(String::as_str) == Some("--everything") {
            let _ = hosts::sync(&[]);
        }
        return;
    }

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            show_window(app);
        }))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![MINIMIZED_ARG]),
        ))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| open_app(app).or_else(|e| couldnt_start(&e.to_string())))
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            status,
            share_project,
            share_blocked,
            allow_sharing,
            unshare_project,
            start,
            stop,
            get_options,
            save_options,
            php_options,
            save_php,
            version_list,
            download_version,
            use_version,
            remove_version,
            set_ports,
            pick_folder,
            new_project,
            new_app,
            open,
            check_update,
            download_update,
            install_update,
            backups,
            back_up_now,
            restore_backup,
            list_databases,
            project_info,
            copy_project,
            remove_project,
            pick_sql,
            import_sql,
            recover_database,
            allow_test_domains,
            mail_list,
            mail_message,
            mail_delete_all
        ])
        .build(tauri::generate_context!())
        .expect("error while building ZenLocal");

    app.run(|app, event| {
        if let RunEvent::Exit = event {
            let state = app.state::<AppState>();
            // Wait for a running backup, restore, import or copy to finish before stopping MariaDB.
            let _busy = state.backup.lock();
            state.services.lock().unwrap().stop_all(&state.paths);
        }
    });
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn project_names_are_host_names() {
        for name in ["blog", "my-shop", "my.shop", "shop2"] {
            assert_eq!(super::check_project_name(name), Ok(()), "{name}");
        }
        let too_long = "a".repeat(65);
        for name in [
            "my_blog", "My-Shop", "a..b", "-shop", "shop.", "dükkan", "my shop", &too_long,
        ] {
            assert!(super::check_project_name(name).is_err(), "{name}");
        }
        assert!(super::check_project_name("nul.txt")
            .unwrap_err()
            .contains("Windows"));
    }

    // Holds an exclusive handle inside the folder, the way Defender does right after an unpack.
    #[test]
    fn rename_waits_for_a_held_folder() {
        let root = std::env::temp_dir().join("zenlocal-rename-test");
        let _ = std::fs::remove_dir_all(&root);
        let from = root.join("unpacked");
        std::fs::create_dir_all(&from).unwrap();
        let held = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .share_mode(0)
            .open(from.join("php.exe"))
            .unwrap();
        assert!(std::fs::rename(&from, root.join("plain")).is_err());

        let letting_go = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(600));
            drop(held);
        });
        super::rename(&from, &root.join("8.5.13")).unwrap();
        letting_go.join().unwrap();
        assert!(root.join("8.5.13").join("php.exe").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "needs Apache and PHP from `npm run fetch-stack`"]
    fn folders_added_while_apache_runs_get_their_vhost() {
        use super::*;
        use crate::service::tests::get;

        let root = std::env::temp_dir().join("zenlocal-added");
        let _ = fs::remove_dir_all(&root);
        let www = root.join("www");
        fs::create_dir_all(&www).unwrap();
        let paths = Paths::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack"),
            root.clone(),
        );
        // Opcache's shared memory clashes with the PHP of a running ZenLocal.
        fs::create_dir_all(paths.conf().join("php.d")).unwrap();
        fs::write(
            paths.conf().join("php.d").join("test.ini"),
            "opcache.enable = 0\n",
        )
        .unwrap();
        let settings = Settings {
            http_port: 8088,
            ..Default::default()
        };
        let state = AppState {
            paths,
            versions: HashMap::new(),
            settings: Mutex::new(settings.clone()),
            services: Mutex::new(Services::default()),
            backup: Mutex::new(()),
            backup_error: Mutex::new(None),
            hosts_declined: AtomicBool::new(false),
            downloaded: Mutex::new(None),
            releases: Mutex::default(),
        };
        state
            .services
            .lock()
            .unwrap()
            .start(Service::Apache, &state.paths, &settings)
            .unwrap();

        let front =
            "RewriteEngine On\nRewriteCond %{REQUEST_FILENAME} !-f\nRewriteRule ^ index.php [L]\n";
        fs::create_dir_all(www.join("ShopApi")).unwrap();
        fs::write(www.join("ShopApi").join(".htaccess"), front).unwrap();
        fs::write(
            www.join("ShopApi").join("index.php"),
            "<?php echo 'ShopApi route ', $_SERVER['REQUEST_URI'];",
        )
        .unwrap();
        fs::create_dir_all(www.join("shop").join("public")).unwrap();
        fs::write(
            www.join("shop").join("public").join("index.php"),
            "<?php echo 'from public';",
        )
        .unwrap();
        fs::create_dir_all(www.join("blog")).unwrap();
        fs::write(www.join("blog").join("index.php"), "<?php echo 'blog';").unwrap();

        let before = get(8088, "shopapi.localhost", "/products/1");
        let names = projects(&www);
        let first = restart_for(&state, &settings, &names);
        let after = get(8088, "shopapi.localhost", "/products/1");
        let shop = get(8088, "shop.localhost", "/");
        let second = restart_for(&state, &settings, &names);
        state.services.lock().unwrap().stop_all(&state.paths);

        assert!(before.starts_with("HTTP/1.1 400"), "{before}");
        assert_eq!(first, Ok(vec!["shop".to_string(), "ShopApi".to_string()]));
        assert!(after.contains("ShopApi route /products/1"), "{after}");
        assert!(shop.contains("from public"), "{shop}");
        // Both have their vhosts now, so Apache isn't restarted again.
        assert_eq!(second, Ok(Vec::new()));
        let _ = fs::remove_dir_all(&root);
    }
}
