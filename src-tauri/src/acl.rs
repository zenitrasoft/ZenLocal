//! C:\ZenLocal is on C:\ and inherits "Authenticated Users: Modify" from it, which would let
//! any account on the PC drop a PHP file into www, an ini into conf\php.d or an exe into bin
//! and have it run as the ZenLocal user. The folder gets a protected DACL instead: the
//! current user, SYSTEM and Administrators, nothing inherited.

use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW,
    SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    GetSecurityDescriptorDacl, GetTokenInformation, TokenUser, ACL, DACL_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Setting the DACL rewrites the inherited ACEs of every file below, which takes a while
/// on a big www. The marker is written only after that finishes, so an interrupted run is
/// repeated on the next start.
const MARKER: &str = "conf\\restricted";

pub fn restrict(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir.join("conf"))?;
    let user = sddl_name(&current_user()?)?;
    if dir.join(MARKER).exists() && is_restricted(&dacl(dir)?, &user) {
        return Ok(());
    }
    set_dacl(
        dir,
        &format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{user})"),
    )?;
    fs::write(dir.join(MARKER), "")
}

/// True when the DACL is protected and only SYSTEM, Administrators and `user` appear in it.
fn is_restricted(sddl: &str, user: &str) -> bool {
    let Some(rest) = sddl.strip_prefix("D:") else {
        return false;
    };
    let (flags, aces) = rest.split_at(rest.find('(').unwrap_or(rest.len()));
    if !flags.contains('P') {
        return false;
    }
    let mut user_has_full = false;
    for ace in aces.split(['(', ')']).filter(|a| !a.is_empty()) {
        let parts: Vec<&str> = ace.split(';').collect();
        let [kind, inherit, rights, _, _, sid] = parts[..] else {
            return false;
        };
        if sid != "SY" && sid != "BA" && sid != user {
            return false;
        }
        if sid == user && kind == "A" && rights == "FA" {
            user_has_full |= inherit.contains("OI") && inherit.contains("CI");
        }
    }
    user_has_full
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
        assert!(is_restricted(&ok, me));
        assert!(!is_restricted(&ok.replacen("D:PAI", "D:AI", 1), me));
        assert!(!is_restricted(&format!("{ok}(A;OICIID;0x1301bf;;;AU)"), me));
        assert!(!is_restricted("D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)", me));
        assert!(!is_restricted(&ok, "S-1-5-21-1-2-3-1002"));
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

        assert!(is_restricted(&dacl(&root).unwrap(), &user));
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
