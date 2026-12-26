//! Pairing ends at a negotiated transport. All four paths share one decoder,
//! control channel and output lifecycle from that point on.
use std::{
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};

use phonecam_discovery::ServicePublisher;
use phonecam_protocol::Handshake;
use phonecam_transport::{PhoneCamServer, TransportConnection};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader},
    time::{sleep, timeout, Instant},
};

use crate::{pipeline::DEFAULT_LISTEN_PORT, usb_android, usb_ios};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReceiverMode {
    Wifi(u16),
    Android(Option<String>),
    IPhone(Option<String>),
    Adb { port: u16, serial: Option<String> },
}

impl ReceiverMode {
    pub fn parse(input: &str, port: u16) -> Result<Self, String> {
        let port = if port == 0 { DEFAULT_LISTEN_PORT } else { port };
        let input = input.trim();
        let (scheme, target) = input.split_once(':').unwrap_or((input, ""));
        let serial = target.strip_prefix("//").unwrap_or(target).trim();
        let serial = (!serial.is_empty()).then(|| serial.to_owned());
        match scheme.to_ascii_lowercase().as_str() {
            "usb" => Ok(Self::Android(serial)),
            "ios" => Ok(Self::IPhone(serial)),
            "adb" | "localhost" | "127.0.0.1" => Ok(Self::Adb { port, serial }),
            "wifi" => Ok(Self::Wifi(port)),
            _ => Err("Select Wi-Fi, Android USB, iPhone USB or ADB".to_owned()),
        }
    }

    pub fn usb_mode(&self) -> Option<&'static str> {
        match self {
            Self::Wifi(_) => None,
            Self::Android(_) => Some("android"),
            Self::IPhone(_) => Some("ios"),
            Self::Adb { .. } => Some("adb"),
        }
    }

    pub fn listen_addr(&self) -> Option<SocketAddr> {
        match self {
            Self::Wifi(port) => Some(SocketAddr::from((Ipv4Addr::UNSPECIFIED, *port))),
            Self::Adb { port, .. } => Some(SocketAddr::from((Ipv4Addr::LOCALHOST, *port))),
            Self::Android(_) | Self::IPhone(_) => None,
        }
    }

    pub async fn pair(&self, handshake: Handshake) -> Result<TransportConnection, String> {
        match self {
            Self::Android(serial) => {
                let stream = usb_android::open(serial.clone()).await?;
                pair_accessory(stream, handshake).await
            }
            Self::IPhone(serial) => {
                // The iPhone listener is opt-in. Allow time for Trust, camera
                // permission, and a tap on Connect via USB in either order.
                let deadline = Instant::now() + Duration::from_secs(30);
                loop {
                    match tokio::time::timeout_at(
                        deadline,
                        usb_ios::open(serial.clone(), DEFAULT_LISTEN_PORT),
                    )
                    .await
                    {
                        Ok(Ok(stream)) => {
                            return TransportConnection::from_stream(stream, handshake)
                                .await
                                .map_err(|error| format!("iPhone USB handshake failed: {error}"))
                        }
                        Ok(Err(error)) if Instant::now() + Duration::from_secs(1) >= deadline => {
                            return Err(error)
                        }
                        Ok(Err(_)) => sleep(Duration::from_millis(750)).await,
                        Err(_) => {
                            return Err(
                                "iPhone USB timed out. Unlock the iPhone and tap Connect via USB."
                                    .into(),
                            )
                        }
                    }
                }
            }
            Self::Wifi(_) | Self::Adb { .. } => {
                let addr = self.listen_addr().expect("TCP receiver");
                let name = handshake.device_name.clone();
                let server = PhoneCamServer::bind(addr, handshake)
                    .await
                    .map_err(|err| format!("could not listen on {addr}: {err}"))?;
                // A multicast failure must not prevent QR pairing.
                let _publisher = if matches!(self, Self::Wifi(_)) {
                    ServicePublisher::publish(&name, addr.port(), env!("CARGO_PKG_VERSION"))
                        .map_err(|error| log::warn!("mDNS unavailable, use QR pairing: {error}"))
                        .ok()
                } else {
                    None
                };
                Ok(accept_phone(&server).await)
            }
        }
    }
}

async fn pair_accessory<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    stream: S,
    handshake: Handshake,
) -> Result<TransportConnection, String> {
    let mut reader = BufReader::new(stream);
    // Android only opens the accessory after the user grants permission.
    // Leave the first bytes buffered for the ordinary framed handshake.
    let first = timeout(Duration::from_secs(60), reader.fill_buf())
        .await
        .map_err(|_| "Android USB timed out. Reconnect the cable and allow accessory access.")?
        .map_err(|err| format!("Android USB read failed: {err}"))?;
    if first.is_empty() {
        return Err(
            "Android USB disconnected before pairing. Reconnect the cable to retry.".into(),
        );
    }
    TransportConnection::from_stream(reader, handshake)
        .await
        .map_err(|error| format!("Android USB handshake failed: {error}"))
}

async fn accept_phone(server: &PhoneCamServer) -> TransportConnection {
    loop {
        match server.accept().await {
            Ok(connection) if connection.peer_handshake().active_profile.is_some() => {
                return connection
            }
            Ok(_) => log::warn!("ignoring peer without an active camera profile"),
            Err(error) => {
                log::warn!("phone handshake failed: {error}");
                sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phonecam_protocol::{StreamProfile, PROTOCOL_VERSION};
    use phonecam_transport::PhoneCamClient;

    fn greeting(active_profile: Option<StreamProfile>) -> Handshake {
        Handshake {
            version: PROTOCOL_VERSION,
            device_name: "test".into(),
            supported_profiles: vec![StreamProfile::H264_720P30],
            active_profile,
        }
    }

    #[test]
    fn direct_usb_never_listens_on_the_lan_or_starts_adb() {
        for input in ["usb", "usb://", "USB:serial", "ios", "ios://abc"] {
            let mode = ReceiverMode::parse(input, 9123).unwrap();
            assert_eq!(mode.listen_addr(), None);
            assert_ne!(mode.usb_mode(), Some("adb"));
        }
        assert_eq!(
            ReceiverMode::parse("usb://abc", 0).unwrap(),
            ReceiverMode::Android(Some("abc".into()))
        );
        assert_eq!(
            ReceiverMode::parse("ios:abc", 0).unwrap(),
            ReceiverMode::IPhone(Some("abc".into()))
        );
        assert_eq!(
            ReceiverMode::parse("adb://abc", 9810).unwrap(),
            ReceiverMode::Adb {
                port: 9810,
                serial: Some("abc".into())
            }
        );
        assert_eq!(
            ReceiverMode::parse("adb", 9810).unwrap().listen_addr(),
            Some(SocketAddr::from(([127, 0, 0, 1], 9810)))
        );
        assert_eq!(
            ReceiverMode::parse("wifi", 0).unwrap().listen_addr(),
            Some(SocketAddr::from(([0, 0, 0, 0], 7878)))
        );
        assert!(ReceiverMode::parse("invalid", 0).is_err());
    }

    #[tokio::test]
    async fn accessory_waits_for_phone_before_sending_and_preserves_greeting() {
        use tokio::io::AsyncReadExt;
        let (host, mut accessory) = tokio::io::duplex(128);
        let pairing = tokio::spawn(pair_accessory(host, greeting(None)));
        assert!(timeout(Duration::from_millis(50), accessory.read_u8())
            .await
            .is_err());
        let _phone =
            TransportConnection::from_stream(accessory, greeting(Some(StreamProfile::H264_720P30)))
                .await
                .unwrap();
        let host = pairing.await.unwrap().unwrap();
        assert_eq!(
            host.peer_handshake().active_profile,
            Some(StreamProfile::H264_720P30)
        );
    }

    #[tokio::test]
    async fn accessory_unplug_does_not_wait_for_permission_timeout() {
        let (host, phone) = tokio::io::duplex(32);
        drop(phone);
        let error = timeout(Duration::from_secs(1), pair_accessory(host, greeting(None)))
            .await
            .unwrap()
            .unwrap_err();
        assert!(error.contains("disconnected"));
    }

    #[tokio::test]
    async fn failed_pairing_does_not_consume_the_listener() {
        let server = PhoneCamServer::bind("127.0.0.1:0", greeting(None))
            .await
            .unwrap();
        let addr = server.local_addr().unwrap();
        let receiver = tokio::spawn(async move { accept_phone(&server).await });
        drop(tokio::net::TcpStream::connect(addr).await.unwrap());
        let profile = StreamProfile::H264_720P30;
        let _phone = PhoneCamClient::connect(addr, greeting(Some(profile)))
            .await
            .unwrap();
        let peer = timeout(Duration::from_secs(2), receiver)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer.peer_handshake().active_profile, Some(profile));
    }
}
