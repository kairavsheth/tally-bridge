//! mDNS advertisement (`_tallybridge._tcp`, PROTOCOL.md 2.2). A hint only: any
//! failure is logged by the caller and never stops the listener.

use mdns_sd::{ServiceDaemon, ServiceInfo};

pub struct Advertiser {
    daemon: ServiceDaemon,
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

fn host_label(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let s = s.trim_matches('-');
    if s.is_empty() { "tally-bridge".into() } else { s.to_string() }
}

/// Advertise on every interface. TXT: `v=1`, `fp` (first 16 hex chars of the
/// certificate pin, as PROTOCOL.md specifies), `cert` (the same value, kept
/// for older tooling) and `port`.
pub fn advertise(desktop_name: &str, port: u16, cert_sha256: &str) -> Result<Advertiser, String> {
    let fp = cert_sha256.chars().take(16).collect::<String>();
    let props = [("v", "1".to_string()), ("fp", fp.clone()), ("cert", fp), ("port", port.to_string())];
    let host = format!("{}.local.", host_label(desktop_name));
    let info = ServiceInfo::new("_tallybridge._tcp.local.", desktop_name, &host, "", port, &props[..])
        .map_err(|e| e.to_string())?
        .enable_addr_auto();
    let daemon = ServiceDaemon::new().map_err(|e| e.to_string())?;
    daemon.register(info).map_err(|e| e.to_string())?;
    Ok(Advertiser { daemon })
}
