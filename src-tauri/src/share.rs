//! Ports and addresses for LAN sharing. The Apache side is generated in
//! `config::shared_projects`.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};

use crate::config::Settings;
use crate::service::port_owner;

const PORTS: std::ops::RangeInclusive<u16> = 8101..=8199;

pub fn lan_ip() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // Connecting a UDP socket sends nothing, it just makes the OS pick the interface
    // of the default route.
    socket.connect((Ipv4Addr::new(1, 1, 1, 1), 53)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

pub fn port_for(name: &str, settings: &Settings) -> Option<u16> {
    let ours = [settings.http_port, settings.https_port, settings.db_port];
    let free = |p: u16| !ours.contains(&p) && port_owner(p).is_none();
    if let Some(&port) = settings.lan_ports.get(name) {
        if free(port) {
            return Some(port);
        }
    }
    let given = |p: u16| {
        settings
            .lan_ports
            .values()
            .chain(settings.shared.values())
            .any(|&q| q == p)
    };
    PORTS.into_iter().find(|&p| !given(p) && free(p))
}

pub fn qr_svg(text: &str) -> Result<String, String> {
    let code = qrcode::QrCode::new(text.as_bytes()).map_err(|e| e.to_string())?;
    Ok(code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(200, 200)
        .dark_color(qrcode::render::svg::Color("#000000"))
        .light_color(qrcode::render::svg::Color("#ffffff"))
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_stays_with_its_project() {
        let mut settings = Settings {
            http_port: 8101,
            ..Default::default()
        };
        settings.lan_ports.insert("blog".into(), 8102);
        let port = port_for("shop", &settings).unwrap();
        assert!(port >= 8103, "{port}");
        if port_owner(8102).is_none() {
            assert_eq!(port_for("blog", &settings), Some(8102));
        }
    }

    #[test]
    fn qr_code_is_an_svg() {
        let svg = qr_svg("http://192.168.1.20:8101/").unwrap();
        assert!(svg.contains("<svg"), "{svg}");
    }
}
