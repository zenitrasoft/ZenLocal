use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::{Paths, Settings};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    Apache,
    Mariadb,
}

impl Service {
    pub fn parse(name: &str) -> Result<Service, String> {
        match name {
            "apache" => Ok(Service::Apache),
            "mariadb" => Ok(Service::Mariadb),
            _ => Err(format!("unknown service: {name}")),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Service::Apache => "Apache",
            Service::Mariadb => "MariaDB",
        }
    }

    fn spare_ports(self) -> &'static [u16] {
        match self {
            Service::Apache => &[8080, 8000, 8081, 8888],
            Service::Mariadb => &[3307, 3308, 3309],
        }
    }
}

#[derive(Debug, Serialize)]
pub struct StartError {
    pub service: Service,
    pub message: String,
    pub port: Option<u16>,
    pub free_port: Option<u16>,
    /// The selected MariaDB's files are gone. A re-download fixes that, a restore doesn't.
    pub missing: bool,
}

impl StartError {
    pub fn new(service: Service, message: impl Into<String>) -> Self {
        StartError {
            service,
            message: message.into(),
            port: None,
            free_port: None,
            missing: false,
        }
    }
}

/// mariadbd.exe can go missing if someone deletes it or antivirus quarantines it.
pub fn mariadb_missing(paths: &Paths) -> Option<StartError> {
    if paths.mariadb().join("bin").join("mariadbd.exe").exists() {
        return None;
    }
    Some(StartError {
        missing: true,
        ..StartError::new(
            Service::Mariadb,
            format!(
                "MariaDB's files are missing from {}. Download that version again in MariaDB versions, your databases are still there.",
                paths.mariadb().display()
            ),
        )
    })
}

#[derive(Default)]
pub struct Services {
    running: HashMap<Service, Child>,
    crashed: HashSet<Service>,
    exit_codes: HashMap<Service, i32>,
    /// The projects the running Apache gives a vhost of their own.
    vhosts: Vec<String>,
    mailpit: Option<Child>,
    /// Why Mailpit isn't running alongside Apache.
    mail_problem: Option<String>,
}

impl Services {
    pub fn is_running(&mut self, svc: Service) -> bool {
        match self.running.get_mut(&svc) {
            Some(child) => match child.try_wait() {
                Ok(None) => true,
                status => {
                    if let Some(code) = status.ok().flatten().and_then(|s| s.code()) {
                        self.exit_codes.insert(svc, code);
                    }
                    self.running.remove(&svc);
                    self.crashed.insert(svc);
                    false
                }
            },
            None => false,
        }
    }

    /// Exact, since the vhost names the folder as it was spelled when Apache started.
    pub fn has_vhost(&self, project: &str) -> bool {
        self.vhosts.iter().any(|p| p == project)
    }

    pub fn crashed(&self, svc: Service) -> bool {
        self.crashed.contains(&svc)
    }

    pub fn start(
        &mut self,
        svc: Service,
        paths: &Paths,
        settings: &Settings,
    ) -> Result<(), StartError> {
        if self.is_running(svc) {
            return Ok(());
        }
        self.crashed.remove(&svc);

        let ports: &[(u16, &[u16])] = match svc {
            Service::Apache if settings.https => &[
                (settings.http_port, svc.spare_ports()),
                (settings.https_port, &[8443, 4443, 9443]),
            ],
            Service::Apache => &[(settings.http_port, svc.spare_ports())],
            Service::Mariadb => &[(settings.db_port, svc.spare_ports())],
        };
        for &(port, spare) in ports {
            let Some(owner) = port_owner(port) else {
                continue;
            };
            let taken = [settings.http_port, settings.https_port, settings.db_port];
            let free_port = spare
                .iter()
                .copied()
                .find(|p| !taken.contains(p) && port_owner(*p).is_none());
            return Err(StartError {
                service: svc,
                message: format!(
                    "{} can't start. Port {port} is used by {owner}.",
                    svc.label()
                ),
                port: Some(port),
                free_port,
                missing: false,
            });
        }

        if svc == Service::Mariadb {
            if let Some(e) = mariadb_missing(paths) {
                return Err(e);
            }
        }
        // A shared project whose port has been taken in the meantime is left out, rather
        // than failing the whole start.
        let mut settings = settings.clone();
        if svc == Service::Apache {
            settings
                .shared
                .retain(|_, port| port_owner(*port).is_none());
        }
        let site_cert = svc == Service::Apache || !self.is_running(Service::Apache);
        crate::config::prepare(paths, &settings, site_cert)
            .map_err(|e| StartError::new(svc, crate::io_text(e)))?;
        if svc == Service::Apache {
            self.vhosts = crate::config::own_vhost_projects(&settings.www(paths));
        }

        let child = match svc {
            Service::Apache => start_apache(paths),
            Service::Mariadb => start_mariadb(paths),
        }
        .map_err(|e| StartError::new(svc, e))?;
        crate::procs::tie(&child);
        self.exit_codes.remove(&svc);
        self.running.insert(svc, child);

        // A config error usually makes the server exit within 1.5 s. Catching that here
        // lets the error carry the tail of the log.
        let deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < deadline {
            if !self.is_running(svc) {
                self.crashed.remove(&svc);
                return Err(stopped_right_away(svc, paths, self.exit_codes.remove(&svc)));
            }
            thread::sleep(Duration::from_millis(100));
        }
        // Don't return until logins work. InnoDB crash recovery can take a while, and
        // callers such as restore and create database need a server that answers.
        if svc == Service::Mariadb {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !mariadb_answers(paths) && Instant::now() < deadline {
                if !self.is_running(svc) {
                    self.crashed.remove(&svc);
                    return Err(stopped_right_away(svc, paths, self.exit_codes.remove(&svc)));
                }
                thread::sleep(Duration::from_millis(200));
            }
        }
        if svc == Service::Apache && self.mailpit.is_none() {
            match crate::mail::start(paths) {
                Ok(mailpit) => (self.mailpit, self.mail_problem) = (mailpit, None),
                Err(e) => self.mail_problem = Some(e),
            }
        }
        Ok(())
    }

    pub fn mail_problem(&self) -> Option<&str> {
        self.mail_problem.as_deref()
    }

    pub fn stop(&mut self, svc: Service, paths: &Paths) {
        self.crashed.remove(&svc);
        if svc == Service::Apache {
            self.mail_problem = None;
            if let Some(mut mailpit) = self.mailpit.take() {
                let _ = mailpit.kill();
                let _ = mailpit.wait();
            }
        }
        let Some(mut child) = self.running.remove(&svc) else {
            return;
        };

        if svc == Service::Mariadb {
            shut_down_mariadb(paths);
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = child.try_wait() {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }

        // /T because Apache's worker is a child process and has to go too.
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        let _ = child.wait();

        if svc == Service::Apache {
            let _ = fs::remove_file(paths.logs().join("httpd.pid"));
        }
    }

    pub fn stop_all(&mut self, paths: &Paths) {
        self.stop(Service::Apache, paths);
        self.stop(Service::Mariadb, paths);
    }
}

/// Apache and PHP need the Visual C++ runtime, which isn't part of Windows. When it is
/// missing, or older than the one they were built with, the loader ends them with one of
/// these codes before they can log anything.
pub fn runtime_missing(program: &str, code: Option<i32>) -> Option<String> {
    use windows_sys::Win32::Foundation::{STATUS_DLL_NOT_FOUND, STATUS_ENTRYPOINT_NOT_FOUND};
    matches!(
        code,
        Some(STATUS_DLL_NOT_FOUND | STATUS_ENTRYPOINT_NOT_FOUND)
    )
    .then(|| {
        format!(
            "{program} couldn't load a DLL it needs. That is almost always the Microsoft Visual \
             C++ Redistributable (x64), missing or out of date. Install it from \
             https://aka.ms/vc14/vc_redist.x64.exe and try again."
        )
    })
}

fn stopped_right_away(svc: Service, paths: &Paths, code: Option<i32>) -> StartError {
    if svc == Service::Apache {
        if let Some(message) = runtime_missing("Apache", code) {
            return StartError::new(svc, message);
        }
    }
    let log = match svc {
        Service::Apache => last_lines(&paths.logs().join("apache_startup.log"), 3)
            .or_else(|| last_lines(&paths.logs().join("apache_error.log"), 3)),
        Service::Mariadb => last_lines(&paths.logs().join("mariadb_error.log"), 3),
    };
    let mut message = format!("{} stopped right after starting.", svc.label());
    if let Some(log) = log {
        message = format!("{message}\n{log}");
    }
    StartError::new(svc, message)
}

/// A clean shutdown spares InnoDB a crash recovery on the next start. mariadb-admin
/// blocks until the server has exited, so it is abandoned after 15 s and killing the
/// server is left to the caller.
pub fn shut_down_mariadb(paths: &Paths) {
    let Ok(mut admin) = admin(paths).arg("shutdown").spawn() else {
        return;
    };
    let deadline = Instant::now() + Duration::from_secs(15);
    while let Ok(None) = admin.try_wait() {
        if Instant::now() > deadline {
            let _ = admin.kill();
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let _ = admin.wait();
}

fn admin(paths: &Paths) -> Command {
    let mut cmd = Command::new(paths.mariadb().join("bin").join("mariadb-admin.exe"));
    cmd.arg(format!(
        "--defaults-file={}",
        paths.conf().join("my.ini").display()
    ))
    .creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// Uses `mariadb-admin ping` because a plain TCP probe makes MariaDB log
/// "Aborted connection" on every start.
fn mariadb_answers(paths: &Paths) -> bool {
    admin(paths)
        .args(["--connect-timeout=1", "ping"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn accepts(ip: IpAddr, port: u16) -> bool {
    TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_millis(300)).is_ok()
}

/// A bind can succeed even while another process holds 0.0.0.0 or ::, so a successful one
/// is double-checked with a connect once the probe listener is dropped.
fn free_on(ip: IpAddr, port: u16) -> bool {
    let bound = TcpListener::bind((ip, port)).is_ok();
    bound && !accepts(ip, port)
}

fn start_apache(paths: &Paths) -> Result<Child, String> {
    let log = File::create(paths.logs().join("apache_startup.log")).map_err(crate::io_text)?;

    // php8apache2_4.dll depends on DLLs next to php.exe.
    let path = format!(
        "{};{}",
        paths.php().display(),
        std::env::var("PATH").unwrap_or_default()
    );

    Command::new(paths.apache().join("bin").join("httpd.exe"))
        .arg("-f")
        .arg(paths.conf().join("httpd.conf"))
        .env("PATH", path)
        .env("PHP_INI_SCAN_DIR", paths.conf().join("php.d"))
        .env("OPENSSL_CONF", paths.openssl_conf())
        .current_dir(paths.apache())
        .stdout(Stdio::null())
        .stderr(log)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Could not start Apache: {}", crate::io_text(e)))
}

fn start_mariadb(paths: &Paths) -> Result<Child, String> {
    let bin = paths.mariadb().join("bin");

    if !paths.data().join("mysql").exists() {
        let had_folder = paths.data().exists();
        let out = Command::new(bin.join("mariadb-install-db.exe"))
            .arg(format!("--datadir={}", paths.data().display()))
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Could not set up MariaDB: {}", crate::io_text(e)))?;
        if !out.status.success() {
            if !had_folder {
                let _ = fs::remove_dir_all(paths.data());
            }
            return Err(format!(
                "Could not set up MariaDB:\n{}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }

    Command::new(bin.join("mariadbd.exe"))
        .arg(format!(
            "--defaults-file={}",
            paths.conf().join("my.ini").display()
        ))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Could not start MariaDB: {}", crate::io_text(e)))
}

/// Who is listening on `port`, as text for the user, or None if the port is free.
pub fn port_owner(port: u16) -> Option<String> {
    // The servers bind the loopback addresses only. Binding 0.0.0.0 here would trigger a
    // Windows Firewall prompt.
    if free_on(Ipv4Addr::LOCALHOST.into(), port)
        && (!crate::config::ipv6_loopback() || free_on(Ipv6Addr::LOCALHOST.into(), port))
    {
        return None;
    }
    let Some(pid) = listener_pid(port) else {
        return Some("another program".into());
    };
    if pid == 4 {
        // PID 4 is System. On port 80 that's almost always HTTP.sys (IIS or the HTTP service).
        return Some("Windows (System, PID 4)".into());
    }

    let out = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let name = String::from_utf8_lossy(&out.stdout)
        .split(',')
        .next()
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty() && !s.starts_with("INFO"));

    Some(match name {
        Some(name) => format!("{name} (PID {pid})"),
        None => format!("PID {pid}"),
    })
}

pub fn listener_pid(port: u16) -> Option<u32> {
    let out = Command::new("netstat")
        .args(["-ano", "-p", "TCP"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let suffix = format!(":{port}");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            match cols.as_slice() {
                // The state column is localized, so listening rows are matched by their
                // 0.0.0.0:0 foreign address instead.
                [_, local, "0.0.0.0:0", _, pid] if local.ends_with(&suffix) => pid.parse().ok(),
                _ => None,
            }
        })
}

fn last_lines(path: &Path, n: usize) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(4096))).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;

    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return None;
    }
    Some(lines[lines.len().saturating_sub(n)..].join("\n"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpStream;
    use std::path::PathBuf;

    pub(crate) fn get(port: u16, host: &str, path: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(s, "GET {path} HTTP/1.0\r\nHost: {host}\r\n\r\n").unwrap();
        let mut body = String::new();
        s.read_to_string(&mut body).unwrap();
        body
    }

    /// Streams `size` zero bytes as a multipart file upload, so nothing that big touches disk
    /// on this side.
    fn upload(port: u16, host: &str, size: u64) -> String {
        let boundary = "zenlocal-upload";
        let head = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"f\"; filename=\"big.bin\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        );
        let tail = format!("\r\n--{boundary}--\r\n");
        let length = head.len() as u64 + size + tail.len() as u64;
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            s,
            "POST / HTTP/1.0\r\nHost: {host}\r\nContent-Type: multipart/form-data; \
             boundary={boundary}\r\nContent-Length: {length}\r\n\r\n{head}"
        )
        .unwrap();
        let chunk = vec![0u8; 1 << 20];
        let mut left = size;
        // Apache answers a body over its limit right away and closes the connection.
        while left > 0 {
            let n = left.min(chunk.len() as u64) as usize;
            if s.write_all(&chunk[..n]).is_err() {
                break;
            }
            left -= n as u64;
        }
        let _ = s.write_all(tail.as_bytes());
        let mut response = String::new();
        let _ = s.read_to_string(&mut response);
        response
    }

    #[test]
    #[ignore = "needs Apache and PHP from `npm run fetch-stack`, and PHP writes 1.1 GB to a temp file"]
    fn uploads_over_a_gibibyte_reach_php() {
        let root = std::env::temp_dir().join("zenlocal-upload-test");
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack"),
            root.clone(),
        );
        let mut settings = Settings {
            http_port: 8083,
            ..Default::default()
        };
        settings.php.upload_mb = 2048;
        let site = root.join("www").join("up");
        fs::create_dir_all(&site).unwrap();
        fs::write(
            site.join("index.php"),
            "<?php $f = $_FILES['f'] ?? null; echo $f ? \"error {$f['error']} size {$f['size']}\" : 'no file';",
        )
        .unwrap();
        // Over the 1 GiB that LimitRequestBody defaults to since Apache 2.4.54.
        let size = 1100 * 1024 * 1024;

        let mut services = Services::default();
        services.start(Service::Apache, &paths, &settings).unwrap();
        let response = std::panic::catch_unwind(|| upload(8083, "up.localhost", size));
        services.stop_all(&paths);

        let response = response.unwrap();
        assert!(
            response.contains(&format!("error 0 size {size}")),
            "{response}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "needs Apache and PHP from `npm run fetch-stack`"]
    fn projects_behave_as_on_a_host() {
        let root = std::env::temp_dir().join("zenlocal-hosting");
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack"),
            root.clone(),
        );
        let settings = Settings {
            http_port: 8086,
            ..Default::default()
        };
        // A git clone keeps the repository's capitals. Laravel and WordPress permalinks send
        // every route through mod_rewrite to a front controller.
        let front =
            "RewriteEngine On\nRewriteCond %{REQUEST_FILENAME} !-f\nRewriteRule ^ index.php [L]\n";
        for (name, sub) in [("ShopApi", ""), ("ShopApp", "public")] {
            let dir = root.join("www").join(name).join(sub);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(".htaccess"), front).unwrap();
            let php = format!("<?php echo '{name} route ', $_SERVER['REQUEST_URI'];");
            fs::write(dir.join("index.php"), php).unwrap();
        }
        fs::write(root.join("www").join("ShopApp").join("artisan"), "").unwrap();
        // WordPress shows E_WARNING even with WP_DEBUG off, and a plugin's warning before a
        // redirect must not swallow it.
        let blog = root.join("www").join("blog");
        fs::create_dir_all(&blog).unwrap();
        fs::write(
            blog.join("index.php"),
            "<?php $a = []; echo $a['missing']; header('Location: /done');",
        )
        .unwrap();
        // Opcache's shared memory clashes with the PHP of a running ZenLocal.
        fs::create_dir_all(paths.conf().join("php.d")).unwrap();
        fs::write(
            paths.conf().join("php.d").join("test.ini"),
            "opcache.enable = 0\n",
        )
        .unwrap();

        let mut services = Services::default();
        services.start(Service::Apache, &paths, &settings).unwrap();
        let pages = [
            (
                "shopapi.localhost",
                "/products/1",
                "ShopApi route /products/1",
            ),
            ("shopapi.test", "/", "ShopApi route /"),
            ("shopapp.localhost", "/login", "ShopApp route /login"),
            ("blog.localhost", "/", "Location: /done"),
        ];
        let responses: Vec<String> = pages
            .iter()
            .map(|(host, path, _)| get(8086, host, path))
            .collect();
        services.stop_all(&paths);

        let failed: Vec<String> = pages
            .iter()
            .zip(&responses)
            .filter(|((_, _, marker), res)| !res.contains(marker))
            .map(|((host, path, marker), res)| {
                format!("{host}{path} is missing {marker:?}:\n{res}")
            })
            .collect();
        assert!(failed.is_empty(), "{}", failed.join("\n\n"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "needs Apache and PHP from `npm run fetch-stack`"]
    fn a_shared_project_answers_its_address_only() {
        // A dot folder above the project mustn't hide the whole project, and the rest has to
        // be escaped in a regex.
        let root = std::env::temp_dir().join(".zenlocal-share [1] (x)");
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack"),
            root.clone(),
        );
        let mut settings = Settings {
            http_port: 8085,
            ..Default::default()
        };
        settings.shared.insert("app".into(), 8185);
        let site = root.join("www").join("app");
        fs::create_dir_all(site.join(".git")).unwrap();
        fs::write(site.join("index.php"), "<?php echo 'shared ok';").unwrap();
        fs::write(site.join(".env"), "APP_KEY=secret").unwrap();
        fs::write(site.join(".git").join("config"), "secret").unwrap();
        // A project's own rules can't open what ZenLocal closes, and still close what it opens.
        for (dir, rule, page) in [
            ("open", "Require all granted", "open ok"),
            ("private", "Require all denied", "secret"),
        ] {
            fs::create_dir_all(site.join(dir)).unwrap();
            fs::write(site.join(dir).join(".htaccess"), rule).unwrap();
            fs::write(
                site.join(dir).join("index.php"),
                format!("<?php echo '{page}';"),
            )
            .unwrap();
        }
        // Windows also opens files by their 8.3 names, which don't start with a dot.
        assert!(
            site.join("ENV~1").exists(),
            "this volume makes no 8.3 names"
        );
        // Opcache's shared memory clashes with the PHP of a running ZenLocal.
        fs::create_dir_all(paths.conf().join("php.d")).unwrap();
        fs::write(
            paths.conf().join("php.d").join("test.ini"),
            "opcache.enable = 0\n",
        )
        .unwrap();

        let mut services = Services::default();
        services.start(Service::Apache, &paths, &settings).unwrap();
        let ip = "192.168.1.10:8185";
        // Some(text) is a page that must come through, None a request that must get 403.
        let tried = [
            (ip, "/", Some("shared ok")),
            ("localhost:8185", "/", Some("shared ok")),
            (ip, "/open/", Some("open ok")),
            (ip, "/private/", None),
            (ip, "/.env", None),
            (ip, "/ENV~1", None),
            (ip, "/env~1", None),
            (ip, "/.git/config", None),
            (ip, "/GIT~1/config", None),
            // A name of the attacker's that resolves to this PC, as in DNS rebinding.
            ("evil.example:8185", "/", None),
            ("192.168.1.10.evil.example:8185", "/", None),
            ("evil.example:8185", "/open/", None),
        ];
        let pages = std::panic::catch_unwind(|| {
            tried.map(|(host, path, want)| (host, path, want, get(8185, host, path)))
        });
        services.stop_all(&paths);

        for (host, path, want, page) in pages.unwrap() {
            match want {
                Some(text) => assert!(page.contains(text), "{host}{path}: {page}"),
                None => assert!(
                    page.contains(" 403 ") && !page.contains("secret") && !page.contains(" ok"),
                    "{host}{path}: {page}"
                ),
            }
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn port_owner_names_the_process() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();

        let owner = port_owner(port).expect("port should be busy");
        assert!(owner.contains(&std::process::id().to_string()), "{owner}");

        drop(listener);
        assert!(port_owner(port).is_none());
    }

    #[test]
    #[ignore = "needs Apache from `npm run fetch-stack`"]
    fn missing_dll_names_the_runtime() {
        // What run() sets. Without it the loader's dialog would hold the test.
        unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::SetErrorMode(
                windows_sys::Win32::System::Diagnostics::Debug::SEM_FAILCRITICALERRORS,
            );
        }
        let dir = std::env::temp_dir().join("zenlocal-dll-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let httpd = dir.join("httpd.exe");
        fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack/apache/bin/httpd.exe"),
            &httpd,
        )
        .unwrap();

        let status = Command::new(&httpd).arg("-v").status().unwrap();

        assert!(
            runtime_missing("Apache", status.code()).is_some(),
            "{status}"
        );
        assert!(runtime_missing("Apache", Some(1)).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "starts the servers from `npm run fetch-stack` on ports 8081 and 3317"]
    fn servers_start_and_serve_pages() {
        // A root of its own, so it can't clash with a running ZenLocal over C:\ZenLocal\data.
        // Brackets turn a <Directory> path into a pattern.
        let root = std::env::temp_dir().join("zenlocal-test [1]");
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack"),
            root.clone(),
        );
        let settings = Settings {
            http_port: 8081,
            db_port: 3317,
            ..Default::default()
        };
        let mut services = Services::default();

        let site = |name: &str| {
            let dir = root.join("www").join(name);
            fs::create_dir_all(&dir).unwrap();
            let php = format!("<?php echo '{name} root=', $_SERVER['DOCUMENT_ROOT'];");
            fs::write(dir.join("index.php"), php).unwrap();
        };
        site("blog");
        site("my.shop");
        // A cloned Laravel app, and an older app with a public folder for assets only.
        site("legacy");
        for name in ["laravel", "legacy"] {
            let public = root.join("www").join(name).join("public");
            fs::create_dir_all(&public).unwrap();
            let php = format!("<?php echo '{name} public root=', $_SERVER['DOCUMENT_ROOT'];");
            fs::write(public.join("index.php"), php).unwrap();
        }
        fs::write(root.join("www").join("laravel").join("artisan"), "").unwrap();
        // Windows tries ::1 first for localhost, and a refused connect there takes 2 s.
        let local = root.join("www").join("local");
        fs::create_dir_all(&local).unwrap();
        fs::write(
            local.join("index.php"),
            "<?php $t = microtime(true); new mysqli('localhost', 'root', '', '', 3317); $s = microtime(true) - $t; echo $s < 1 ? 'localhost db fast' : \"localhost db took $s s\";",
        )
        .unwrap();
        let files = root.join("www").join("files");
        fs::create_dir_all(&files).unwrap();
        fs::write(
            files.join("index.php"),
            "<?php $db = new mysqli('127.0.0.1', 'root', ''); echo 'files in ', $db->query('SELECT @@secure_file_priv')->fetch_row()[0];",
        )
        .unwrap();
        // No port given, so this only works if php.ini sets mysqli.default_port.
        let dbcheck = root.join("www").join("dbcheck");
        fs::create_dir_all(&dbcheck).unwrap();
        fs::write(
            dbcheck.join("index.php"),
            "<?php $db = new mysqli('127.0.0.1', 'root', ''); echo 'db port ', $db->query('SELECT @@port')->fetch_row()[0];",
        )
        .unwrap();
        // Old projects and plugins still ship Apache 2.2 Order/Allow rules.
        let old = root.join("www").join("old");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join(".htaccess"), "Order allow,deny\nAllow from all\n").unwrap();
        fs::write(old.join("index.php"), "<?php echo 'old htaccess ok';").unwrap();
        let ca = root.join("www").join("ca");
        fs::create_dir_all(&ca).unwrap();
        fs::write(
            ca.join("index.php"),
            "<?php echo is_file(ini_get('curl.cainfo')) ? 'ca bundle ok' : 'no ca bundle';",
        )
        .unwrap();
        let mailer = root.join("www").join("mailer");
        fs::create_dir_all(&mailer).unwrap();
        fs::write(
            mailer.join("index.php"),
            "<?php echo mail('someone@example.com', 'Hello', 'Test') ? 'mail sent' : 'mail failed';",
        )
        .unwrap();

        // A vhost of the user's for a name the wildcard would otherwise take.
        fs::create_dir_all(root.join("vhosts")).unwrap();
        let api = format!(
            "<VirtualHost *:8081>\n    ServerName api.localhost\n    DocumentRoot \"{}/www/blog\"\n</VirtualHost>\n",
            root.display().to_string().replace('\\', "/")
        );
        fs::write(root.join("vhosts").join("api.conf"), api).unwrap();

        services.start(Service::Mariadb, &paths, &settings).unwrap();
        services.start(Service::Apache, &paths, &settings).unwrap();
        let apache_v6 =
            !crate::config::ipv6_loopback() || TcpStream::connect(("::1", 8081)).is_ok();
        let vhosts = (services.has_vhost("laravel"), services.has_vhost("legacy"));

        // Adminer has no auto-login, so reaching its login page is enough.
        let www = root.join("www").display().to_string().replace('\\', "/");
        let blog = format!("blog root={www}/blog");
        let shop = format!("my.shop root={www}/my.shop");
        let laravel = format!("laravel public root={www}/laravel/public");
        let legacy = format!("legacy root={www}/legacy");
        let pages = [
            ("localhost", "/", "Your server is running"),
            ("localhost", "/phpmyadmin/", "information_schema"),
            ("127.0.0.1", "/phpmyadmin/", "information_schema"),
            // A foreign domain that resolves to 127.0.0.1, as in DNS rebinding.
            ("evil.example", "/phpmyadmin/", "403 Forbidden"),
            ("old.localhost", "/", "old htaccess ok"),
            ("ca.localhost", "/", "ca bundle ok"),
            ("localhost", "/adminer/", "Login - Adminer"),
            ("localhost", "/blog/", "blog root="),
            ("blog.localhost", "/", blog.as_str()),
            ("blog.test", "/", blog.as_str()),
            ("api.localhost", "/", blog.as_str()),
            ("my.shop.test", "/", shop.as_str()),
            ("mailer.localhost", "/", "mail sent"),
            ("dbcheck.localhost", "/", "db port 3317"),
            ("laravel.localhost", "/", laravel.as_str()),
            ("laravel.test", "/", laravel.as_str()),
            ("legacy.localhost", "/", legacy.as_str()),
            ("files.localhost", "/", "mysql-files"),
            ("local.localhost", "/", "localhost db fast"),
        ];
        let responses: Vec<String> = pages
            .iter()
            .map(|(host, path, _)| get(8081, host, path))
            .collect();
        let unread = crate::mail::unread();

        // Stop before asserting anything, so a failure doesn't leave the servers running.
        services.stop_all(&paths);
        let log =
            fs::read_to_string(root.join("logs").join("mariadb_error.log")).unwrap_or_default();

        for ((host, path, marker), res) in pages.iter().zip(&responses) {
            for bad in ["Fatal error", "Warning:", "Deprecated:", "Access denied"] {
                assert!(!res.contains(bad), "{host}{path} contains {bad:?}");
            }
            assert!(
                res.contains(marker),
                "{host}{path} is missing {marker:?}:
{res}"
            );
        }
        assert_eq!(unread, Some(1), "Mailpit should have caught the mail");
        assert!(apache_v6, "Apache listens on ::1 too");
        assert_eq!(vhosts, (true, false));
        assert!(
            log.contains("Shutdown complete"),
            "MariaDB didn't shut down cleanly:\n{log}"
        );
        assert!(!log.contains("Aborted connection"), "{log}");
        assert!(port_owner(8081).is_none());
        assert!(
            port_owner(crate::mail::WEB_PORT).is_none(),
            "Mailpit stops with Apache"
        );
        assert!(port_owner(3317).is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
