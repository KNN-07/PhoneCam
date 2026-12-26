//! Connect directly to an iPhone app through the host's usbmuxd v1 service.

use std::{future::Future, io, time::Duration};

use plist::{plist_dict, Dictionary, Value};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::timeout,
};

const SETUP_TIMEOUT: Duration = Duration::from_secs(5);
const HEADER_LEN: usize = 16;
const MAX_PACKET_LEN: usize = 256 * 1024;
const MAX_COLLECTIONS: usize = 256;
const VERSION: u32 = 1;
const MESSAGE_PLIST: u32 = 8;

#[cfg(unix)]
async fn service() -> Result<tokio::net::UnixStream, String> {
    tokio::net::UnixStream::connect("/var/run/usbmuxd")
        .await
        .map_err(|error| format!("Cannot reach /var/run/usbmuxd ({error}). Check that usbmuxd is running and accessible."))
}

#[cfg(windows)]
async fn service() -> Result<tokio::net::TcpStream, String> {
    tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, 27015))
        .await
        .map_err(|error| format!("Cannot reach Apple Mobile Device Service ({error}). Install Apple Devices and check that the service is running."))
}

/// Cancelling setup drops the owned socket. After Connect the caller owns the raw tunnel.
pub async fn open(
    serial: Option<String>,
    port: u16,
) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + 'static, String> {
    timeout(SETUP_TIMEOUT, open_with(service, serial.as_deref(), port))
        .await
        .map_err(|_| {
            "iPhone USB setup timed out. Unlock the phone and accept Trust if prompted.".to_owned()
        })?
}

async fn open_with<S, F>(
    mut connect: impl FnMut() -> F,
    serial: Option<&str>,
    port: u16,
) -> Result<S, String>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Future<Output = Result<S, String>>,
{
    if port == 0 {
        return Err("Invalid iPhone USB port 0".into());
    }

    // ListDevices is a one-shot query. Only the Connect socket becomes a tunnel.
    let devices = request(&mut connect().await?, 1, "ListDevices", Dictionary::new()).await?;
    let id = select_device(&devices, serial)?;
    let mut stream = connect().await?;
    let params = plist_dict! {
        "DeviceID": id,
        // usbmuxd expects htons(port) even in a plist integer.
        "PortNumber": port.to_be(),
    };
    let reply = request(&mut stream, 2, "Connect", params).await?;
    if reply.get("MessageType").and_then(Value::as_string) != Some("Result")
        || reply.get("Number").and_then(Value::as_unsigned_integer) != Some(0)
    {
        return Err("Invalid usbmuxd Connect result".into());
    }
    Ok(stream)
}

fn select_device(reply: &Dictionary, serial: Option<&str>) -> Result<u32, String> {
    let wanted = serial.map(|s| normalize_udid(s.trim()));
    let devices = reply
        .get("DeviceList")
        .and_then(Value::as_array)
        .ok_or("Missing or invalid usbmuxd DeviceList")?;
    let mut selected = None;
    for device in devices {
        let Some(entry) = device.as_dictionary() else {
            continue;
        };
        let Some(props) = entry.get("Properties").and_then(Value::as_dictionary) else {
            continue;
        };
        if props.get("ConnectionType").and_then(Value::as_string) != Some("USB") {
            continue;
        }
        if let Some(wanted) = &wanted {
            let Some(udid) = props.get("SerialNumber").and_then(Value::as_string) else {
                continue;
            };
            // Newer UDIDs can appear with or without a dash after the first eight digits.
            if udid.is_empty() || !normalize_udid(udid).eq_ignore_ascii_case(wanted) {
                continue;
            }
        }
        let id = match (entry.get("DeviceID"), props.get("DeviceID")) {
            (Some(a), Some(b)) if a != b => return Err("Conflicting usbmuxd device IDs".into()),
            (a, b) => a.or(b),
        }
        .and_then(Value::as_unsigned_integer)
        .and_then(|id| u32::try_from(id).ok())
        .filter(|&id| id != 0)
        .ok_or("Invalid usbmuxd USB device ID")?;
        if selected.replace(id).is_some() {
            return Err(
                "Multiple Apple USB devices match. Specify a unique UDID or disconnect the others."
                    .into(),
            );
        }
    }
    selected.ok_or_else(|| {
        let target = serial.map(|id| format!(" matching {id}")).unwrap_or_default();
        format!("No Apple USB device{target} found. Connect and unlock the iPhone and accept Trust if prompted.")
    })
}

fn normalize_udid(id: &str) -> String {
    if id.len() == 25 && id.as_bytes()[8] == b'-' {
        id.replacen('-', "", 1)
    } else {
        id.to_owned()
    }
}

async fn request(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    tag: u32,
    command: &str,
    mut params: Dictionary,
) -> Result<Dictionary, String> {
    params.insert("MessageType".into(), command.into());
    params.insert("ProgName".into(), "PhoneCam".into());
    params.insert(
        "ClientVersionString".into(),
        concat!("PhoneCam ", env!("CARGO_PKG_VERSION")).into(),
    );
    params.insert("kLibUSBMuxVersion".into(), 3.into());

    let reply = exchange(stream, tag, Value::Dictionary(params))
        .await
        .map_err(|error| format!("usbmuxd {command} failed: {error}"))?;
    if let Some(number) = reply.get("Number") {
        let reason = match number.as_unsigned_integer() {
            Some(0) => return Ok(reply),
            Some(1) => "unsupported command",
            Some(2) => "device disconnected. Reconnect the iPhone",
            Some(3) => "connection refused. Open PhoneCam on the iPhone and start USB streaming",
            Some(6) => "unsupported usbmuxd protocol version",
            Some(code) => return Err(format!("usbmuxd {command} failed with code {code}")),
            None => "invalid result code",
        };
        return Err(format!("usbmuxd {command} failed: {reason}"));
    }
    Ok(reply)
}

async fn exchange(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    tag: u32,
    request: Value,
) -> io::Result<Dictionary> {
    let mut packet = vec![0; HEADER_LEN];
    request
        .to_writer_xml(&mut packet)
        .map_err(io::Error::other)?;
    let len = packet.len() as u32;
    for (slot, field) in
        packet[..HEADER_LEN]
            .chunks_exact_mut(4)
            .zip([len, VERSION, MESSAGE_PLIST, tag])
    {
        slot.copy_from_slice(&field.to_le_bytes());
    }
    stream.write_all(&packet).await?;

    let len = stream.read_u32_le().await? as usize;
    let version = stream.read_u32_le().await?;
    let message = stream.read_u32_le().await?;
    let reply_tag = stream.read_u32_le().await?;
    if !(HEADER_LEN + 1..=MAX_PACKET_LEN).contains(&len) {
        return Err(io::Error::other(format!("invalid packet length {len}")));
    }
    if version != VERSION || message != MESSAGE_PLIST || reply_tag != tag {
        return Err(io::Error::other(format!(
            "unexpected header (version {version}, message {message}, tag {reply_tag}, expected tag {tag})"
        )));
    }
    // Read exactly the reply. The first application bytes can arrive in the same write.
    let mut payload = vec![0; len - HEADER_LEN];
    stream.read_exact(&mut payload).await?;
    parse_reply(&payload)
}

fn parse_reply(payload: &[u8]) -> io::Result<Dictionary> {
    // A small XML packet can still contain thousands of nested collections.
    // Bound the total before building a recursive Value tree (two dicts per device).
    let xml = std::str::from_utf8(payload).map_err(io::Error::other)?;
    let collections = xml.split('<').skip(1).filter(|tag| {
        let name = tag
            .split([' ', '\t', '\r', '\n', '/', '>'])
            .next()
            .unwrap_or_default();
        matches!(name.rsplit(':').next(), Some("dict" | "array"))
    });
    if collections.count() > MAX_COLLECTIONS {
        return Err(io::Error::other("too many usbmuxd plist collections"));
    }
    Value::from_reader_xml(payload)
        .map_err(io::Error::other)?
        .into_dictionary()
        .ok_or_else(|| io::Error::other("expected a plist dictionary"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use plist::plist;
    use std::future::ready;
    use tokio::io::{duplex, DuplexStream};

    async fn read_request(socket: &mut DuplexStream, tag: u32, command: &str) -> Dictionary {
        let len = socket.read_u32_le().await.unwrap() as usize;
        assert!((17..4096).contains(&len));
        assert_eq!(socket.read_u32_le().await.unwrap(), 1);
        assert_eq!(socket.read_u32_le().await.unwrap(), 8);
        assert_eq!(socket.read_u32_le().await.unwrap(), tag);
        let mut bytes = vec![0; len - 16];
        socket.read_exact(&mut bytes).await.unwrap();
        let request = Value::from_reader_xml(&bytes[..])
            .unwrap()
            .into_dictionary()
            .unwrap();
        assert_eq!(request["MessageType"].as_string(), Some(command));
        assert_eq!(request["kLibUSBMuxVersion"].as_unsigned_integer(), Some(3));
        request
    }

    fn response(tag: u32, body: Value) -> Vec<u8> {
        let mut xml = Vec::new();
        body.to_writer_xml(&mut xml).unwrap();
        let mut bytes = Vec::new();
        for word in [16 + xml.len() as u32, 1, 8, tag] {
            bytes.extend(word.to_le_bytes());
        }
        bytes.extend(xml);
        bytes
    }

    fn devices() -> Dictionary {
        plist_dict! {
            "DeviceList": [
                {"DeviceID": 11, "Properties": {"ConnectionType": "Network", "SerialNumber": "A00000011234567890abcdef"}},
                {"DeviceID": 12, "Properties": {"ConnectionType": "USB", "SerialNumber": "A00000011234567890abcdef"}},
                {"Properties": {"ConnectionType": "USB", "DeviceID": 13, "SerialNumber": "other"}},
            ]
        }
    }

    #[tokio::test]
    async fn connects_by_udid_and_forwards_bytes_in_both_directions() {
        let (list, mut discovery) = duplex(64);
        let (connect, mut relay) = duplex(4096);
        let mut sockets = [list, connect].into_iter();
        let client = async {
            let mut stream = open_with(
                || ready(Ok(sockets.next().unwrap())),
                Some("a0000001-1234567890ABCDEF"),
                7878,
            )
            .await
            .unwrap();
            let mut bytes = [0; 4];
            stream.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"data");
            stream.write_all(b"ping").await.unwrap();
        };
        let server = async {
            read_request(&mut discovery, 1, "ListDevices").await;
            discovery
                .write_all(&response(1, devices().into()))
                .await
                .unwrap();
            let request = read_request(&mut relay, 2, "Connect").await;
            assert_eq!(request["DeviceID"].as_unsigned_integer(), Some(12));
            assert_eq!(
                request["PortNumber"].as_unsigned_integer(),
                Some(u16::from_ne_bytes([0x1e, 0xc6]) as u64)
            );
            let mut packet = response(2, plist!({"MessageType": "Result", "Number": 0}));
            packet.extend(b"data");
            relay.write_all(&packet).await.unwrap();
            let mut bytes = [0; 4];
            relay.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"ping");
        };
        timeout(Duration::from_secs(2), async {
            tokio::join!(client, server)
        })
        .await
        .unwrap();
    }

    #[test]
    fn requires_a_unique_physical_match() {
        let list = devices();
        assert!(select_device(&list, None).unwrap_err().contains("Multiple"));
        assert_eq!(select_device(&list, Some("other")).unwrap(), 13);
        assert!(select_device(&list, Some("missing")).is_err());
        let network = plist_dict! {
            "DeviceList": [
                {"DeviceID": 11, "Properties": {"ConnectionType": "Network", "SerialNumber": "test"}},
                {"DeviceID": 12, "Properties": {"SerialNumber": "test"}},
            ]
        };
        assert!(select_device(&network, None).is_err());
        assert!(select_device(&network, Some("test")).is_err());
    }

    #[tokio::test]
    async fn refuses_unsuccessful_or_incomplete_connect_results() {
        for (result, expected) in [
            (plist!({"MessageType": "Result", "Number": 3}), "refused"),
            (
                plist!({"MessageType": "Result", "Number": 2}),
                "disconnected",
            ),
            (plist!({"MessageType": "Result"}), "Invalid"),
            (plist!({"MessageType": "Attached", "Number": 0}), "Invalid"),
        ] {
            let (list, mut discovery) = duplex(4096);
            let (connect, mut relay) = duplex(4096);
            let mut sockets = [list, connect].into_iter();
            let single = plist!({"DeviceList": [
                {"DeviceID": 1, "Properties": {"ConnectionType": "USB", "SerialNumber": "a"}},
                {"DeviceID": 2, "Properties": {"ConnectionType": "Network", "SerialNumber": "a"}}
            ]});
            discovery.write_all(&response(1, single)).await.unwrap();
            relay.write_all(&response(2, result)).await.unwrap();
            let err = open_with(|| ready(Ok(sockets.next().unwrap())), None, 7878)
                .await
                .unwrap_err();
            assert!(err.contains(expected), "{err}");
        }
    }

    #[test]
    fn rejects_invalid_or_ambiguous_device_ids() {
        for list in [
            plist_dict! {"DeviceList": [
                {"DeviceID": 5, "Properties": {"DeviceID": 6, "ConnectionType": "USB"}}
            ]},
            plist_dict! {"DeviceList": [
                {"DeviceID": 0x1_0000_0001u64, "Properties": {"ConnectionType": "USB"}}
            ]},
            plist_dict! {"DeviceList": [
                {"DeviceID": 5, "Properties": {"ConnectionType": "USB", "SerialNumber": "a"}},
                {"DeviceID": 6, "Properties": {"ConnectionType": "USB", "SerialNumber": "a"}}
            ]},
        ] {
            assert!(select_device(&list, None).is_err());
            assert!(select_device(&list, Some("a")).is_err());
        }
    }

    #[test]
    fn rejects_malformed_or_excessively_nested_plists() {
        assert!(parse_reply(b"<plist><dict><key>DeviceList</key>").is_err());
        assert!(parse_reply(b"<plist><array/></plist>").is_err());
        let nested = format!(
            "<dict><key>DeviceList</key>{}{}</dict>",
            "<array>".repeat(300),
            "</array>".repeat(300)
        );
        assert!(parse_reply(nested.as_bytes())
            .unwrap_err()
            .to_string()
            .contains("collections"));
    }

    #[tokio::test]
    async fn rejects_invalid_headers_before_reading_the_payload() {
        for header in [
            [0u32, 1, 8, 1],
            [16, 1, 8, 1],
            [u32::MAX, 1, 8, 1],
            [100, 0, 8, 1],
            [100, 1, 2, 1],
            [100, 1, 8, 9],
        ] {
            let (mut stream, mut server) = duplex(4096);
            for word in header {
                server.write_u32_le(word).await.unwrap();
            }
            let err = timeout(
                Duration::from_secs(1),
                exchange(&mut stream, 1, devices().into()),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert!(err.to_string().contains("length") || err.to_string().contains("header"));
        }
    }

    #[tokio::test]
    async fn cancelling_during_discovery_closes_the_socket() {
        let (stream, mut server) = duplex(4096);
        let mut client = Some(stream);
        tokio::select! {
            _ = read_request(&mut server, 1, "ListDevices") => {},
            res = open_with(|| ready(Ok(client.take().unwrap())), None, 7878) => panic!("unexpected result {res:?}"),
        }
        assert_eq!(
            timeout(Duration::from_secs(1), server.read(&mut [0]))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    }
}
