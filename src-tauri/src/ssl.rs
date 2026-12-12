//! A local CA, trusted only in the CurrentUser root store, and the site
//! certificate it signs for localhost and every project.
//!
//! The CA is name-constrained to localhost, .test and loopback addresses, so a
//! leaked key can't be used to impersonate a real site.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;

use chrono::{Datelike, Days, Local, NaiveDate};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateRevocationListParams, CidrSubnet,
    CrlDistributionPoint, DistinguishedName, DnType, ExtendedKeyUsagePurpose, GeneralSubtree, IsCa,
    Issuer, KeyIdMethod, KeyPair, KeyUsagePurpose, NameConstraints, SanType, SerialNumber,
};
use sha1::{Digest, Sha1};

use crate::config::Paths;

pub const CA_NAME: &str = "ZenLocal Development CA";
pub const CRL_URL_PATH: &str = "/zenlocal-ca.crl";

fn dir(paths: &Paths) -> PathBuf {
    paths.conf().join("ssl")
}
pub fn ca_cert(paths: &Paths) -> PathBuf {
    dir(paths).join("ca.crt")
}
// A directory of its own, because Apache serves the whole directory and the
// keys must not be in it.
pub fn crl(paths: &Paths) -> PathBuf {
    paths.conf().join("crl").join("ca.crl")
}
pub fn bundle(paths: &Paths) -> PathBuf {
    dir(paths).join("cacert.pem")
}
fn ca_key(paths: &Paths) -> PathBuf {
    dir(paths).join("ca.key")
}
pub fn site_cert(paths: &Paths) -> PathBuf {
    dir(paths).join("site.crt")
}
pub fn site_key(paths: &Paths) -> PathBuf {
    dir(paths).join("site.key")
}
pub fn unknown_cert(paths: &Paths) -> PathBuf {
    dir(paths).join("unknown.crt")
}
pub fn unknown_key(paths: &Paths) -> PathBuf {
    dir(paths).join("unknown.key")
}
fn site_names(paths: &Paths) -> PathBuf {
    dir(paths).join("site.names")
}

fn text(e: rcgen::Error) -> String {
    format!("Couldn't make the certificate: {e}")
}

fn authority(paths: &Paths) -> Result<(String, KeyPair), String> {
    if let (Ok(cert), Ok(key)) = (
        fs::read_to_string(ca_cert(paths)),
        fs::read_to_string(ca_key(paths)),
    ) {
        if let Ok(key) = KeyPair::from_pem(&key) {
            return Ok((cert, key));
        }
    }

    let mut params = CertificateParams::default();
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, CA_NAME);
    name.push(DnType::OrganizationName, "ZenLocal");
    params.distinguished_name = name;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.name_constraints = Some(NameConstraints {
        permitted_subtrees: vec![
            GeneralSubtree::DnsName("localhost".into()),
            GeneralSubtree::DnsName("test".into()),
            GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix([127, 0, 0, 0], 8)),
            GeneralSubtree::IpAddress(CidrSubnet::from_v6_prefix(
                Ipv6Addr::LOCALHOST.octets(),
                128,
            )),
        ],
        excluded_subtrees: Vec::new(),
    });
    let today = Local::now().date_naive();
    let day = |d: NaiveDate| rcgen::date_time_ymd(d.year(), d.month() as u8, d.day() as u8);
    params.not_before = day(today - Days::new(1));
    params.not_after = day(today + Days::new(3650));

    let key = KeyPair::generate().map_err(text)?;
    let cert = params.self_signed(&key).map_err(text)?;
    fs::create_dir_all(dir(paths)).map_err(crate::io_text)?;
    fs::write(ca_key(paths), key.serialize_pem()).map_err(crate::io_text)?;
    fs::write(ca_cert(paths), cert.pem()).map_err(crate::io_text)?;
    Ok((cert.pem(), key))
}

/// Called on every start, so new projects get covered and the 365-day
/// certificate never runs out.
pub fn make_site_cert(paths: &Paths, projects: &[String], http_port: u16) -> Result<(), String> {
    let (ca, ca_key) = authority(paths)?;
    let issuer = Issuer::from_ca_cert_pem(&ca, ca_key).map_err(text)?;

    let names: Vec<String> = projects
        .iter()
        .filter(|n| crate::hosts::valid(n))
        .map(|n| n.to_lowercase())
        .collect();
    // projects.localhost is the ServerName of the project vhost. No browser
    // ever asks for it, but Apache logs AH01909 on start if the certificate
    // doesn't include it.
    let mut params = CertificateParams::new(vec![
        "localhost".to_string(),
        "projects.localhost".to_string(),
    ])
    .map_err(text)?;
    for name in &names {
        for tld in ["localhost", "test"] {
            let host = format!("{name}.{tld}").try_into().map_err(text)?;
            params.subject_alt_names.push(SanType::DnsName(host));
        }
    }
    params
        .subject_alt_names
        .push(SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    params
        .subject_alt_names
        .push(SanType::IpAddress(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, "localhost");
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.use_authority_key_identifier_extension = true;
    // Schannel clients such as curl.exe reject the certificate when they can't
    // check revocation, so point them at an empty CRL that Apache serves.
    params.crl_distribution_points = vec![CrlDistributionPoint {
        uris: vec![format!("http://127.0.0.1:{http_port}{CRL_URL_PATH}")],
    }];
    let today = Local::now().date_naive();
    let day = |d: NaiveDate| rcgen::date_time_ymd(d.year(), d.month() as u8, d.day() as u8);
    params.not_before = day(today - Days::new(1));
    params.not_after = day(today + Days::new(365));

    let key = KeyPair::generate().map_err(text)?;
    let cert = params.signed_by(&key, &issuer).map_err(text)?;
    fs::write(site_key(paths), key.serialize_pem()).map_err(crate::io_text)?;
    fs::write(site_cert(paths), cert.pem()).map_err(crate::io_text)?;
    fs::write(site_names(paths), names.join("\n")).map_err(crate::io_text)?;

    let list = CertificateRevocationListParams {
        this_update: day(today - Days::new(1)),
        next_update: day(today + Days::new(365)),
        crl_number: SerialNumber::from(Local::now().timestamp() as u64),
        issuing_distribution_point: None,
        revoked_certs: Vec::new(),
        key_identifier_method: KeyIdMethod::Sha256,
    }
    .signed_by(&issuer)
    .map_err(text)?;
    let crl = crl(paths);
    fs::create_dir_all(crl.parent().unwrap()).map_err(crate::io_text)?;
    fs::write(&crl, list.der()).map_err(crate::io_text)?;

    // PHP doesn't look at the Windows store. php.ini points curl.cainfo at
    // this copy of its own bundle with the local CA added.
    let public =
        fs::read_to_string(paths.stack.join("cacert").join("cacert.pem")).unwrap_or_default();
    fs::write(
        bundle(paths),
        format!("{}\n{CA_NAME}\n{ca}", public.trim_end()),
    )
    .map_err(crate::io_text)?;
    make_unknown_cert(paths)
}

/// For the default (first) HTTPS vhost, which refuses any name that no other
/// vhost matches. It's self-signed because unknown.invalid is outside the CA's
/// name constraints. Since the vhost only ever rejects requests, it doesn't
/// matter that nothing trusts it, but the name has to match its ServerName.
fn make_unknown_cert(paths: &Paths) -> Result<(), String> {
    let mut params = CertificateParams::new(vec!["unknown.invalid".to_string()]).map_err(text)?;
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, "unknown.invalid");
    let today = Local::now().date_naive();
    let day = |d: NaiveDate| rcgen::date_time_ymd(d.year(), d.month() as u8, d.day() as u8);
    params.not_before = day(today - Days::new(1));
    params.not_after = day(today + Days::new(365));
    let key = KeyPair::generate().map_err(text)?;
    let cert = params.self_signed(&key).map_err(text)?;
    fs::write(unknown_key(paths), key.serialize_pem()).map_err(crate::io_text)?;
    fs::write(unknown_cert(paths), cert.pem()).map_err(crate::io_text)
}

pub fn covers(paths: &Paths, project: &str) -> bool {
    let project = project.to_lowercase();
    fs::read_to_string(site_names(paths)).is_ok_and(|names| names.lines().any(|n| n == project))
}

pub enum Error {
    Declined,
    Failed(String),
}

impl From<Error> for String {
    fn from(e: Error) -> String {
        match e {
            Error::Declined => {
                "Windows didn't trust ZenLocal's certificate, so HTTPS stays off.".into()
            }
            Error::Failed(e) => e,
        }
    }
}

fn der(pem: &str) -> Vec<u8> {
    rustls::pki_types::pem::PemObject::from_pem_slice(pem.as_bytes())
        .map(|c: rustls::pki_types::CertificateDer| c.to_vec())
        .unwrap_or_default()
}

pub fn trusted(paths: &Paths) -> bool {
    fs::read_to_string(ca_cert(paths)).is_ok_and(|ca| store::has(&der(&ca)))
}

pub fn trust(paths: &Paths) -> Result<(), Error> {
    let (ca, _) = authority(paths).map_err(Error::Failed)?;
    let der = der(&ca);
    if store::has(&der) {
        return Ok(());
    }
    store::add(&der)
}

mod store {
    use super::{front, Digest, Error, Sha1};
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_CANCELLED};
    use windows_sys::Win32::Security::Cryptography::*;

    fn open() -> HCERTSTORE {
        let name: Vec<u16> = "Root\0".encode_utf16().collect();
        unsafe {
            CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W,
                0,
                0,
                CERT_SYSTEM_STORE_CURRENT_USER,
                name.as_ptr().cast(),
            )
        }
    }

    pub fn has(der: &[u8]) -> bool {
        let store = open();
        if store.is_null() {
            return false;
        }
        let hash = Sha1::digest(der);
        let blob = CRYPT_INTEGER_BLOB {
            cbData: hash.len() as u32,
            pbData: hash.as_ptr() as *mut u8,
        };
        unsafe {
            let found = CertFindCertificateInStore(
                store,
                X509_ASN_ENCODING,
                0,
                CERT_FIND_SHA1_HASH,
                (&blob as *const CRYPT_INTEGER_BLOB).cast(),
                std::ptr::null(),
            );
            if !found.is_null() {
                CertFreeCertificateContext(found);
            }
            CertCloseStore(store, 0);
            !found.is_null()
        }
    }

    pub fn add(der: &[u8]) -> Result<(), Error> {
        let store = open();
        if store.is_null() {
            return Err(Error::Failed(
                "Couldn't open Windows' certificate store.".into(),
            ));
        }
        let _front = front::Watch::start();
        unsafe {
            let ok = CertAddEncodedCertificateToStore(
                store,
                X509_ASN_ENCODING,
                der.as_ptr(),
                der.len() as u32,
                CERT_STORE_ADD_USE_EXISTING,
                std::ptr::null_mut(),
            );
            let err = GetLastError();
            CertCloseStore(store, 0);
            match (ok, err) {
                (0, ERROR_CANCELLED) => Err(Error::Declined),
                (0, _) => Err(Error::Failed(format!(
                    "Windows couldn't add ZenLocal's certificate (Windows error {err})."
                ))),
                _ => Ok(()),
            }
        }
    }
}

// The root store's confirmation dialog has no owner and opens behind the main
// window. It belongs to the thread that adds the certificate, so a watcher
// thread looks for it among that thread's windows and brings it to the front.
mod front {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumThreadWindows, GetClassNameW, IsWindowVisible, SetForegroundWindow,
    };

    pub struct Watch(Arc<AtomicBool>);

    impl Watch {
        pub fn start() -> Watch {
            let done = Arc::new(AtomicBool::new(false));
            let stop = done.clone();
            let thread = unsafe { GetCurrentThreadId() };
            thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(10);
                while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
                    let mut found: HWND = std::ptr::null_mut();
                    unsafe {
                        EnumThreadWindows(thread, Some(dialog), &mut found as *mut HWND as LPARAM)
                    };
                    if !found.is_null() {
                        unsafe {
                            SetForegroundWindow(found);
                            BringWindowToTop(found);
                        }
                        return;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            });
            Watch(done)
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    // #32770 is the predefined window class for dialog boxes.
    unsafe extern "system" fn dialog(hwnd: HWND, found: LPARAM) -> BOOL {
        let mut class = [0u16; 16];
        let len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
        let is_dialog = String::from_utf16_lossy(&class[..len.max(0) as usize]) == "#32770";
        if is_dialog && unsafe { IsWindowVisible(hwnd) } != 0 {
            unsafe { *(found as *mut HWND) = hwnd };
            return 0;
        }
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_cert_covers_the_projects() {
        let root = std::env::temp_dir().join("zenlocal-ssl-test");
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::new(PathBuf::from("."), root.clone());
        let projects = ["Blog".to_string(), "has space".to_string()];
        make_site_cert(&paths, &projects, 80).unwrap();
        assert!(crl(&paths).exists());
        assert!(fs::read_to_string(bundle(&paths))
            .unwrap()
            .ends_with(&fs::read_to_string(ca_cert(&paths)).unwrap()));
        assert!(covers(&paths, "blog"));
        assert!(!covers(&paths, "has space"));
        assert!(site_key(&paths).exists());
        assert!(unknown_cert(&paths).exists() && unknown_key(&paths).exists());

        let ca = fs::read_to_string(ca_cert(&paths)).unwrap();
        let first = fs::read_to_string(site_cert(&paths)).unwrap();
        make_site_cert(&paths, &["shop".to_string()], 80).unwrap();
        assert_eq!(ca, fs::read_to_string(ca_cert(&paths)).unwrap());
        assert_ne!(first, fs::read_to_string(site_cert(&paths)).unwrap());
        assert!(covers(&paths, "shop") && !covers(&paths, "blog"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "starts Apache with HTTPS from the downloaded stack"]
    fn apache_finds_its_names_in_certs() {
        use crate::config::Settings;
        use crate::service::{Service, Services};

        let root = std::env::temp_dir().join("zenlocal-ssl-apache-test");
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stack"),
            root.clone(),
        );
        fs::create_dir_all(root.join("www").join("shop")).unwrap();
        fs::write(
            root.join("www").join("shop").join("index.php"),
            "<?php echo 'shop';",
        )
        .unwrap();
        // Opcache's shared memory clashes with the PHP of a running ZenLocal,
        // and Apache would exit right away.
        fs::create_dir_all(paths.conf().join("php.d")).unwrap();
        fs::write(
            paths.conf().join("php.d").join("test.ini"),
            "opcache.enable = 0\n",
        )
        .unwrap();
        let settings = Settings {
            http_port: 8188,
            https: true,
            https_port: 8446,
            ..Default::default()
        };
        let mut services = Services::default();
        let started = services
            .start(Service::Apache, &paths, &settings)
            .map_err(|e| e.message);
        let curl = |host: &str| {
            let out = std::process::Command::new("curl.exe")
                .args([
                    "-s",
                    "-o",
                    "NUL",
                    "-w",
                    "%{http_code}",
                    "--ssl-no-revoke",
                    "--cacert",
                ])
                .arg(ca_cert(&paths))
                .args([
                    "--resolve",
                    &format!("{host}:8446:127.0.0.1"),
                    &format!("https://{host}:8446/"),
                ])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let shop = curl("shop.test");
        let other = curl("example.test");

        // No --ssl-no-revoke this time, so Schannel's revocation check has to
        // pass using the CRL that Apache serves.
        let revoke = std::process::Command::new("curl.exe")
            .args(["-s", "-S", "-o", "NUL", "-w", "%{http_code}", "--cacert"])
            .arg(ca_cert(&paths))
            .args([
                "--resolve",
                "shop.test:8446:127.0.0.1",
                "https://shop.test:8446/",
            ])
            .output()
            .unwrap();
        let revoke = String::from_utf8_lossy(&revoke.stdout).into_owned()
            + &String::from_utf8_lossy(&revoke.stderr);
        let php = std::process::Command::new(paths.php().join("php.exe"))
            .env("PHPRC", paths.conf())
            .args(["-r", "$c = curl_init('https://shop.test:8446/'); curl_setopt($c, CURLOPT_RESOLVE, ['shop.test:8446:127.0.0.1']); curl_setopt($c, CURLOPT_RETURNTRANSFER, true); echo curl_exec($c) === false ? curl_error($c) : 'ok';"])
            .output()
            .unwrap();
        let php = String::from_utf8_lossy(&php.stdout).into_owned();
        let node = std::process::Command::new("node")
            .env("NODE_EXTRA_CA_CERTS", ca_cert(&paths))
            .args(["-e", "fetch('https://localhost:8446/').then(r => console.log(r.status), e => console.log(e.cause?.code ?? e.message))"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_else(|_| "no node".into());
        let crl = std::process::Command::new("curl.exe")
            .args([
                "-s",
                "-o",
                "NUL",
                "-w",
                "%{http_code} %{content_type}",
                "http://127.0.0.1:8188/zenlocal-ca.crl",
            ])
            .output()
            .unwrap();
        let crl = String::from_utf8_lossy(&crl.stdout).into_owned();
        let key = std::process::Command::new("curl.exe")
            .args([
                "-s",
                "-o",
                "NUL",
                "-w",
                "%{http_code}",
                "http://127.0.0.1:8188/zenlocal-ca.crl/../ssl/ca.key",
            ])
            .output()
            .unwrap();
        let key = String::from_utf8_lossy(&key.stdout).into_owned();
        services.stop(Service::Apache, &paths);
        let log =
            fs::read_to_string(root.join("logs").join("apache_error.log")).unwrap_or_default();
        let _ = fs::remove_dir_all(&root);

        started.unwrap();
        assert_eq!(shop, "200");
        assert_eq!(revoke, "200");
        assert_eq!(php, "ok");
        assert_eq!(node, "200");
        assert_eq!(crl, "200 application/pkix-crl");
        assert_ne!(key, "200");
        // example.test reaches the *.test vhost, but it isn't a project, so
        // site.crt doesn't have the name.
        assert_eq!(other, "000");
        assert!(log.contains("resuming normal operations"), "{log}");
        assert!(
            !log.contains("AH01909") && !log.contains("AH01873"),
            "{log}"
        );
    }
}
