//! Servers are put in a job object with JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, and the job
//! handle stays open until ZenLocal exits. If ZenLocal crashes, is killed from Task Manager
//! or gets Ctrl+C, Windows closes the handle and ends the servers with it, so they don't
//! keep holding their ports.

use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::Child;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};

use crate::config::Paths;

// Kept as usize because HANDLE is a raw pointer and isn't Sync. 0 means the job
// couldn't be created.
static JOB: OnceLock<usize> = OnceLock::new();

fn job() -> Option<HANDLE> {
    let job = *JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return 0;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let set = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if set == 0 {
            CloseHandle(job);
            return 0;
        }
        job as usize
    });
    (job != 0).then_some(job as HANDLE)
}

/// Processes that `child` starts later, such as Apache's worker, inherit the job.
pub fn tie(child: &Child) {
    if let Some(job) = job() {
        unsafe {
            AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE);
        }
    }
}

/// Ends servers left behind by an earlier instance, either an older version or one that
/// was killed before the job existed. Call it only at startup, before this instance has
/// spawned anything, or it will end this instance's own servers too.
pub fn stop_leftovers(paths: &Paths) {
    let found = leftovers(paths);
    if found.is_empty() {
        return;
    }

    if found.iter().any(|(_, name)| name == "mariadbd.exe") {
        crate::service::shut_down_mariadb(paths);
    }
    for (pid, name) in &found {
        let wait = if name == "mariadbd.exe" { 15_000 } else { 0 };
        end(*pid, wait);
    }
    let _ = std::fs::remove_file(paths.logs().join("httpd.pid"));
}

fn end(pid: u32, wait_ms: u32) {
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pid);
        if process.is_null() {
            return;
        }
        // Anything other than WAIT_OBJECT_0 (0) means it's still running.
        if WaitForSingleObject(process, wait_ms) != 0 {
            TerminateProcess(process, 1);
            WaitForSingleObject(process, 5_000);
        }
        CloseHandle(process);
    }
}

const SERVERS: [&str; 3] = ["httpd.exe", "mariadbd.exe", "mailpit.exe"];

/// Only processes whose image is under `stack` or `root` count, so another Apache or
/// MySQL install on the machine is never touched.
fn leftovers(paths: &Paths) -> Vec<(u32, String)> {
    running_from(&our_dirs(paths), |name, _| SERVERS.contains(&name))
}

/// Programs from `stack` that ZenLocal didn't start, such as PHP or Composer run from a
/// terminal. Windows locks their files, so an update can't replace them.
pub fn others_in_stack(paths: &Paths) -> Vec<(u32, String)> {
    let me = std::process::id();
    running_from(&stack_dirs(paths), |name, parent| {
        !SERVERS.contains(&name) && parent != me
    })
}

/// Called with the lowercase file name and the parent's pid.
fn running_from(dirs: &[String], wanted: impl Fn(&str, u32) -> bool) -> Vec<(u32, String)> {
    let mut found = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return found;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase();
            if wanted(&name, entry.th32ParentProcessID) {
                if let Some(exe) = image(entry.th32ProcessID) {
                    let exe = exe.to_lowercase();
                    if dirs.iter().any(|dir| exe.starts_with(dir.as_str())) {
                        found.push((entry.th32ProcessID, name));
                    }
                }
            }
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    found
}

fn image(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
        CloseHandle(process);
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// True when `pid` runs `exe` from `stack` or `root`. A process of another account can't be
/// opened, so it never counts.
pub fn is_ours(pid: u32, exe: &str, paths: &Paths) -> bool {
    let Some(image) = image(pid).map(|i| i.to_lowercase()) else {
        return false;
    };
    let in_ours = our_dirs(paths)
        .iter()
        .any(|dir| image.starts_with(dir.as_str()));
    in_ours && image.ends_with(&format!("\\{exe}"))
}

/// A process started through the junction of config::ascii_stack has the real path as its
/// image name, so the folder the junction points to counts too.
fn our_dirs(paths: &Paths) -> Vec<String> {
    let mut dirs = stack_dirs(paths);
    dirs.push(plain(&paths.root));
    dirs
}

fn stack_dirs(paths: &Paths) -> Vec<String> {
    let mut dirs = vec![plain(&paths.stack)];
    if let Ok(real) = std::fs::canonicalize(&paths.stack) {
        dirs.push(plain(&real));
    }
    dirs
}

/// The trailing backslash keeps C:\ZenLocal from prefix-matching C:\ZenLocalOld.
fn plain(dir: &Path) -> String {
    let s = dir.to_string_lossy().to_lowercase();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    format!("{}\\", s.trim_end_matches('\\'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[test]
    fn paths_compare_plainly() {
        assert_eq!(plain(Path::new(r"\\?\C:\ZenLocal")), r"c:\zenlocal\");
        assert_eq!(plain(Path::new(r"C:\ZenLocal\")), r"c:\zenlocal\");
    }

    // The job lives as long as the test process, so kill-on-close itself isn't tested here.
    #[test]
    fn a_tied_process_is_found_and_ended() {
        let root = std::env::temp_dir().join("zenlocal-procs-test");
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("stack").join("mailpit");
        std::fs::create_dir_all(&bin).unwrap();
        // ping stands in for Mailpit. leftovers() only looks at the image name and path.
        let ping = PathBuf::from(std::env::var("SystemRoot").unwrap())
            .join("System32")
            .join("PING.EXE");
        std::fs::copy(ping, bin.join("mailpit.exe")).unwrap();
        let mut child = Command::new(bin.join("mailpit.exe"))
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        tie(&child);

        let paths = Paths::new(root.join("stack"), root.join("data-root"));
        let found = leftovers(&paths);
        assert!(found.iter().any(|(pid, _)| *pid == child.id()), "{found:?}");

        let started = Instant::now();
        stop_leftovers(&paths);
        assert!(leftovers(&paths).is_empty());
        let _ = child.wait();
        assert!(started.elapsed() < Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_server_run_through_the_stack_junction_is_found() {
        let base = std::env::temp_dir().join("zenlocal-procs-junction");
        let _ = std::fs::remove_dir_all(&base);
        // As with an install under C:\Users\<non-ASCII>, reached from <root>\stack.
        let (real, root) = (base.join("install"), base.join("root"));
        std::fs::create_dir_all(real.join("mailpit")).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let ping = PathBuf::from(std::env::var("SystemRoot").unwrap())
            .join("System32")
            .join("PING.EXE");
        std::fs::copy(ping, real.join("mailpit").join("mailpit.exe")).unwrap();
        let link = root.join("stack");
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&real)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(made.success());
        let mut child = Command::new(link.join("mailpit").join("mailpit.exe"))
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();

        let paths = Paths::new(link.clone(), root.clone());
        let found = leftovers(&paths);
        let ours = is_ours(child.id(), "mailpit.exe", &paths);
        let _ = child.kill();
        let _ = child.wait();
        std::fs::remove_dir(&link).unwrap();
        let _ = std::fs::remove_dir_all(&base);
        assert!(found.iter().any(|(pid, _)| *pid == child.id()), "{found:?}");
        assert!(ours);
    }

    #[test]
    fn programs_run_from_a_terminal_hold_up_an_update() {
        let base = std::env::temp_dir().join("zenlocal-procs-others");
        let _ = std::fs::remove_dir_all(&base);
        let (stack, root) = (base.join("stack"), base.join("root"));
        let ping = PathBuf::from(std::env::var("SystemRoot").unwrap())
            .join("System32")
            .join("PING.EXE");
        for dir in ["php", "mailpit"] {
            std::fs::create_dir_all(stack.join(dir)).unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        std::fs::copy(&ping, stack.join("php").join("php.exe")).unwrap();
        std::fs::copy(&ping, stack.join("mailpit").join("mailpit.exe")).unwrap();

        // As from a terminal, so their parent is cmd and not this process.
        let from_terminal = |dir: &str, exe: &str| {
            Command::new("cmd")
                .args(["/C", &format!(".\\{exe}"), "-n", "60", "127.0.0.1"])
                .current_dir(stack.join(dir))
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let terminals = [
            from_terminal("php", "php.exe"),
            from_terminal("mailpit", "mailpit.exe"),
        ];
        let mut ours = Command::new(stack.join("php").join("php.exe"))
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();

        let paths = Paths::new(stack.clone(), root);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut found = others_in_stack(&paths);
        while found.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            found = others_in_stack(&paths);
        }
        for terminal in &terminals {
            let _ = Command::new("taskkill")
                .args(["/PID", &terminal.id().to_string(), "/T", "/F"])
                .stdout(std::process::Stdio::null())
                .status();
        }
        let _ = ours.kill();
        let _ = ours.wait();
        std::thread::sleep(Duration::from_millis(300));
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].1, "php.exe");
        assert_ne!(found[0].0, ours.id());
    }
}
