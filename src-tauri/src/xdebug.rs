//! The Xdebug DLL for the active PHP, downloaded from xdebug.org the first time
//! it's enabled. DLLs go into <root>\versions\xdebug, one per PHP minor version.

use std::fs;
use std::path::PathBuf;

use sha2::Sha256;

use crate::config::Paths;

const PAGE: &str = "https://xdebug.org/download";
const FILES: &str = "https://xdebug.org/files/";

fn php_version(paths: &Paths) -> Option<String> {
    paths.selected().php.or_else(|| {
        let text = fs::read_to_string(paths.stack.join("versions.json")).ok()?;
        let json: serde_json::Value = serde_json::from_str(&text).ok()?;
        json["php"].as_str().map(String::from)
    })
}

fn minor(version: &str) -> Option<String> {
    let mut parts = version.split('.');
    Some(format!("{}.{}", parts.next()?, parts.next()?))
}

// Names look like php_xdebug-3.5.3-8.5-ts-vs17-x86_64.dll. It has to be the
// thread-safe (ts) build because PHP runs as an Apache module.
fn fits(file: &str, minor: &str) -> bool {
    file.starts_with("php_xdebug-")
        && file.contains(&format!("-{minor}-ts-"))
        && file.ends_with("-x86_64.dll")
}

pub fn dll(paths: &Paths) -> Option<PathBuf> {
    let minor = minor(&php_version(paths)?)?;
    let mut found: Vec<PathBuf> = fs::read_dir(paths.versions("xdebug"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| fits(&n.to_string_lossy(), &minor))
        })
        .collect();
    found.sort();
    found.pop()
}

/// Scrapes the download page for the newest stable build for `minor` and its
/// SHA-256. The page lists builds newest first, so the first match wins.
/// Entries look like
/// `<a title="SHA256:&nbsp;c756..." href='/files/php_xdebug-3.5.3-8.5-ts-vs17-x86_64.dll'>`.
fn find(page: &str, minor: &str) -> Option<(String, String)> {
    page.split("SHA256:&nbsp;").skip(1).find_map(|part| {
        let hash = part.get(..64)?;
        let file = part.split("href='/files/").nth(1)?.split('\'').next()?;
        let version = file.strip_prefix("php_xdebug-")?.split('-').next()?;
        let stable = version.chars().all(|c| c.is_ascii_digit() || c == '.');
        let hex = hash.chars().all(|c| c.is_ascii_hexdigit());
        (stable && hex && fits(file, minor)).then(|| (file.to_string(), hash.to_lowercase()))
    })
}

pub async fn get(paths: &Paths) -> Result<PathBuf, String> {
    if let Some(dll) = dll(paths) {
        return Ok(dll);
    }
    let minor = php_version(paths)
        .as_deref()
        .and_then(minor)
        .ok_or("Couldn't tell which PHP version is in use.")?;
    let client = crate::versions::client()?;
    let page = async {
        client
            .get(PAGE)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await
    }
    .await
    .map_err(|e| format!("Couldn't reach xdebug.org: {e}"))?;
    let (file, hash) =
        find(&page, &minor).ok_or_else(|| format!("Xdebug has no build for PHP {minor} yet."))?;

    let dir = paths.versions("xdebug");
    fs::create_dir_all(&dir).map_err(crate::io_text)?;
    let part = dir.join(format!("{file}.part"));
    let fetched =
        crate::versions::fetch::<Sha256>(&format!("{FILES}{file}"), &part, &hash, |_, _| {}).await;
    if let Err(e) = fetched {
        let _ = fs::remove_file(&part);
        return Err(format!("Couldn't download Xdebug: {e}"));
    }
    let dll = dir.join(file);
    crate::rename(&part, &dll).map_err(crate::io_text)?;
    Ok(dll)
}

pub fn ini(dll: &str) -> String {
    format!(
        "; Xdebug, turned on in PHP settings. Every page and script looks for an
; editor listening on port 9003, and just carries on when there's none.
zend_extension = \"{dll}\"
xdebug.mode = debug
xdebug.start_with_request = yes
xdebug.client_host = 127.0.0.1
xdebug.client_port = 9003
; Not finding an editor is the usual case, don't log it on every page.
xdebug.log_level = 0"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE_PART: &str = "<li><a title=\"SHA256:&nbsp;aaaa000000000000000000000000000000000000000000000000000000000001\" href='/files/php_xdebug-3.6.0alpha1-8.5-ts-vs17-x86_64.dll'>PHP 8.5 TS</a></li>
<li><a title=\"SHA256:&nbsp;bbbb000000000000000000000000000000000000000000000000000000000002\" href='/files/php_xdebug-3.5.3-8.5-nts-vs17-x86_64.dll'>PHP 8.5</a></li>
<li><a title=\"SHA256:&nbsp;CCCC000000000000000000000000000000000000000000000000000000000003\" href='/files/php_xdebug-3.5.3-8.5-ts-vs17-x86_64.dll'>PHP 8.5 TS</a></li>
<li><a title=\"SHA256:&nbsp;dddd000000000000000000000000000000000000000000000000000000000004\" href='/files/php_xdebug-3.5.3-8.4-ts-vs17-x86_64.dll'>PHP 8.4 TS</a></li>";

    #[test]
    fn picks_the_stable_thread_safe_build() {
        let (file, hash) = find(PAGE_PART, "8.5").unwrap();
        assert_eq!(file, "php_xdebug-3.5.3-8.5-ts-vs17-x86_64.dll");
        assert!(hash.starts_with("cccc"));
        assert_eq!(
            find(PAGE_PART, "8.4").unwrap().0,
            "php_xdebug-3.5.3-8.4-ts-vs17-x86_64.dll"
        );
        assert!(find(PAGE_PART, "8.6").is_none());
        // 8.1 must not match a future 8.10.
        assert!(!fits("php_xdebug-4.0.0-8.10-ts-vs18-x86_64.dll", "8.1"));
        assert_eq!(minor("8.5.13").as_deref(), Some("8.5"));
    }

    #[test]
    #[ignore = "downloads Xdebug and loads it into the bundled PHP"]
    fn downloads_and_loads_into_php() {
        let root = std::env::temp_dir().join("zenlocal-xdebug-test");
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack"),
            root.clone(),
        );
        let got = tauri::async_runtime::block_on(get(&paths)).unwrap();
        assert_eq!(dll(&paths), Some(got.clone()));

        let file = root.join("php.ini");
        fs::write(&file, ini(&crate::config::slash(&got))).unwrap();
        let out = std::process::Command::new(paths.php().join("php.exe"))
            .arg("-c")
            .arg(&file)
            .args([
                "-r",
                "echo extension_loaded('xdebug') ? 'on ' . ini_get('xdebug.mode') : 'off';",
            ])
            .env("PHP_INI_SCAN_DIR", "")
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&root);
        let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
        // Nothing is listening on 9003, so log_level = 0 has to keep the
        // connection warning out of the output.
        assert_eq!(text.trim(), "on debug");
    }
}
