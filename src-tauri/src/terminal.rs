//! `php` and `composer` launchers in `<root>\bin` (C:\ZenLocal\bin). The folder
//! is added to the user PATH once; switching PHP versions rewrites the
//! launchers and leaves PATH alone.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, LPARAM};
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_EXPAND_SZ, REG_SAM_FLAGS,
    REG_SZ,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};

use crate::config::Paths;

const USER_ENV: &str = "Environment";
const SYSTEM_ENV: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

pub fn bin(paths: &Paths) -> PathBuf {
    paths.root.join("bin")
}

pub fn write(paths: &Paths) -> io::Result<()> {
    let dir = bin(paths);
    fs::create_dir_all(&dir)?;
    let php = paths.php().join("php.exe");
    let conf = paths.conf();
    let scan = paths.conf().join("php.d");
    let composer = paths.stack.join("composer").join("composer.phar");
    let openssl = paths.openssl_conf();

    // PHPRC rather than -c, because child PHP processes (artisan serve/test,
    // composer scripts) inherit the environment but not -c and would run
    // without php.ini. An OPENSSL_CONF the user has set takes precedence.
    let cmd = |args: &str| {
        format!(
            "@setlocal\r\n@set \"PHPRC={}\"\r\n@set \"PHP_INI_SCAN_DIR={}\"\r\n@if not defined OPENSSL_CONF set \"OPENSSL_CONF={}\"\r\n@\"{}\" {args}%*\r\n",
            for_cmd(&conf),
            for_cmd(&scan),
            for_cmd(&openssl),
            for_cmd(&php),
        )
    };
    fs::write(dir.join("php.cmd"), cmd(""))?;
    fs::write(
        dir.join("composer.cmd"),
        cmd(&format!("\"{}\" ", for_cmd(&composer))),
    )?;

    let sh = |args: &str| {
        format!(
            "#!/bin/sh\nPHPRC='{}' PHP_INI_SCAN_DIR='{}' OPENSSL_CONF=\"${{OPENSSL_CONF:-{}}}\" exec '{}' {args}\"$@\"\n",
            for_sh(&conf),
            for_sh(&scan),
            for_sh(&openssl),
            for_sh(&php),
        )
    };
    fs::write(dir.join("php"), sh(""))?;
    fs::write(
        dir.join("composer"),
        sh(&format!("'{}' ", for_sh(&composer))),
    )?;
    Ok(())
}

// cmd reads .cmd files in the console code page, not UTF-8, so a profile path
// with non-ASCII characters (C:\Users\Şükrü) breaks. Paths under %LOCALAPPDATA%,
// where ZenLocal is installed, are written using the variable instead.
fn for_cmd(path: &Path) -> String {
    let path = path.display().to_string();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let local = local.trim_end_matches('\\');
        if path.len() > local.len()
            && path.is_char_boundary(local.len())
            && path[..local.len()].eq_ignore_ascii_case(local)
        {
            return format!("%LOCALAPPDATA%{}", &path[local.len()..]);
        }
    }
    path
}

fn for_sh(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

pub fn in_path(paths: &Paths) -> bool {
    has(&bin(paths))
}

pub fn has(dir: &Path) -> bool {
    user_path().is_some_and(|(path, _)| entries(&path).any(|e| same(e, dir)))
}

pub fn add_to_path(paths: &Paths) -> Result<(), String> {
    add(&bin(paths))
}

pub fn remove_from_path(paths: &Paths) -> Result<(), String> {
    remove(&bin(paths))
}

/// Appends to the user PATH, so entries already there keep precedence.
pub fn add(bin: &Path) -> Result<(), String> {
    let key =
        Key::open(HKEY_CURRENT_USER, USER_ENV, KEY_READ | KEY_WRITE).ok_or_else(cant_change)?;
    let (path, kind) = key
        .get("Path")
        .map_err(|_| cant_change())?
        .unwrap_or((String::new(), REG_EXPAND_SZ));
    if entries(&path).any(|e| same(e, bin)) {
        return Ok(());
    }
    key.set("Path", &with(&path, bin), kind)?;
    tell_windows();
    Ok(())
}

pub fn remove(bin: &Path) -> Result<(), String> {
    let key =
        Key::open(HKEY_CURRENT_USER, USER_ENV, KEY_READ | KEY_WRITE).ok_or_else(cant_change)?;
    let Some((path, kind)) = key.get("Path").map_err(|_| cant_change())? else {
        return Ok(());
    };
    if !entries(&path).any(|e| same(e, bin)) {
        return Ok(());
    }
    key.set("Path", &without(&path, bin), kind)?;
    tell_windows();
    Ok(())
}

/// A trailing separator moves behind the new entry, so without() gives back the same PATH.
fn with(path: &str, bin: &Path) -> String {
    let bin = bin.display();
    if path.is_empty() {
        bin.to_string()
    } else if path.ends_with(';') {
        format!("{path}{bin};")
    } else {
        format!("{path};{bin}")
    }
}

/// Split by hand rather than with entries(), so the rest of PATH, empty entries included,
/// stays exactly as it was.
fn without(path: &str, bin: &Path) -> String {
    let kept: Vec<&str> = path.split(';').filter(|e| !same(e.trim(), bin)).collect();
    kept.join(";")
}

const NODE_CA: &str = "NODE_EXTRA_CA_CERTS";

/// Node ignores the Windows certificate store, so it learns about the local CA
/// through NODE_EXTRA_CA_CERTS. If the variable already points somewhere else,
/// it belongs to the user and is left alone.
pub fn trust_in_node(ca: &Path, on: bool) {
    let Some(key) = Key::open(HKEY_CURRENT_USER, USER_ENV, KEY_READ | KEY_WRITE) else {
        return;
    };
    let Ok(current) = key.get(NODE_CA) else {
        return;
    };
    let ours = current.as_ref().is_some_and(|(v, _)| same(v, ca));
    let changed = match (on, current.is_some()) {
        (true, false) => key.set(NODE_CA, &ca.display().to_string(), REG_SZ).is_ok(),
        (false, true) if ours => {
            let name = wide(NODE_CA);
            unsafe { RegDeleteValueW(key.0, name.as_ptr()) == 0 }
        }
        _ => false,
    };
    if changed {
        tell_windows();
    }
}

/// Finds a php that comes earlier in PATH than `bin`, such as XAMPP's. The
/// system PATH is searched before the user PATH, so a system entry wins even
/// when `bin` is present.
pub fn shadowed_by(paths: &Paths) -> Option<String> {
    first_before(&bin(paths), &["php.exe", "php.bat", "php.cmd"])
}

pub fn node_shadowed_by(ours: &Path) -> Option<String> {
    first_before(ours, &["node.exe"])
}

fn first_before(bin: &Path, files: &[&str]) -> Option<String> {
    let system = Key::open(HKEY_LOCAL_MACHINE, SYSTEM_ENV, KEY_READ)
        .and_then(|k| k.get("Path").ok().flatten())
        .map(|(p, _)| p)
        .unwrap_or_default();
    let user = user_path().map(|(p, _)| p).unwrap_or_default();
    for entry in entries(&system).chain(entries(&user)) {
        if same(entry, bin) {
            return None;
        }
        let dir = PathBuf::from(expand(entry));
        if files.iter().any(|f| dir.join(f).is_file()) {
            return Some(dir.display().to_string());
        }
    }
    None
}

fn user_path() -> Option<(String, u32)> {
    Key::open(HKEY_CURRENT_USER, USER_ENV, KEY_READ)?
        .get("Path")
        .ok()
        .flatten()
}

fn entries(path: &str) -> impl Iterator<Item = &str> {
    path.split(';').map(str::trim).filter(|e| !e.is_empty())
}

fn same(entry: &str, dir: &Path) -> bool {
    let dir = dir.display().to_string();
    entry.trim_end_matches('\\').to_lowercase() == dir.trim_end_matches('\\').to_lowercase()
}

fn cant_change() -> String {
    "Couldn't change your PATH.".into()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn expand(s: &str) -> String {
    let src = wide(s);
    let mut buf = vec![0u16; 1024];
    loop {
        let n =
            unsafe { ExpandEnvironmentStringsW(src.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if n == 0 {
            return s.to_string();
        }
        if n as usize <= buf.len() {
            return String::from_utf16_lossy(&buf[..n as usize - 1]);
        }
        buf.resize(n as usize, 0);
    }
}

// Explorer reloads the environment, so terminals started afterwards get the
// new PATH. Terminals that are already open keep the old one.
fn tell_windows() {
    let env = wide("Environment");
    let mut result = 0;
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            env.as_ptr() as LPARAM,
            SMTO_ABORTIFHUNG,
            3000,
            &mut result,
        );
    }
}

struct Key(HKEY);

impl Key {
    fn open(root: HKEY, sub: &str, access: REG_SAM_FLAGS) -> Option<Key> {
        let sub = wide(sub);
        let mut key: HKEY = std::ptr::null_mut();
        let err = unsafe { RegOpenKeyExW(root, sub.as_ptr(), 0, access, &mut key) };
        (err == 0).then_some(Key(key))
    }

    /// Returns the raw value, with any %VARS% left unexpanded, and its REG_*
    /// type, or None if there is no such value. Any other failure is an error, so
    /// an unreadable PATH is never taken for an empty one and written over.
    fn get(&self, name: &str) -> Result<Option<(String, u32)>, u32> {
        let name = wide(name);
        loop {
            let (mut kind, mut size) = (0u32, 0u32);
            let err = unsafe {
                RegQueryValueExW(
                    self.0,
                    name.as_ptr(),
                    std::ptr::null(),
                    &mut kind,
                    std::ptr::null_mut(),
                    &mut size,
                )
            };
            match err {
                0 => {}
                ERROR_FILE_NOT_FOUND => return Ok(None),
                e => return Err(e),
            }
            let mut buf = vec![0u16; size as usize / 2 + 1];
            let err = unsafe {
                RegQueryValueExW(
                    self.0,
                    name.as_ptr(),
                    std::ptr::null(),
                    &mut kind,
                    buf.as_mut_ptr() as *mut u8,
                    &mut size,
                )
            };
            match err {
                0 => {}
                // An installer can make PATH longer between the two calls.
                ERROR_MORE_DATA => continue,
                ERROR_FILE_NOT_FOUND => return Ok(None),
                e => return Err(e),
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            return Ok(Some((String::from_utf16_lossy(&buf[..len]), kind)));
        }
    }

    fn set(&self, name: &str, value: &str, kind: u32) -> Result<(), String> {
        let name = wide(name);
        let data = wide(value);
        let err = unsafe {
            RegSetValueExW(
                self.0,
                name.as_ptr(),
                0,
                kind,
                data.as_ptr() as *const u8,
                (data.len() * 2) as u32,
            )
        };
        if err == 0 {
            Ok(())
        } else {
            Err(cant_change())
        }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_ignores_case_and_trailing_slash() {
        let bin = Path::new(r"C:\ZenLocal\bin");
        assert!(same(r"c:\zenlocal\BIN\", bin));
        assert!(!same(r"C:\ZenLocal\bin2", bin));
        let found: Vec<_> = entries(r"C:\a;;  C:\ZenLocal\bin ;").collect();
        assert_eq!(found, [r"C:\a", r"C:\ZenLocal\bin"]);
    }

    #[test]
    fn turning_php_off_gives_back_the_same_path() {
        let bin = Path::new(r"C:\ZenLocal\bin");
        // The first is a new Windows account's PATH, trailing separator included.
        for path in [
            r"%USERPROFILE%\AppData\Local\Microsoft\WindowsApps;",
            r"C:\a",
            r"C:\a;;",
            ";",
            "",
        ] {
            let added = with(path, bin);
            assert!(entries(&added).any(|e| same(e, bin)), "{added}");
            assert!(!added.contains(";;") || path.contains(";;"), "{added}");
            assert_eq!(without(&added, bin), path, "{added}");
        }
    }

    #[test]
    fn a_missing_value_reads_as_none_and_a_long_one_whole() {
        let sub = r"Software\ZenLocal-test";
        let reg = |args: &[&str]| {
            std::process::Command::new("reg")
                .args(args)
                .output()
                .unwrap()
        };
        reg(&["add", &format!(r"HKCU\{sub}"), "/f"]);
        let key = Key::open(HKEY_CURRENT_USER, sub, KEY_READ | KEY_WRITE).unwrap();
        let missing = key.get("Path");
        let long = r"C:\Some\Tool;".repeat(500);
        key.set("Path", &long, REG_EXPAND_SZ).unwrap();
        let read = key.get("Path");
        drop(key);
        reg(&["delete", &format!(r"HKCU\{sub}"), "/f"]);

        assert_eq!(missing, Ok(None));
        assert_eq!(read, Ok(Some((long, REG_EXPAND_SZ))));
    }
}
