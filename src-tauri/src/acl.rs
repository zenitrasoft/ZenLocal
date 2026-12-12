//! C:\ZenLocal is on C:\ and inherits "Authenticated Users: Modify" from it, which would let
//! any account on the PC drop a PHP file into www, an ini into conf\php.d or an exe into bin
//! and have it run as the ZenLocal user. The folder gets a protected DACL instead: the
//! current user, SYSTEM and Administrators, nothing inherited.

use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_NONE_MAPPED, HANDLE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
    GetNamedSecurityInfoW, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    GetSecurityDescriptorDacl, GetTokenInformation, LookupAccountSidW, TokenUser, ACL,
    DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Setting the DACL rewrites the inherited ACEs of every file below, which takes a while
/// on a big www. The marker is written only after that finishes, so an interrupted run is
/// repeated on the next start.
const MARKER: &str = "conf\\restricted";

pub fn restrict(dir: &Path) -> io::Result<()> {
    if limited_to_another_account(dir) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the folder is limited to another Windows account",
        ));
    }
    fs::create_dir_all(dir.join("conf"))?;
    let user = sddl_name(&current_user()?)?;
    if dir.join(MARKER).exists() && restricted_to(&dacl(dir)?) == Some(user.as_str()) {
        return Ok(());
    }
    set_dacl(
        dir,
        &format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{user})"),
    )?;
    fs::write(dir.join(MARKER), "")
}

/// True when `restrict` gave the folder to an account other than this one, and that account
/// still exists. An administrator can still open such a folder, and taking it over would lock
/// out the account it was set up for. A deleted account's folder may be taken over.
pub fn limited_to_another_account(dir: &Path) -> bool {
    let (Ok(sddl), Ok(user)) = (dacl(dir), current_user().and_then(|s| sddl_name(&s))) else {
        return false;
    };
    restricted_to(&sddl).is_some_and(|owner| owner != user && account_exists(owner))
}

/// The one account that a protected DACL of SYSTEM, Administrators and that account, with full
/// access passed down, gives the folder to. That is the DACL `restrict` sets.
fn restricted_to(sddl: &str) -> Option<&str> {
    let rest = sddl.strip_prefix("D:")?;
    let (flags, aces) = rest.split_at(rest.find('(').unwrap_or(rest.len()));
    if !flags.contains('P') {
        return None;
    }
    let mut owner = None;
    for ace in aces.split(['(', ')']).filter(|a| !a.is_empty()) {
        let parts: Vec<&str> = ace.split(';').collect();
        let [kind, inherit, rights, _, _, sid] = parts[..] else {
            return None;
        };
        if sid == "SY" || sid == "BA" {
            continue;
        }
        let full =
            kind == "A" && rights == "FA" && inherit.contains("OI") && inherit.contains("CI");
        if !full || owner.is_some_and(|o| o != sid) {
            return None;
        }
        owner = Some(sid);
    }
    owner
}

/// Unknown only when Windows says no account has this SID. A domain controller that can't be
/// reached counts as the account existing.
fn account_exists(sid: &str) -> bool {
    let text: Vec<u16> = sid.encode_utf16().chain([0]).collect();
    let mut psid = null_mut();
    if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut psid) } == 0 {
        return true;
    }
    let (mut name, mut domain, mut kind) = (0, 0, 0);
    let found = unsafe {
        LookupAccountSidW(
            null(),
            psid,
            null_mut(),
            &mut name,
            null_mut(),
            &mut domain,
            &mut kind,
        )
    };
    let missing = found == 0 && unsafe { GetLastError() } == ERROR_NONE_MAPPED;
    unsafe { LocalFree(psid) };
    !missing
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

unsafe fn take_string(p: *mut u16) -> String {
    let len = (0..).take_while(|&i| *p.add(i) != 0).count();
    let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
    LocalFree(p.cast());
    s
}

fn current_user() -> io::Result<String> {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0;
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
        let mut buf = vec![0u8; len as usize];
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len);
        CloseHandle(token);
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid = null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut sid) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(take_string(sid))
    }
}

/// How the SID appears in an SDDL string read back from Windows. Well-known accounts get an
/// alias there, the built-in Administrator for example shows up as LA.
fn sddl_name(sid: &str) -> io::Result<String> {
    let sd = descriptor(&format!("D:(A;;FA;;;{sid})"))?;
    let text = unsafe { to_sddl(sd.0) }?;
    Ok(text
        .rsplit(';')
        .next()
        .unwrap_or(sid)
        .trim_end_matches(')')
        .to_string())
}

struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

fn descriptor(sddl: &str) -> io::Result<Descriptor> {
    let text: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
    let mut sd = null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Descriptor(sd))
}

unsafe fn to_sddl(sd: PSECURITY_DESCRIPTOR) -> io::Result<String> {
    let mut text = null_mut();
    let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(
        sd,
        SDDL_REVISION_1,
        DACL_SECURITY_INFORMATION,
        &mut text,
        null_mut(),
    );
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(take_string(text))
}

fn dacl(path: &Path) -> io::Result<String> {
    let name = wide(path);
    let mut sd = null_mut();
    let code = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let sd = Descriptor(sd);
    unsafe { to_sddl(sd.0) }
}

fn set_dacl(path: &Path, sddl: &str) -> io::Result<()> {
    let sd = descriptor(sddl)?;
    let mut present = 0;
    let mut defaulted = 0;
    let mut acl: *mut ACL = null_mut();
    if unsafe { GetSecurityDescriptorDacl(sd.0, &mut present, &mut acl, &mut defaulted) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let name = wide(path);
    let code = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            acl,
            null(),
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_protected_owner_system_and_admins_count() {
        let me = "S-1-5-21-1-2-3-1001";
        let ok = format!("D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{me})");
        assert_eq!(restricted_to(&ok), Some(me));
        assert_eq!(restricted_to(&ok.replacen("D:PAI", "D:AI", 1)), None);
        assert_eq!(
            restricted_to(&format!("{ok}(A;OICIID;0x1301bf;;;AU)")),
            None
        );
        assert_eq!(restricted_to(&format!("{ok}(A;OICI;FA;;;LG)")), None);
        assert_eq!(restricted_to("D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"), None);
    }

    #[test]
    fn a_folder_given_to_another_account_is_left_alone() {
        let dir = std::env::temp_dir().join("zenlocal-acl-other");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let user = sddl_name(&current_user().unwrap()).unwrap();
        let give_to = |who: &str| {
            let sddl = format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{who})");
            set_dacl(&dir, &sddl).unwrap();
        };

        // The built-in Guest account is on every PC.
        give_to("LG");
        assert!(limited_to_another_account(&dir));
        let err = restrict(&dir).unwrap_err();
        assert!(err.to_string().contains("another Windows account"), "{err}");
        assert_eq!(restricted_to(&dacl(&dir).unwrap()), Some("LG"));

        give_to("S-1-5-21-1-2-3-1001");
        assert!(!limited_to_another_account(&dir), "an account that is gone");
        give_to(&user);
        assert!(!limited_to_another_account(&dir), "our own");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restrict_reaches_files_but_not_junction_targets() {
        let base = std::env::temp_dir().join("zenlocal-acl-test");
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        let outside = base.join("outside");
        fs::create_dir_all(root.join("www").join("blog")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("www").join("blog").join("index.php"), "").unwrap();
        fs::write(outside.join("keep.txt"), "").unwrap();
        let linked = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(root.join("www").join("linked"))
            .arg(&outside)
            .output()
            .unwrap();
        assert!(linked.status.success());
        let outside_before = dacl(&outside.join("keep.txt")).unwrap();
        let user = sddl_name(&current_user().unwrap()).unwrap();
        // What C:\ hands down: Authenticated Users may modify.
        set_dacl(
            &root,
            &format!("D:(A;OICI;0x1301bf;;;AU)(A;OICI;FA;;;SY)(A;OICI;FA;;;{user})"),
        )
        .unwrap();
        let index = root.join("www").join("blog").join("index.php");
        assert!(dacl(&index).unwrap().contains(";AU)"));

        restrict(&root).unwrap();

        assert_eq!(restricted_to(&dacl(&root).unwrap()), Some(user.as_str()));
        let file = dacl(&index).unwrap();
        let who: Vec<&str> = file
            .split(['(', ')'])
            .filter(|ace| ace.contains(';'))
            .filter_map(|ace| ace.rsplit(';').next())
            .collect();
        assert!(who.contains(&user.as_str()), "{file}");
        assert!(
            who.iter().all(|w| ["SY", "BA", user.as_str()].contains(w)),
            "{file}"
        );
        assert_eq!(dacl(&outside.join("keep.txt")).unwrap(), outside_before);
        restrict(&root).unwrap();
        let _ = fs::remove_dir_all(&base);
    }
}
