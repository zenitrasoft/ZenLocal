//! Node.js LTS, downloaded from nodejs.org into <root>\versions\node\<version>
//! the first time it's enabled.
//!
//! That folder goes on the user PATH as is, without a shim, because VS Code and
//! similar tools start node.exe without a shell and need it to be a real file.

use std::fs;
use std::path::PathBuf;

use sha2::Sha256;

use crate::config::Paths;
use crate::versions;

const DIST: &str = "https://nodejs.org/dist/";

fn dir(paths: &Paths) -> PathBuf {
    paths.versions("node")
}

pub fn installed(paths: &Paths) -> Option<PathBuf> {
    let mut found: Vec<String> = fs::read_dir(dir(paths))
        .ok()?
        .flatten()
        .filter(|e| e.path().join("node.exe").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|v| versions::valid(v))
        .collect();
    found.sort_by(|a, b| versions::compare(a, b));
    found.pop().map(|v| dir(paths).join(v))
}

/// Returns a tag like "v24.12.0". index.json lists releases newest first, so
/// the first LTS with a win-x64 zip is the one to use.
fn newest_lts(index: &serde_json::Value) -> Option<String> {
    index.as_array()?.iter().find_map(|r| {
        let lts = r["lts"].as_str().is_some();
        let zip = r["files"].as_array()?.iter().any(|f| f == "win-x64-zip");
        (lts && zip)
            .then(|| r["version"].as_str().map(String::from))
            .flatten()
    })
}

fn checksum(sums: &str, file: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, name) = line.split_once("  ")?;
        (name.trim() == file).then(|| hash.to_lowercase())
    })
}

pub async fn get(paths: &Paths, progress: impl Fn(u64, Option<u64>)) -> Result<PathBuf, String> {
    if let Some(dir) = installed(paths) {
        return Ok(dir);
    }
    let client = versions::client()?;
    let reach = |e: String| format!("Couldn't reach nodejs.org: {e}");
    let index = versions::get_json(&client, &format!("{DIST}index.json"))
        .await
        .map_err(reach)?;
    let tag = newest_lts(&index).ok_or("Couldn't find the current Node.js version.")?;
    let file = format!("node-{tag}-win-x64.zip");
    let sums = async {
        client
            .get(format!("{DIST}{tag}/SHASUMS256.txt"))
            .send()
            .await?
            .error_for_status()?
            .text()
            .await
    }
    .await
    .map_err(|e| reach(e.to_string()))?;
    let hash =
        checksum(&sums, &file).ok_or("Couldn't find the checksum of the Node.js download.")?;

    let version = tag.trim_start_matches('v').to_string();
    let target = dir(paths).join(&version);
    let tmp = dir(paths).join(format!(".{version}-tmp"));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(crate::io_text)?;
    let zip = tmp.join(&file);
    let result = async {
        versions::fetch::<Sha256>(&format!("{DIST}{tag}/{file}"), &zip, &hash, progress)
            .await
            .map_err(|e| format!("Couldn't download Node.js: {e}"))?;
        versions::extract(&zip, &tmp)?;
        let inner = tmp.join(file.trim_end_matches(".zip"));
        if !inner.join("node.exe").is_file() {
            return Err("The Node.js download didn't have node.exe in it.".to_string());
        }
        crate::rename(&inner, &target).map_err(crate::io_text)
    }
    .await;
    let _ = fs::remove_dir_all(&tmp);
    result.map(|()| target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_newest_lts_zip() {
        let index = serde_json::json!([
            { "version": "v25.2.0", "lts": false, "files": ["win-x64-zip"] },
            { "version": "v24.12.0", "lts": "Krypton", "files": ["linux-x64", "win-x64-zip"] },
            { "version": "v24.11.1", "lts": "Krypton", "files": ["win-x64-zip"] },
        ]);
        assert_eq!(newest_lts(&index).as_deref(), Some("v24.12.0"));
        let sums = "aaa  node-v24.12.0-win-x86.zip\nBBB  node-v24.12.0-win-x64.zip\n";
        assert_eq!(
            checksum(sums, "node-v24.12.0-win-x64.zip").as_deref(),
            Some("bbb")
        );
    }

    #[test]
    #[ignore = "downloads Node.js from nodejs.org and runs node and npm"]
    fn downloads_and_runs() {
        let root = std::env::temp_dir().join("zenlocal-node-test");
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::new(PathBuf::from("."), root.clone());
        let dir = tauri::async_runtime::block_on(get(&paths, |_, _| {})).unwrap();
        assert_eq!(installed(&paths), Some(dir.clone()));
        let run = |args: &[&str]| {
            let out = std::process::Command::new("cmd")
                .arg("/c")
                .args(args)
                .env(
                    "PATH",
                    format!("{};{}", dir.display(), std::env::var("PATH").unwrap()),
                )
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let node = run(&["node", "-p", "process.execPath"]);
        let npm = run(&["npm", "-v"]);
        let _ = fs::remove_dir_all(&root);
        assert!(
            node.ends_with("node.exe") && node.contains("zenlocal-node-test"),
            "{node}"
        );
        assert!(npm.split('.').count() == 3, "{npm}");
    }
}
