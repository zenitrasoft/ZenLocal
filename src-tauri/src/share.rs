//! Ports and addresses for LAN sharing. The Apache side is generated in
//! `config::shared_projects`.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};

use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST,
    GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN, SOCKET_ADDRESS};

use crate::config::Settings;
use crate::service::port_owner;

const PORTS: std::ops::RangeInclusive<u16> = 8101..=8199;

/// The address a phone on the same network reaches this PC at. A VPN usually takes the
/// default route, and its address is no use to the phone, so the Wi-Fi or Ethernet adapter
/// with a gateway comes first, the one Windows prefers if there are several.
pub fn lan_ip() -> Option<Ipv4Addr> {
    local_network_ip().or_else(default_route_ip)
}

fn local_network_ip() -> Option<Ipv4Addr> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER;
    // u64s for the alignment the adapter structs need; 16 KB is Microsoft's suggested start.
    let mut buf = vec![0u64; 2048];
    loop {
        let mut size = (buf.len() * 8) as u32;
        let err = unsafe {
            GetAdaptersAddresses(
                AF_INET as u32,
                flags,
                std::ptr::null(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        match err {
            NO_ERROR => break,
            ERROR_BUFFER_OVERFLOW => buf.resize((size as usize).div_ceil(8), 0),
            _ => return None,
        }
    }

    let mut found = Vec::new();
    let mut next = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while let Some(adapter) = unsafe { next.as_ref() } {
        next = adapter.Next;
        // VPNs show up as virtual (WireGuard, Wintun) or PPP adapters, and Hyper-V's and
        // WSL's switches have no gateway.
        let physical = [IF_TYPE_IEEE80211, IF_TYPE_ETHERNET_CSMACD].contains(&adapter.IfType);
        if !physical
            || adapter.OperStatus != IfOperStatusUp
            || adapter.FirstGatewayAddress.is_null()
        {
            continue;
        }
        let mut unicast = adapter.FirstUnicastAddress;
        while let Some(address) = unsafe { unicast.as_ref() } {
            unicast = address.Next;
            if let Some(ip) = ipv4(&address.Address).filter(|ip| ip.is_private()) {
                found.push((adapter.Ipv4Metric, ip));
                break;
            }
        }
    }
    found
        .into_iter()
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, ip)| ip)
}

fn ipv4(address: &SOCKET_ADDRESS) -> Option<Ipv4Addr> {
    let sockaddr = unsafe { address.lpSockaddr.as_ref() }?;
    if sockaddr.sa_family != AF_INET {
        return None;
    }
    let sin = unsafe { &*address.lpSockaddr.cast::<SOCKADDR_IN>() };
    // In network order, so the bytes as they lie in memory are the octets.
    Some(Ipv4Addr::from(
        unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes(),
    ))
}

fn default_route_ip() -> Option<Ipv4Addr> {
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
