//! Extra PHP and MariaDB versions, downloaded from upstream into
//! <root>\versions\<kind>\<version>.

use std::fs::{self, File};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::Paths;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const PHP_LIST: &str = "https://downloads.php.net/~windows/releases/releases.json";
const PHP_FILES: &str = "https://downloads.php.net/~windows/releases/";
const MARIADB_LIST: &str = "https://downloads.mariadb.org/rest-api/mariadb/";

#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Php,
    Mariadb,
}

impl Kind {
    pub fn folder(self) -> &'static str {
        match self {
            Kind::Php => "php",
            Kind::Mariadb => "mariadb",
        }
    }

    // A folder without this file is a partial unpack, not an install.
    fn marker(self) -> &'static str {
        match self {
            Kind::Php => "php.exe",
            Kind::Mariadb => "bin/mariadbd.exe",
        }
    }

    // Keep in step with what scripts/fetch-stack.mjs strips from the bundled
    // copies.
    fn prune(self) -> &'static [&'static str] {
        match self {
            Kind::Php => &["dev", "extras"],
            Kind::Mariadb => &[
                "include",
                "lib/plugin/debug",
                "mysql-test",
                "sql-bench",
                "share/mysql-test",
            ],
        }
    }
}

#[derive(Clone, Serialize)]
pub struct Release {
    pub version: String,
    #[serde(skip)]
    pub url: String,
    #[serde(skip)]
    pub sha256: String,
    pub note: Option<String>,
}

pub(crate) fn client() -> Result<reqwest::Client, String> {
    // reqwest is built without a rustls crypto provider, so install ring the
    // same way the updater does. Whichever of the two runs first wins.
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    reqwest::Client::builder()
        .user_agent(concat!("ZenLocal/", env!("CARGO_PKG_VERSION")))
        // reqwest has no timeouts by default, and a stalled connection would
        // hang the panel.
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())
}

pub(crate) async fn get_json(
    client: &reqwest::Client,
    url: &str,
) -> Result<serde_json::Value, String> {
    let res = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("{url} answered {}", res.status()));
    }
    let bytes = res.bytes().await.map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

pub async fn available(kind: Kind) -> Result<Vec<Release>, String> {
    let client = client()?;
    let mut list = match kind {
        Kind::Php => php_releases(&client).await?,
        Kind::Mariadb => mariadb_releases(&client).await?,
    };
    list.sort_by(|a, b| compare(&b.version, &a.version));
    Ok(list)
}

async fn php_releases(client: &reqwest::Client) -> Result<Vec<Release>, String> {
    let json = get_json(client, PHP_LIST).await?;
    let mut list = Vec::new();
    for branch in json.as_object().into_iter().flat_map(|o| o.values()) {
        // Apache needs the thread-safe build, listed under keys like
        // ts-vs17-x64 or ts-vc15-x64.
        let Some(build) = branch.as_object().and_then(|b| {
            b.iter()
                .find(|(k, _)| k.starts_with("ts-") && k.ends_with("-x64"))
                .map(|(_, v)| v)
        }) else {
            continue;
        };
        let (Some(version), Some(path), Some(sha256)) = (
            branch["version"].as_str(),
            build["zip"]["path"].as_str(),
            build["zip"]["sha256"].as_str(),
        ) else {
            continue;
        };
        list.push(Release {
            version: version.to_string(),
            url: format!("{PHP_FILES}{path}"),
            sha256: sha256.to_lowercase(),
            note: None,
        });
    }
    Ok(list)
}

async fn mariadb_releases(client: &reqwest::Client) -> Result<Vec<Release>, String> {
    let json = get_json(client, MARIADB_LIST).await?;
    let majors: Vec<(String, Option<String>)> = json["major_releases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["release_status"] == "Stable")
        .filter_map(|r| {
            let id = r["release_id"].as_str()?.to_string();
            let note = match (
                r["release_support_type"].as_str(),
                r["release_eol_date"].as_str(),
            ) {
                (Some("Long Term Support"), Some(eol)) => Some(format!(
                    "Long-term support until {}",
                    &eol[..4.min(eol.len())]
                )),
                _ => None,
            };
            Some((id, note))
        })
        .collect();

    let mut list = Vec::new();
    for (major, note) in majors {
        let url = format!("{MARIADB_LIST}{major}/latest/");
        let Ok(json) = get_json(client, &url).await else {
            continue;
        };
        for release in json["releases"]
            .as_object()
            .into_iter()
            .flat_map(|o| o.values())
        {
            let zip = release["files"].as_array().into_iter().flatten().find(|f| {
                f["file_name"]
                    .as_str()
                    .is_some_and(|n| n.ends_with("-winx64.zip") && !n.contains("debug"))
            });
            let Some(zip) = zip else { continue };
            let (Some(version), Some(url), Some(sha256)) = (
                release["release_id"].as_str(),
                zip["file_download_url"].as_str(),
                zip["checksum"]["sha256sum"].as_str(),
            ) else {
                continue;
            };
            list.push(Release {
                version: version.to_string(),
                url: url.replacen("http://", "https://", 1),
                sha256: sha256.to_lowercase(),
                note: note.clone(),
            });
        }
    }
    Ok(list)
}

pub fn compare(a: &str, b: &str) -> std::cmp::Ordering {
    let parts = |v: &str| -> Vec<u32> { v.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    parts(a).cmp(&parts(b))
}

/// Versions end up in paths, so allowing only digits and dots also rules out
/// path traversal.
pub fn valid(version: &str) -> bool {
    version
        .split('.')
        .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

pub fn downloaded(paths: &Paths, kind: Kind) -> Vec<String> {
    let dir = paths.versions(kind.folder());
    let mut list: Vec<String> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|v| valid(v) && dir.join(v).join(kind.marker()).exists())
        .collect();
    list.sort_by(|a, b| compare(b, a));
    list
}

pub async fn download(
    paths: &Paths,
    kind: Kind,
    release: &Release,
    progress: impl Fn(u64, Option<u64>),
) -> Result<(), String> {
    if !valid(&release.version) {
        return Err(format!("{} isn't a version number.", release.version));
    }
    let dir = paths.versions(kind.folder());
    fs::create_dir_all(&dir).map_err(crate::io_text)?;
    let zip = dir.join(format!(".{}.zip", release.version));

    let result = fetch::<Sha256>(&release.url, &zip, &release.sha256, progress).await;
    let result = match result {
        Ok(()) => unpack(&zip, &dir, kind, &release.version),
        Err(e) => Err(e),
    };
    let _ = fs::remove_file(&zip);
    result
}

/// Generic over the digest because PHP and MariaDB publish SHA-256 checksums
/// but WordPress only publishes SHA-1. `hash` is hex.
pub(crate) async fn fetch<D: Digest>(
    url: &str,
    to: &Path,
    hash: &str,
    progress: impl Fn(u64, Option<u64>),
) -> Result<(), String> {
    let client = client()?;
    let mut res = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("The download failed: {}", res.status()));
    }
    let total = res.content_length();
    let mut file = File::create(to).map_err(crate::io_text)?;
    let mut hasher = D::new();
    let mut done = 0u64;
    let mut reported = 0u64;
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| format!("The download stopped: {e}"))?
    {
        file.write_all(&chunk).map_err(crate::io_text)?;
        hasher.update(&chunk);
        done += chunk.len() as u64;
        let step = total.map_or(1 << 20, |t| (t / 100).max(1));
        if done - reported >= step {
            reported = done;
            progress(done, total);
        }
    }
    progress(done, total);
    let got: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got != hash.to_lowercase() {
        return Err("The download is damaged (its checksum doesn't match). Try again.".into());
    }
    Ok(())
}

fn unpack(zip: &Path, dir: &Path, kind: Kind, version: &str) -> Result<(), String> {
    let tmp = dir.join(format!(".{version}"));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(crate::io_text)?;

    if let Err(e) = extract(zip, &tmp) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }

    // MariaDB zips have a single top-level folder, PHP zips don't.
    let entries: Vec<_> = fs::read_dir(&tmp)
        .map_err(crate::io_text)?
        .flatten()
        .collect();
    let top = match entries.as_slice() {
        [one] if one.path().is_dir() => one.path(),
        _ => tmp.clone(),
    };
    for p in kind.prune() {
        let _ = fs::remove_dir_all(top.join(p));
    }
    if !top.join(kind.marker()).exists() {
        let _ = fs::remove_dir_all(&tmp);
        return Err("The download doesn't look like a Windows build.".into());
    }

    let target = dir.join(version);
    let _ = fs::remove_dir_all(&target);
    crate::rename(&top, &target).map_err(crate::io_text)?;
    let _ = fs::remove_dir_all(&tmp);
    Ok(())
}

// System32\tar.exe is bsdtar, which can unpack zips.
pub(crate) fn extract(zip: &Path, to: &Path) -> Result<(), String> {
    let tar = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()))
        .join("System32")
        .join("tar.exe");
    let out = Command::new(tar)
        .arg("-xf")
        .arg(zip)
        .arg("-C")
        .arg(to)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(crate::io_text)?;
    if !out.status.success() {
        return Err(format!(
            "Couldn't unpack the download: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

pub fn remove(paths: &Paths, kind: Kind, version: &str) -> Result<(), String> {
    if !valid(version) {
        return Err(format!("{version} isn't a version number."));
    }
    let dir = paths.versions(kind.folder()).join(version);
    fs::remove_dir_all(&dir)
        .map_err(|e| format!("Couldn't delete {}: {}", dir.display(), crate::io_text(e)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::async_runtime::block_on;

    #[test]
    fn versions_sort_by_number() {
        let mut v = vec!["8.10.0", "8.9.1", "10.11.14", "7.4.33"];
        v.sort_by(|a, b| compare(b, a));
        assert_eq!(v, ["10.11.14", "8.10.0", "8.9.1", "7.4.33"]);
    }

    #[test]
    fn only_plain_versions_are_valid() {
        assert!(valid("8.4.28"));
        assert!(!valid(".."));
        assert!(!valid("8.4/../../x"));
        assert!(!valid(""));
    }

    #[test]
    #[ignore = "downloads PHP 8.4 and 7.4 and runs each under Apache"]
    fn older_php_versions_work() {
        use crate::config::{self, Selected, Settings};
        use crate::service::{Service, Services};
        use std::io::{Read, Write};
        use std::net::TcpStream;

        let root = std::env::temp_dir().join("zenlocal-php-versions-test");
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack"),
            root,
        );
        let list = block_on(available(Kind::Php)).unwrap();
        let settings = Settings {
            http_port: 8083,
            ..Default::default()
        };
        let site = paths.root.join("www").join("version");
        fs::create_dir_all(&site).unwrap();
        fs::write(
            site.join("index.php"),
            "<?php echo 'php ', PHP_VERSION, ' mysqli=', (int) extension_loaded('mysqli'), ' intl=', (int) extension_loaded('intl');",
        )
        .unwrap();
        for branch in ["8.4.", "7.4."] {
            let release = list.iter().find(|r| r.version.starts_with(branch)).unwrap();
            block_on(download(&paths, Kind::Php, release, |_, _| {})).unwrap();
            paths.select(Selected {
                php: Some(release.version.clone()),
                ..Default::default()
            });
            config::check_php(&paths, &settings).unwrap();
            let in_use = config::extensions_in_use(&paths, &settings);
            // 7.4 calls the gd extension gd2 and has zip built in.
            assert!(
                in_use.iter().any(|e| e.starts_with("gd")),
                "{branch}: {in_use:?}"
            );
            assert!(in_use.contains(&"intl".to_string()), "{branch}: {in_use:?}");

            let mut services = Services::default();
            services.start(Service::Apache, &paths, &settings).unwrap();
            let page = (|| {
                let mut s = TcpStream::connect(("127.0.0.1", 8083)).ok()?;
                write!(s, "GET / HTTP/1.0\r\nHost: version.localhost\r\n\r\n").ok()?;
                let mut body = String::new();
                s.read_to_string(&mut body).ok()?;
                Some(body)
            })()
            .unwrap_or_default();
            services.stop_all(&paths);
            let want = format!("php {} mysqli=1 intl=1", release.version);
            assert!(page.contains(&want), "{branch}: {page}");
        }
        assert_eq!(downloaded(&paths, Kind::Php).len(), 2);
        let _ = fs::remove_dir_all(&paths.root);
    }

    // Needs network access.
    #[test]
    fn lists_come_back() {
        let php = block_on(available(Kind::Php)).unwrap();
        assert!(php.iter().any(|r| r.version.starts_with("8.4.")));
        assert!(php
            .iter()
            .all(|r| r.url.ends_with(".zip") && r.sha256.len() == 64));
        let mariadb = block_on(available(Kind::Mariadb)).unwrap();
        assert!(mariadb.iter().any(|r| r.version.starts_with("11.4.")));
        assert!(mariadb
            .iter()
            .all(|r| r.url.starts_with("https://") && r.sha256.len() == 64));
    }
}
