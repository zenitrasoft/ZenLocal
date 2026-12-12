//! Mailpit catches the mail PHP sends. It runs alongside Apache.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use crate::config::Paths;
use crate::service::{listener_pid, port_owner};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// templates/php.ini hardcodes this as smtp_port, so change both together.
pub const SMTP_PORT: u16 = 1025;
pub const WEB_PORT: u16 = 8025;

pub fn inbox_url() -> String {
    format!("http://127.0.0.1:{WEB_PORT}/")
}

/// Returns None when a Mailpit of ours from an earlier run has the ports, which works just as
/// well.
pub fn start(paths: &Paths) -> Result<Option<Child>, String> {
    if held_by_our_mailpit([SMTP_PORT, WEB_PORT], paths)? {
        return Ok(None);
    }
    let dir = paths.root.join("mail");
    let cant_start = |e| format!("Mailpit couldn't start: {}", crate::io_text(e));
    fs::create_dir_all(&dir).map_err(cant_start)?;
    command(paths, &dir.join("mailpit.db"), SMTP_PORT, WEB_PORT)
        .spawn()
        .map_err(cant_start)
        .inspect(crate::procs::tie)
        .map(Some)
}

fn command(paths: &Paths, database: &Path, smtp: u16, web: u16) -> Command {
    let mut command = Command::new(paths.stack.join("mailpit").join("mailpit.exe"));
    command
        .arg("--smtp")
        .arg(format!("127.0.0.1:{smtp}"))
        .arg("--listen")
        .arg(format!("127.0.0.1:{web}"))
        .arg("--database")
        .arg(database)
        // Any other name is a web page reaching the inbox through the browser (DNS rebinding).
        // Mailpit compares the name without the port.
        .args(["--allowed-hosts", "127.0.0.1,localhost"])
        // Accept whatever credentials an app sends, such as the MAIL_PASSWORD
        // in a Laravel .env.
        .args(["--smtp-auth-accept-any", "--smtp-auth-allow-insecure"])
        .arg("--disable-version-check")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    command
}

/// Any other program on these ports would get the mail of every project, and the panel would
/// show its inbox as ours, so it's an error rather than something to share.
fn held_by_our_mailpit(ports: [u16; 2], paths: &Paths) -> Result<bool, String> {
    let mut held = false;
    for port in ports {
        let Some(owner) = port_owner(port) else {
            continue;
        };
        if !listener_pid(port).is_some_and(|pid| crate::procs::is_ours(pid, "mailpit.exe", paths)) {
            return Err(format!(
                "Port {port} is in use by {owner}, so Mailpit couldn't start and the mail your \
                 projects send won't reach this inbox. Close that program, then restart Apache."
            ));
        }
        held = true;
    }
    Ok(held)
}

pub fn unread() -> Option<u64> {
    let addr = SocketAddr::from(([127, 0, 0, 1], WEB_PORT));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(500))).ok()?;
    write!(
        s,
        "GET /api/v1/messages?limit=1 HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n"
    )
    .ok()?;
    let mut res = String::new();
    s.read_to_string(&mut res).ok()?;
    let body = res.split_once("\r\n\r\n")?.1;
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    json["unread"].as_u64()
}

const NOT_RUNNING: &str = "Mailpit isn't running. It starts together with Apache.";

fn api(path: &str) -> String {
    format!("http://127.0.0.1:{WEB_PORT}/api/v1/{path}")
}

async fn get(path: &str) -> Result<serde_json::Value, String> {
    let client = crate::versions::client()?;
    crate::versions::get_json(&client, &api(path))
        .await
        .map_err(|_| NOT_RUNNING.to_string())
}

fn person(v: &serde_json::Value) -> String {
    let name = v["Name"].as_str().unwrap_or("");
    let address = v["Address"].as_str().unwrap_or("");
    if name.is_empty() {
        address.to_string()
    } else {
        format!("{name} <{address}>")
    }
}

fn people(v: &serde_json::Value) -> String {
    let list = v.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter().map(person).collect::<Vec<_>>().join(", ")
}

// Mailpit IDs are alphanumeric. Anything else is rejected before it can end up
// in a URL path.
fn checked(id: &str) -> Result<&str, String> {
    if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric()) {
        Ok(id)
    } else {
        Err("That message doesn't exist.".into())
    }
}

#[derive(serde::Serialize)]
pub struct Summary {
    id: String,
    from: String,
    subject: String,
    snippet: String,
    date: String,
    read: bool,
    attachments: u64,
}

pub async fn list() -> Result<Vec<Summary>, String> {
    let json = get("messages?limit=100").await?;
    let list = json["messages"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    Ok(list
        .iter()
        .map(|m| Summary {
            id: m["ID"].as_str().unwrap_or("").into(),
            // Just the name here; message() gives the full address.
            from: match m["From"]["Name"].as_str() {
                Some(name) if !name.is_empty() => name.into(),
                _ => m["From"]["Address"].as_str().unwrap_or("").into(),
            },
            subject: m["Subject"].as_str().unwrap_or("").into(),
            snippet: m["Snippet"].as_str().unwrap_or("").into(),
            date: m["Created"].as_str().unwrap_or("").into(),
            read: m["Read"].as_bool().unwrap_or(true),
            attachments: m["Attachments"].as_u64().unwrap_or(0),
        })
        .collect())
}

#[derive(serde::Serialize)]
pub struct Attachment {
    name: String,
    size: u64,
    url: String,
}

#[derive(serde::Serialize)]
pub struct Message {
    subject: String,
    from: String,
    to: String,
    date: String,
    html: Option<String>,
    text: String,
    attachments: Vec<Attachment>,
}

fn part_url(id: &str, part: &str) -> String {
    api(&format!("message/{id}/part/{part}"))
}

/// Mailpit marks the message as read when it's fetched.
pub async fn message(id: &str) -> Result<Message, String> {
    let id = checked(id)?;
    let m = get(&format!("message/{id}")).await?;
    let parts = |key: &str| {
        m[key]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .to_vec()
    };

    let html = m["HTML"]
        .as_str()
        .filter(|h| !h.trim().is_empty())
        .map(|html| {
            let mut html = html.to_string();
            for part in parts("Inline") {
                if let (Some(cid), Some(part_id)) =
                    (part["ContentID"].as_str(), part["PartID"].as_str())
                {
                    html = html.replace(&format!("cid:{cid}"), &part_url(id, part_id));
                }
            }
            html
        });

    Ok(Message {
        subject: m["Subject"].as_str().unwrap_or("").into(),
        from: person(&m["From"]),
        to: people(&m["To"]),
        date: m["Date"].as_str().unwrap_or("").into(),
        html,
        text: m["Text"].as_str().unwrap_or("").into(),
        attachments: parts("Attachments")
            .iter()
            .map(|a| Attachment {
                name: a["FileName"].as_str().unwrap_or("attachment").into(),
                size: a["Size"].as_u64().unwrap_or(0),
                url: part_url(id, a["PartID"].as_str().unwrap_or("")),
            })
            .collect(),
    })
}

pub async fn delete_all() -> Result<(), String> {
    let client = crate::versions::client()?;
    let res = client
        .delete(api("messages"))
        .send()
        .await
        .map_err(|_| NOT_RUNNING.to_string())?;
    if res.status().is_success() {
        Ok(())
    } else {
        Err(format!("Mailpit answered {}", res.status()))
    }
}

/// Links in a message are opened externally only if they're http(s).
pub fn is_web_link(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::time::Instant;

    fn test_paths() -> Paths {
        Paths::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack"),
            std::env::temp_dir().join("zenlocal-mail-test"),
        )
    }

    fn free_port() -> u16 {
        TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    #[test]
    fn another_program_on_a_mail_port_is_reported() {
        let paths = test_paths();
        let (a, b) = (free_port(), free_port());
        assert_eq!(held_by_our_mailpit([a, b], &paths), Ok(false));

        let other = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let taken = other.local_addr().unwrap().port();
        let err = held_by_our_mailpit([a, taken], &paths).unwrap_err();
        assert!(err.contains(&format!("Port {taken}")), "{err}");
        assert!(
            err.contains(&format!("PID {}", std::process::id())),
            "{err}"
        );
    }

    /// The app's own Mailpit command on free ports, with its mail kept in memory.
    fn run_mailpit(paths: &Paths) -> (Child, u16, u16) {
        let (smtp, web) = (free_port(), free_port());
        let mailpit = command(paths, Path::new(""), smtp, web).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while (port_owner(smtp).is_none() || port_owner(web).is_none()) && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(100));
        }
        (mailpit, smtp, web)
    }

    fn held_while_running(paths: &Paths) -> Result<bool, String> {
        let (mut mailpit, smtp, web) = run_mailpit(paths);
        let held = held_by_our_mailpit([smtp, web], paths);
        let _ = mailpit.kill();
        let _ = mailpit.wait();
        held
    }

    #[test]
    #[ignore = "needs Mailpit from `npm run fetch-stack`"]
    fn the_inbox_answers_only_its_own_names() {
        let (mut mailpit, _, web) = run_mailpit(&test_paths());
        let status = |host: &str| {
            let mut s = TcpStream::connect(("127.0.0.1", web)).unwrap();
            write!(s, "GET /api/v1/messages HTTP/1.0\r\nHost: {host}\r\n\r\n").unwrap();
            let mut res = String::new();
            s.read_to_string(&mut res).unwrap();
            res.lines().next().unwrap_or_default().to_string()
        };
        // unread() leaves the port out of Host, reqwest puts it in.
        let answers = [
            "127.0.0.1".to_string(),
            format!("127.0.0.1:{web}"),
            format!("localhost:{web}"),
            format!("evil.example:{web}"),
        ]
        .map(|host| (status(&host), host));
        let _ = mailpit.kill();
        let _ = mailpit.wait();

        for (status, host) in answers {
            let want = if host.starts_with("evil") {
                " 403 "
            } else {
                " 200 "
            };
            assert!(status.contains(want), "{host}: {status}");
        }
    }

    #[test]
    #[ignore = "needs Mailpit from `npm run fetch-stack`"]
    fn a_mailpit_of_ours_is_left_running() {
        let stack = fs::canonicalize(test_paths().stack).unwrap();
        let stack = PathBuf::from(stack.to_str().unwrap().trim_start_matches(r"\\?\"));
        let root = std::env::temp_dir().join("zenlocal-mail-test");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let direct = held_while_running(&Paths::new(stack.clone(), root.clone()));

        // config::ascii_stack runs a stack under C:\Users\<non-ASCII> through this junction.
        let link = root.join("stack");
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&stack)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(made.success());
        let through_link = held_while_running(&Paths::new(link.clone(), root.clone()));
        fs::remove_dir(&link).unwrap();
        let _ = fs::remove_dir_all(&root);

        assert_eq!(direct, Ok(true));
        assert_eq!(through_link, Ok(true));
    }
}
