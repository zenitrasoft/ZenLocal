//! Maintains a block of `127.0.0.1 name.test` lines in the Windows hosts file.
//! Browsers resolve *.localhost by themselves, but PHP, Node, Postman and other
//! tools go through the OS resolver.
//!
//! Only administrators can write the hosts file, so writes go through a second
//! instance started elevated (UAC) with `--write-hosts`.

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

pub const WRITE_ARG: &str = "--write-hosts";

const BEGIN: &str = "# ZenLocal begin";
const END: &str = "# ZenLocal end";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn file() -> PathBuf {
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(windows).join(r"System32\drivers\etc\hosts")
}

pub fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

pub fn names() -> Vec<String> {
    names_in(&fs::read(file()).unwrap_or_default())
}

// Bytes rather than str, because Notepad may have saved the user's own
// comments in the ANSI code page instead of UTF-8, and every line outside the
// managed block has to be written back unchanged.
fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    let text = text.strip_suffix(b"\n").unwrap_or(text);
    text.split(|&b| b == b'\n')
        .filter(move |_| !text.is_empty())
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
}

fn is(line: &[u8], marker: &str) -> bool {
    line.trim_ascii() == marker.as_bytes()
}

fn names_in(text: &[u8]) -> Vec<String> {
    let mut inside = false;
    let mut names = Vec::new();
    for line in lines(text) {
        if is(line, BEGIN) {
            inside = true;
        } else if is(line, END) {
            inside = false;
        } else if inside {
            let line = String::from_utf8_lossy(line);
            if let Some(host) = line.split_whitespace().nth(1) {
                if let Some(name) = host.strip_suffix(".test") {
                    names.push(name.to_string());
                }
            }
        }
    }
    names
}

pub enum Error {
    Declined,
    Failed(String),
}

impl From<Error> for String {
    fn from(e: Error) -> String {
        match e {
            Error::Declined => "Windows didn't allow ZenLocal to update the hosts file.".into(),
            Error::Failed(e) => e,
        }
    }
}

/// Asks for elevation only when the block actually has to change.
pub fn sync(wanted: &[String]) -> Result<(), Error> {
    let mut wanted: Vec<String> = wanted
        .iter()
        .map(|n| n.to_lowercase())
        .filter(|n| valid(n))
        .collect();
    wanted.sort();
    wanted.dedup();

    let mut current = names();
    current.sort();
    if current == wanted {
        return Ok(());
    }

    // valid() leaves only [a-z0-9.-] in the names, so the exe path is the only
    // argument that can contain a quote.
    let exe = std::env::current_exe().map_err(|e| Error::Failed(crate::io_text(e)))?;
    let exe = exe.display().to_string().replace('\'', "''");
    let mut args = vec![format!("'{WRITE_ARG}'")];
    args.extend(wanted.iter().map(|n| format!("'{n}'")));
    let script = format!(
        "try {{ $p = Start-Process -FilePath '{exe}' -ArgumentList {} -Verb RunAs -WindowStyle Hidden -Wait -PassThru; exit $p.ExitCode }} catch {{ exit 1223 }}",
        args.join(",")
    );
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| Error::Failed(crate::io_text(e)))?;

    match status.code() {
        Some(0) => Ok(()),
        Some(1223) => Err(Error::Declined),
        _ => Err(Error::Failed("Couldn't update the hosts file.".into())),
    }
}

/// Runs in the elevated `--write-hosts` instance.
pub fn write(names: &[String]) -> std::io::Result<()> {
    let path = file();
    let text = rewrite(&fs::read(&path)?, names)?;
    fs::write(path, text)
}

fn rewrite(text: &[u8], names: &[String]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in lines(text) {
        if is(line, BEGIN) {
            inside = true;
        } else if is(line, END) {
            inside = false;
        } else if !inside {
            out.extend_from_slice(line);
            out.extend_from_slice(b"\r\n");
        }
    }
    // Without the end marker everything after BEGIN would be dropped, so
    // refuse to write anything.
    if inside {
        return Err(std::io::Error::other(format!(
            "{END} is missing from the hosts file"
        )));
    }

    while out.ends_with(b"\r\n\r\n") {
        out.truncate(out.len() - 2);
    }

    let names: Vec<&String> = names.iter().filter(|n| valid(n)).collect();
    if !names.is_empty() {
        if !out.is_empty() && !out.ends_with(b"\r\n\r\n") {
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(BEGIN.as_bytes());
        out.extend_from_slice(b"\r\n");
        for name in names {
            out.extend_from_slice(format!("127.0.0.1 {name}.test\r\n").as_bytes());
        }
        out.extend_from_slice(END.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // "müşteri" in windows-1254, which isn't valid UTF-8. Notepad may save the
    // file like this.
    const NOTE: &[u8] = b"# m\xfc\xfeteri sunucusu\r\n192.168.1.5 office\r\n";

    #[test]
    fn a_hosts_file_that_isnt_utf8() {
        let mut text = NOTE.to_vec();
        text.extend_from_slice(
            b"\r\n# ZenLocal begin\r\n127.0.0.1 blog.test\r\n# ZenLocal end\r\n",
        );
        assert_eq!(names_in(&text), ["blog"]);

        let out = rewrite(&text, &["blog".into(), "shop".into()]).unwrap();
        assert!(out.starts_with(NOTE), "the note changed");
        assert_eq!(names_in(&out), ["blog", "shop"]);

        assert_eq!(rewrite(&out, &[]).unwrap(), NOTE);
    }

    #[test]
    fn a_missing_end_line_touches_nothing() {
        let mut text = NOTE.to_vec();
        text.extend_from_slice(b"# ZenLocal begin\r\n127.0.0.1 blog.test\r\n10.0.0.1 nas\r\n");
        assert!(rewrite(&text, &["blog".into()]).is_err());
    }

    #[test]
    fn host_names() {
        for ok in ["blog", "my-shop", "my.shop", "site2"] {
            assert!(valid(ok), "{ok}");
        }
        for bad in ["", "my_shop", "-blog", "blog-", "a..b", ".blog", "My Site"] {
            assert!(!valid(bad), "{bad}");
        }
    }
}
