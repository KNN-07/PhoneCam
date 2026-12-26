#![allow(dead_code)]

use std::{
    collections::HashMap,
    fmt::Write,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use thiserror::Error;
use tokio::sync::Mutex;

pub const SERVICE_TYPE: &str = "_phonecam._tcp.local.";
const DEFAULT_MDNS_PORT: u16 = 5353;
const VERSION_PROPERTY_KEY: &str = "version";
const QR_SCHEME_PREFIX: &str = "phonecam://";
const MAX_DNS_LABEL_BYTES: usize = 63;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiscoveredService {
    pub name: String,
    pub ip: IpAddr,
    pub port: u16,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrCodeConnectionInfo {
    pub name: String,
    pub ip: IpAddr,
    pub port: u16,
}

#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("mDNS error: {0}")]
    Mdns(#[from] mdns_sd::Error),

    #[error("mDNS browse channel closed")]
    BrowseChannelClosed,

    #[error("invalid QR code URI: {0}")]
    InvalidQrCodeUri(String),
}

struct Daemon(ServiceDaemon);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

struct Registration {
    daemon: Daemon,
    fullname: String,
}

#[derive(Clone)]
pub struct ServicePublisher {
    registration: Arc<Registration>,
}

impl ServicePublisher {
    pub fn publish(device_name: &str, port: u16, version: &str) -> Result<Self, DiscoveryError> {
        Self::publish_with_mdns_port(device_name, port, version, DEFAULT_MDNS_PORT)
    }

    pub fn publish_with_mdns_port(
        device_name: &str,
        port: u16,
        version: &str,
        mdns_port: u16,
    ) -> Result<Self, DiscoveryError> {
        // mdns-sd asserts the label size asynchronously when writing a packet.
        if device_name.len() > MAX_DNS_LABEL_BYTES || device_name.split('.').any(str::is_empty) {
            return Err(mdns_sd::Error::Msg("invalid DNS-SD instance name".to_owned()).into());
        }
        let host_name = build_host_name(device_name);
        let properties = [(VERSION_PROPERTY_KEY, version)];

        let service_info = ServiceInfo::new(
            SERVICE_TYPE,
            device_name,
            &host_name,
            "",
            port,
            properties.as_slice(),
        )?
        .enable_addr_auto();

        let fullname = service_info.get_fullname().to_string();
        let daemon = Daemon(ServiceDaemon::new_with_port(mdns_port)?);
        daemon.0.register(service_info)?;

        Ok(Self {
            registration: Arc::new(Registration { daemon, fullname }),
        })
    }

    pub fn fullname(&self) -> &str {
        &self.registration.fullname
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let _ = self.daemon.0.unregister(&self.fullname);
    }
}

#[derive(Clone)]
pub struct ServiceBrowser {
    daemon: Arc<Mutex<Daemon>>,
    mdns_port: u16,
}

impl ServiceBrowser {
    pub fn new() -> Result<Self, DiscoveryError> {
        Self::new_with_mdns_port(DEFAULT_MDNS_PORT)
    }

    pub fn new_with_mdns_port(mdns_port: u16) -> Result<Self, DiscoveryError> {
        let daemon = Daemon(ServiceDaemon::new_with_port(mdns_port)?);
        Ok(Self {
            daemon: Arc::new(Mutex::new(daemon)),
            mdns_port,
        })
    }

    pub async fn discover(
        &self,
        timeout: Duration,
    ) -> Result<Vec<DiscoveredService>, DiscoveryError> {
        // mdns-sd only keeps one listener per service type per daemon. An
        // overlapping scan needs its own listener and independent deadline.
        if let Ok(daemon) = self.daemon.try_lock() {
            daemon.discover(timeout).await
        } else {
            Daemon(ServiceDaemon::new_with_port(self.mdns_port)?)
                .discover(timeout)
                .await
        }
    }
}

struct BrowseGuard<'a>(&'a ServiceDaemon);

impl Drop for BrowseGuard<'_> {
    fn drop(&mut self) {
        let _ = self.0.stop_browse(SERVICE_TYPE);
    }
}

impl Daemon {
    async fn discover(&self, timeout: Duration) -> Result<Vec<DiscoveredService>, DiscoveryError> {
        let receiver = self.0.browse(SERVICE_TYPE)?;
        let _guard = BrowseGuard(&self.0);
        let mut discovered = HashMap::new();
        let start = tokio::time::Instant::now();

        loop {
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                break;
            }

            match tokio::time::timeout(remaining, receiver.recv_async()).await {
                Ok(Ok(event)) => update_services(&mut discovered, event),
                Ok(Err(_)) => return Err(DiscoveryError::BrowseChannelClosed),
                Err(_) => break,
            }
        }

        Ok(sorted_services(discovered))
    }
}

fn sorted_services(discovered: HashMap<String, Vec<DiscoveredService>>) -> Vec<DiscoveredService> {
    let mut services: Vec<_> = discovered.into_values().flatten().collect();
    // IpAddr orders IPv4 first, matching the desktop listener on dual-stack LANs.
    services.sort_unstable_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.ip.cmp(&b.ip))
            .then_with(|| a.port.cmp(&b.port))
            .then_with(|| a.version.cmp(&b.version))
    });
    services.dedup();
    services
}

fn update_services(discovered: &mut HashMap<String, Vec<DiscoveredService>>, event: ServiceEvent) {
    match event {
        ServiceEvent::ServiceResolved(service) => {
            let name = instance_name_from_fullname(service.get_fullname());
            let version = service
                .get_property_val_str(VERSION_PROPERTY_KEY)
                .unwrap_or_default();
            let endpoints = service
                .get_addresses()
                .iter()
                .map(|address| DiscoveredService {
                    name: name.clone(),
                    ip: address.to_ip_addr(),
                    port: service.get_port(),
                    version: version.to_owned(),
                })
                .collect();
            discovered.insert(service.get_fullname().to_ascii_lowercase(), endpoints);
        }
        ServiceEvent::ServiceRemoved(_, fullname) => {
            discovered.remove(&fullname.to_ascii_lowercase());
        }
        _ => {}
    }
}

pub fn format_qr_code_uri(ip: IpAddr, port: u16, device_name: &str) -> String {
    let host = match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    };

    let mut uri = format!("{QR_SCHEME_PREFIX}{host}:{port}?name=");
    for byte in device_name.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                uri.push(char::from(byte))
            }
            _ => write!(uri, "%{byte:02X}").expect("writing to a string cannot fail"),
        }
    }
    uri
}

pub fn parse_qr_code_uri(uri: &str) -> Result<QrCodeConnectionInfo, DiscoveryError> {
    let payload = uri.strip_prefix(QR_SCHEME_PREFIX).ok_or_else(|| {
        DiscoveryError::InvalidQrCodeUri("missing phonecam:// scheme".to_string())
    })?;

    let (authority, query) = payload.split_once('?').ok_or_else(|| {
        DiscoveryError::InvalidQrCodeUri("missing ?name=DEVICE_NAME query parameter".to_string())
    })?;

    let socket_addr: SocketAddr = authority.parse().map_err(|_| {
        DiscoveryError::InvalidQrCodeUri("expected host:port authority".to_string())
    })?;

    let encoded = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("name="))
        .ok_or_else(|| {
            DiscoveryError::InvalidQrCodeUri("missing required name query parameter".to_string())
        })?;
    let name = decode_name(encoded)?;

    Ok(QrCodeConnectionInfo {
        name,
        ip: socket_addr.ip(),
        port: socket_addr.port(),
    })
}

fn decode_name(encoded: &str) -> Result<String, DiscoveryError> {
    // Legacy URIs contain literal plus signs and unescaped percent signs.
    let mut bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    while let Some((&byte, rest)) = bytes.split_first() {
        if let [b'%', hi, lo, tail @ ..] = bytes {
            if let (Some(hi), Some(lo)) =
                (char::from(*hi).to_digit(16), char::from(*lo).to_digit(16))
            {
                decoded.push((hi * 16 + lo) as u8);
                bytes = tail;
                continue;
            }
        }
        decoded.push(byte);
        bytes = rest;
    }
    String::from_utf8(decoded)
        .map_err(|_| DiscoveryError::InvalidQrCodeUri("invalid UTF-8 in name".to_owned()))
}

fn instance_name_from_fullname(fullname: &str) -> String {
    let offset = fullname.len().saturating_sub(SERVICE_TYPE.len());
    match fullname.get(offset..) {
        Some(suffix) if suffix.eq_ignore_ascii_case(SERVICE_TYPE) => {
            fullname[..offset].trim_end_matches('.').to_owned()
        }
        _ => fullname.trim_end_matches('.').to_owned(),
    }
}

fn build_host_name(device_name: &str) -> String {
    let mut base_label = sanitize_dns_label(device_name);
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_micros())
        .unwrap_or_default();

    let suffix = format!("-{unique}");
    base_label.truncate(MAX_DNS_LABEL_BYTES - suffix.len());
    format!("{base_label}{suffix}.local.")
}

fn sanitize_dns_label(value: &str) -> String {
    let mut out = String::new();
    let mut last_was_dash = false;

    for ch in value.chars() {
        let normalized = if ch.is_ascii_alphanumeric() {
            last_was_dash = false;
            ch.to_ascii_lowercase()
        } else if !last_was_dash {
            last_was_dash = true;
            '-'
        } else {
            continue;
        };

        out.push(normalized);
        if out.len() >= 48 {
            break;
        }
    }

    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "phonecam".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use crate::{
        format_qr_code_uri, parse_qr_code_uri, QrCodeConnectionInfo, ServiceBrowser,
        ServicePublisher,
    };

    fn pick_unused_udp_port() -> u16 {
        let socket = UdpSocket::bind("127.0.0.1:0").expect("must bind an ephemeral udp port");
        socket
            .local_addr()
            .expect("socket should have local address")
            .port()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn publish_and_discover() {
        let mdns_port = pick_unused_udp_port();
        let service_port = 49_999;
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_micros();
        let device_name = format!("PhoneCam-Test-{}-{unique}", std::process::id());
        let version = "0.1.0-test";

        let browser = ServiceBrowser::new_with_mdns_port(mdns_port)
            .expect("browser should initialize on custom mDNS port");
        let publisher = ServicePublisher::publish_with_mdns_port(
            &device_name,
            service_port,
            version,
            mdns_port,
        )
        .expect("publisher should register service");

        drop(publisher.clone());
        drop(browser.clone());
        let (short, long) = tokio::join!(
            browser.discover(Duration::from_secs(2)),
            browser.discover(Duration::from_secs(3))
        );
        let discovered = long.expect("a shorter scan must not stop an overlapping scan");
        assert!(short
            .unwrap()
            .iter()
            .any(|service| service.name == device_name));

        let matching: Vec<_> = discovered
            .iter()
            .filter(|service| {
                service.name == device_name
                    && service.port == service_port
                    && service.version == version
            })
            .collect();

        assert!(
            !matching.is_empty(),
            "expected to discover published service; discovered: {discovered:?}"
        );

        assert!(
            matching
                .iter()
                .any(|service| matches!(service.ip, IpAddr::V4(_) | IpAddr::V6(_))),
            "expected at least one resolved IPv4 or IPv6 address"
        );
    }

    #[test]
    fn dual_stack_services_preserve_both_addresses_and_prefer_ipv4() {
        use super::{sorted_services, update_services, ServiceEvent, ServiceInfo};
        let service = ServiceInfo::new(
            "_PhoneCam._tcp.local.",
            "Desk",
            "desk.local.",
            "2001:db8::1,203.0.113.2",
            7878,
            None,
        )
        .unwrap();
        let mut discovered = std::collections::HashMap::new();
        update_services(
            &mut discovered,
            ServiceEvent::ServiceResolved(Box::new(service.as_resolved_service())),
        );
        let services = sorted_services(discovered);
        assert_eq!(services.len(), 2);
        assert_eq!(services[0].name, "Desk");
        assert!(services[0].ip.is_ipv4());
        assert!(services[1].ip.is_ipv6());
    }

    #[test]
    fn repeated_resolutions_replace_endpoints_and_goodbye_removes_them() {
        use super::{update_services, ServiceEvent, ServiceInfo, SERVICE_TYPE};
        let mut discovered = std::collections::HashMap::new();
        for (ip, port) in [("192.0.2.1", 1234), ("192.0.2.2", 5678)] {
            let service =
                ServiceInfo::new(SERVICE_TYPE, "Desk", "desk.local.", ip, port, None).unwrap();
            update_services(
                &mut discovered,
                ServiceEvent::ServiceResolved(Box::new(service.as_resolved_service())),
            );
        }
        let entries = discovered.values().flatten().collect::<Vec<_>>();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].ip, Ipv4Addr::new(192, 0, 2, 2));
        assert_eq!(entries[0].port, 5678);
        update_services(
            &mut discovered,
            ServiceEvent::ServiceRemoved(SERVICE_TYPE.to_owned(), format!("desk.{SERVICE_TYPE}")),
        );
        assert!(discovered.is_empty());
    }

    #[test]
    fn dns_labels_fit_even_for_long_device_names() {
        let name = "a".repeat(63);
        assert!(super::build_host_name(&name)
            .split('.')
            .all(|label| label.len() <= 63));
        let too_long = "é".repeat(32);
        assert!(ServicePublisher::publish_with_mdns_port(
            &too_long,
            1234,
            "1",
            pick_unused_udp_port()
        )
        .is_err());
    }

    #[test]
    fn qr_names_are_percent_encoded_once_and_legacy_names_still_parse() {
        let ip = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let name = "Éva & Co+#1?=%20";
        let uri = format_qr_code_uri(ip, 1234, name);
        assert_eq!(
            uri,
            "phonecam://[::1]:1234?name=%C3%89va%20%26%20Co%2B%231%3F%3D%2520"
        );
        assert_eq!(parse_qr_code_uri(&uri).unwrap().name, name);
        assert_eq!(
            parse_qr_code_uri("phonecam://127.0.0.1:1234?foo=1&name=A+B 100%")
                .unwrap()
                .name,
            "A+B 100%"
        );
        assert!(parse_qr_code_uri("phonecam://127.0.0.1:1234?name=%FF").is_err());
    }

    #[test]
    fn qr_code_uri_format() {
        let ipv4_info = QrCodeConnectionInfo {
            name: "Pixel7".to_string(),
            ip: IpAddr::V4(Ipv4Addr::new(192, 168, 0, 42)),
            port: 5_555,
        };

        let ipv4_uri = format_qr_code_uri(ipv4_info.ip, ipv4_info.port, &ipv4_info.name);
        assert_eq!(ipv4_uri, "phonecam://192.168.0.42:5555?name=Pixel7");

        let parsed_ipv4 = parse_qr_code_uri(&ipv4_uri).expect("must parse ipv4 qr uri");
        assert_eq!(parsed_ipv4, ipv4_info);

        let ipv6_info = QrCodeConnectionInfo {
            name: "iPhone15".to_string(),
            ip: IpAddr::V6(Ipv6Addr::LOCALHOST),
            port: 6_666,
        };

        let ipv6_uri = format_qr_code_uri(ipv6_info.ip, ipv6_info.port, &ipv6_info.name);
        assert_eq!(ipv6_uri, "phonecam://[::1]:6666?name=iPhone15");

        let parsed_ipv6 = parse_qr_code_uri(&ipv6_uri).expect("must parse ipv6 qr uri");
        assert_eq!(parsed_ipv6, ipv6_info);
    }
}
