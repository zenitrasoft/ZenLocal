//! Windows Firewall and phone sharing. Apache listens on the network only while a project
//! is shared, and the first time it does Windows asks whether to let it. Cancelling that,
//! or answering it without admin rights, leaves rules that block Apache from then on, and
//! the phone just times out on the address in the QR code.

use std::net::Ipv4Addr;
use std::os::windows::process::CommandExt;
use std::process::Command;

use base64::Engine;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::config::Paths;

/// The rules for Apache. Windows writes the program path as Apache reported it, in any
/// case and sometimes with %VARIABLES%; -contains compares without case.
const RULES: &str = "(Get-NetFirewallApplicationFilter | Where-Object { $exe -contains [Environment]::ExpandEnvironmentVariables($_.Program) } | Get-NetFirewallRule)";

/// httpd.exe as the firewall sees it, first. A process started through the junction of
/// config::ascii_stack reports the real path, so that is the one a new rule has to name.
pub fn httpd(paths: &Paths) -> Vec<String> {
    let exe = paths.apache().join("bin").join("httpd.exe");
    let mut found = Vec::new();
    if let Ok(real) = std::fs::canonicalize(&exe) {
        let real = real.display().to_string();
        found.push(real.strip_prefix(r"\\?\").unwrap_or(&real).to_string());
    }
    let given = exe.display().to_string();
    if !found.iter().any(|f| f.eq_ignore_ascii_case(&given)) {
        found.push(given);
    }
    found
}

/// The firewall profile (Public, Private or Domain) of the network `ip` is on, if Windows
/// Firewall keeps other devices from reaching Apache there. None when it lets them in, when
/// there are no rules for Apache yet (Windows asks then), or when it can't tell.
pub fn blocking_profile(httpd: &[String], ip: Ipv4Addr) -> Option<String> {
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$exe = @({exe})
$if = (Get-NetIPAddress -IPAddress '{ip}').InterfaceIndex
$p = @{{ Public = 'Public'; Private = 'Private'; DomainAuthenticated = 'Domain' }}["$((Get-NetConnectionProfile -InterfaceIndex $if).NetworkCategory)"]
if (-not (Get-NetFirewallProfile -Name $p).Enabled) {{ exit }}
$rules = @({RULES} | Where-Object {{ $_.Enabled -eq 'True' -and $_.Direction -eq 'Inbound' }})
if ($rules.Count -eq 0) {{ exit }}
$here = @($rules | Where-Object {{ "$($_.Profile)" -match "Any|$p" }})
if ($here.Action -contains 'Block' -or $here.Action -notcontains 'Allow') {{ $p }}"#,
        exe = quoted(httpd)
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let profile = String::from_utf8_lossy(&out.stdout).trim().to_string();
    ["Public", "Private", "Domain"]
        .contains(&profile.as_str())
        .then_some(profile)
}

/// Drops the rules that block Apache on `profile` networks and lets it in there, after a
/// UAC prompt. This is what answering Windows' own question with Allow would have done.
pub fn allow(httpd: &[String], profile: &str) -> Result<(), String> {
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$exe = @({exe})
{RULES} | Where-Object {{ $_.Direction -eq 'Inbound' -and $_.Action -eq 'Block' -and "$($_.Profile)" -match 'Any|{profile}' }} | Remove-NetFirewallRule
New-NetFirewallRule -DisplayName 'Apache HTTP Server (ZenLocal)' -Direction Inbound -Action Allow -Program {first} -Profile {profile} | Out-Null"#,
        exe = quoted(httpd),
        first = quoted(&httpd[..1]),
    );
    // Encoded, so the paths need no quoting through Start-Process's argument list.
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
    let elevate = format!(
        "try {{ $p = Start-Process powershell.exe -ArgumentList '-NoProfile','-NonInteractive','-EncodedCommand','{encoded}' -Verb RunAs -WindowStyle Hidden -Wait -PassThru; exit $p.ExitCode }} catch {{ exit 1223 }}"
    );
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &elevate])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(crate::io_text)?;
    match status.code() {
        Some(0) => Ok(()),
        Some(1223) => {
            Err("Windows didn't allow the change, so the firewall still blocks Apache.".into())
        }
        _ => Err("Couldn't change Windows Firewall.".into()),
    }
}

fn quoted(paths: &[String]) -> String {
    paths
        .iter()
        .map(|p| format!("'{}'", p.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn a_new_rule_names_apache_by_its_real_path() {
        let base = std::env::temp_dir().join("zenlocal-firewall-ö");
        let _ = std::fs::remove_dir_all(&base);
        // As with an install under C:\Users\<non-ASCII>, reached from <root>\stack.
        let (real, root) = (base.join("install"), base.join("root"));
        let bin = real.join("apache").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(bin.join("httpd.exe"), "").unwrap();
        let link = root.join("stack");
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&real)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(made.success());

        let found = httpd(&Paths::new(link.clone(), root));
        let _ = std::fs::remove_dir_all(&base);
        let real_exe = bin.join("httpd.exe").display().to_string();
        let link_exe = link.join("apache").join("bin").join("httpd.exe");
        assert_eq!(found, [real_exe, link_exe.display().to_string()]);
        assert_eq!(quoted(&["C:\\it's".into()]), "'C:\\it''s'");
    }
}
