//! Pairing QR helpers (pure): which of this machine's addresses to advertise,
//! the PROTOCOL.md section 2.1 payload, and its SVG rendering.

use std::net::{IpAddr, Ipv4Addr};

use qrcode::render::svg;
use qrcode::{EcLevel, QrCode};
use serde::Serialize;

use crate::error::{Error, Result};

/// QR payload version (PROTOCOL.md section 2.1).
pub const QR_VERSION: u32 = 1;
/// Pairing token lifetime.
pub const PAIRING_TTL_SECS: i64 = 5 * 60;

/// Addresses a phone on the same LAN could reach: IPv4 only, not loopback,
/// unspecified, link-local (169.254/16) or multicast; de-duplicated, in
/// private-range-first order (192.168 / 10 / 172.16 before the rest), then
/// numerically.
pub fn lan_addrs(candidates: impl IntoIterator<Item = IpAddr>) -> Vec<String> {
    let mut v4: Vec<Ipv4Addr> = candidates
        .into_iter()
        .filter_map(|ip| match ip {
            IpAddr::V4(a) => Some(a),
            IpAddr::V6(_) => None,
        })
        .filter(|a| !(a.is_loopback() || a.is_unspecified() || a.is_link_local() || a.is_multicast() || a.is_broadcast()))
        .collect();
    v4.sort_by_key(|a| (!a.is_private(), a.octets()));
    v4.dedup();
    v4.into_iter().map(|a| a.to_string()).collect()
}

/// This machine's LAN addresses (see [`lan_addrs`]); empty when the
/// interfaces can't be listed.
pub fn local_lan_addrs() -> Vec<String> {
    match if_addrs::get_if_addrs() {
        Ok(ifs) => lan_addrs(ifs.into_iter().filter(|i| !i.is_loopback()).map(|i| i.ip())),
        Err(_) => Vec::new(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QrPayload<'a> {
    v: u32,
    desktop_name: &'a str,
    addrs: &'a [String],
    port: u16,
    cert_sha256: &'a str,
    token: &'a str,
}

/// The JSON string the QR encodes. Fails when there is no address to offer.
pub fn qr_payload(desktop_name: &str, addrs: &[String], port: u16, cert_sha256: &str, token: &str) -> Result<String> {
    if addrs.is_empty() {
        return Err(Error::InvalidInput(
            "this computer has no network address a phone could reach — connect to the same Wi-Fi/LAN first".into(),
        ));
    }
    serde_json::to_string(&QrPayload { v: QR_VERSION, desktop_name, addrs, port, cert_sha256, token })
        .map_err(|e| Error::InvalidInput(format!("QR payload: {e}")))
}

/// Render `data` as a standalone SVG QR (medium error correction, quiet zone
/// included, no fixed size — the UI scales it).
pub fn qr_svg(data: &str) -> Result<String> {
    let code = QrCode::with_error_correction_level(data.as_bytes(), EcLevel::M)
        .map_err(|e| Error::InvalidInput(format!("QR code: {e}")))?;
    Ok(code
        .render::<svg::Color>()
        .min_dimensions(240, 240)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn filters_and_orders_addresses() {
        let got = lan_addrs([
            ip("127.0.0.1"),
            ip("0.0.0.0"),
            ip("169.254.10.2"),
            ip("fe80::1"),
            ip("::1"),
            ip("203.0.113.9"),
            ip("192.168.1.34"),
            ip("10.0.0.5"),
            ip("192.168.1.20"),
            ip("192.168.1.34"),
            ip("224.0.0.1"),
        ]);
        assert_eq!(got, ["10.0.0.5", "192.168.1.20", "192.168.1.34", "203.0.113.9"]);
    }

    #[test]
    fn payload_matches_protocol_example() {
        let addrs = vec!["192.168.1.20".to_string(), "192.168.1.34".to_string()];
        let p = qr_payload("ACCOUNTS-PC", &addrs, 47650, &"ab".repeat(32), "9f4c2a7e5b1d83606c7a2e4f1b9d0a35").unwrap();
        let v: serde_json::Value = serde_json::from_str(&p).unwrap();
        assert_eq!(v["v"], 1);
        assert_eq!(v["desktopName"], "ACCOUNTS-PC");
        assert_eq!(v["addrs"][1], "192.168.1.34");
        assert_eq!(v["port"], 47650);
        assert_eq!(v["certSha256"].as_str().unwrap().len(), 64);
        assert_eq!(v["token"], "9f4c2a7e5b1d83606c7a2e4f1b9d0a35");
        assert_eq!(v.as_object().unwrap().len(), 6);
    }

    #[test]
    fn payload_needs_an_address() {
        assert!(qr_payload("PC", &[], 1, "x", "t").is_err());
    }

    #[test]
    fn svg_renders() {
        let addrs = vec!["192.168.1.20".to_string()];
        let p = qr_payload("PC", &addrs, 47563, &"cd".repeat(32), &"0f".repeat(16)).unwrap();
        let svg = qr_svg(&p).unwrap();
        assert!(svg.contains("<svg") && svg.contains("</svg>"));
    }
}
