//! Desktop host for Android Open Accessory (AOA), without USB debugging.
//! https://source.android.com/docs/core/interaction/accessories/aoa
//!
//! Use a data cable, unlock the phone, select File Transfer (MTP) or PTP,
//! then accept the PhoneCam accessory prompt. Both the original phone and
//! Google 18d1:2d00/2d01 need libusb access. Linux may need udev permissions
//! for both IDs, Windows a compatible driver (e.g. WinUSB) in both modes.
//! Close competing USB clients (including macOS photo import tools). Never
//! forcibly detach a kernel driver or take over an existing AOA session.

use std::{
    io,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use rusb::{
    Context, Device, DeviceDescriptor, DeviceHandle, Direction, Error, TransferType, UsbContext,
};
use tokio::{
    io::{duplex, split, AsyncReadExt, AsyncWriteExt, DuplexStream},
    sync::oneshot,
    task::spawn_blocking,
};

const CONTROL_TIMEOUT: Duration = Duration::from_millis(500);
const SWITCH_TIMEOUT: Duration = Duration::from_secs(10);
const BULK_TIMEOUT: Duration = Duration::from_millis(100);
const CHUNK: usize = 16 * 1024;
const ACCESS_HELP: &str = "Check USB permissions or drivers in both phone and accessory modes, close other USB clients and reconnect the cable.";

type Handle = DeviceHandle<Context>;

/// Closing the stream ends the USB session. Replug before starting a new one:
/// Android doesn't expose the host's AOA identification strings over USB.
pub async fn open(serial: Option<String>) -> Result<DuplexStream, String> {
    let (tx, rx) = oneshot::channel();
    spawn_blocking(move || {
        // Dropping the open future closes rx, including during re-enumeration.
        let result = connect(serial.as_deref(), || {
            if tx.is_closed() {
                Err("USB connection cancelled".to_owned())
            } else {
                Ok(())
            }
        });
        let _ = tx.send(result);
    });
    let accessory = rx.await.map_err(|_| "USB setup worker stopped")??;
    Ok(bridge(accessory))
}

#[derive(PartialEq, Eq, Debug)]
struct Port {
    bus: u8,
    path: Vec<u8>,
}

impl Port {
    fn of(device: &Device<Context>) -> Option<Self> {
        let path = device.port_numbers().ok()?;
        (!path.is_empty() && !path.contains(&0)).then(|| Self {
            bus: device.bus_number(),
            path,
        })
    }

    fn matches_accessory(&self, vendor: u16, product: u16, port: Option<&Self>) -> bool {
        // PhoneCam doesn't request audio, so only the two AOA data modes
        // (with and without the separate debug interface) are expected.
        vendor == 0x18d1 && matches!(product, 0x2d00 | 0x2d01) && port == Some(self)
    }
}

struct Phone {
    handle: Handle,
    serial: Option<String>,
}

fn usb_error(error: Error) -> String {
    format!("Android USB connection failed ({error}). {ACCESS_HELP}")
}

fn read_serial(handle: &Handle, descriptor: &DeviceDescriptor) -> Option<String> {
    descriptor.serial_number_string_index()?;
    let language = *handle.read_languages(CONTROL_TIMEOUT).ok()?.first()?;
    handle
        .read_serial_number_string(language, descriptor, CONTROL_TIMEOUT)
        .ok()
        .filter(|s| !s.is_empty())
}

fn matches_serial(requested: Option<&str>, actual: Option<&str>) -> bool {
    requested.is_none() || requested == actual
}

fn phone_interface(class: u8, subclass: u8, protocol: u8, endpoints: u8) -> bool {
    // MTP/PTP, vendor-specific MTP, or a phone with debugging already on.
    // In particular don't probe arbitrary vendor-specific bulk interfaces.
    matches!(
        (class, subclass, protocol, endpoints),
        (6, 1, 1, 3) | (0xff, 0xff, 0, 3) | (0xff, 0x42, 1, 2)
    )
}

fn supports_aoa(reply: &[u8]) -> bool {
    matches!(reply, [1 | 2, 0])
}

fn find_phone(
    context: &Context,
    requested: Option<&str>,
    check: &impl Fn() -> Result<(), String>,
) -> Result<Phone, String> {
    let mut phones = Vec::new();
    let mut failure = None;
    for device in context.devices().map_err(usb_error)?.iter() {
        check()?;
        let Ok(desc) = device.device_descriptor() else {
            continue;
        };
        if desc.vendor_id() == 0x18d1 && (0x2d00..=0x2d05).contains(&desc.product_id()) {
            continue;
        }
        let Ok(config) = device.active_config_descriptor() else {
            continue;
        };
        let mut candidate = false;
        for descriptor in config
            .interfaces()
            .flat_map(|i| i.descriptors())
            .filter(|d| d.setting_number() == 0)
        {
            let class = descriptor.class_code();
            let subclass = descriptor.sub_class_code();
            let protocol = descriptor.protocol_code();
            let endpoints = descriptor.num_endpoints();
            // A nonstandard VID/PID can still expose an existing accessory
            // interface alongside a debug interface. Leave both untouched.
            if (class, subclass, protocol, endpoints) == (0xff, 0xff, 0, 2) {
                candidate = false;
                break;
            }
            candidate |= phone_interface(class, subclass, protocol, endpoints);
        }
        if !candidate {
            continue;
        }
        let handle = match device.open() {
            Ok(h) => h,
            Err(e) => {
                failure = Some(e);
                continue;
            }
        };
        let serial = read_serial(&handle, &desc);
        if !matches_serial(requested, serial.as_deref()) {
            continue;
        }
        check()?;
        let mut reply = [0; 2];
        // GET_PROTOCOL is the only vendor request before selection.
        match handle.read_control(0xc0, 51, 0, 0, &mut reply, CONTROL_TIMEOUT) {
            Ok(n) if supports_aoa(&reply[..n]) => phones.push(Phone { handle, serial }),
            Ok(_) | Err(Error::Pipe) => {}
            Err(e) => failure = Some(e),
        }
    }
    select_phone(phones, requested, failure)
}

fn select_phone<T>(
    mut phones: Vec<T>,
    requested: Option<&str>,
    failure: Option<Error>,
) -> Result<T, String> {
    if phones.len() > 1 {
        return Err("Multiple compatible Android phones. Specify a unique USB serial or connect only one phone.".into());
    }
    if let Some(e) = failure {
        if requested.is_none() || phones.is_empty() {
            return Err(usb_error(e));
        }
    }
    phones.pop().ok_or_else(|| {
        let target = requested.map_or(String::new(), |s| format!(" with USB serial {s}"));
        format!("No compatible Android phone{target} found. Replug the data cable, unlock the phone and select File Transfer or PTP.")
    })
}

fn connect(
    serial: Option<&str>,
    check: impl Fn() -> Result<(), String>,
) -> Result<Accessory, String> {
    // Don't let concurrent opens interleave their identification strings.
    static SETUP: Mutex<()> = Mutex::new(());
    let _setup = SETUP
        .try_lock()
        .map_err(|_| "Another Android USB connection is starting")?;
    check()?;
    let context = Context::new().map_err(usb_error)?;
    let phone = find_phone(&context, serial, &check)?;
    let port = Port::of(&phone.handle.device())
        .ok_or("Cannot safely identify this phone's USB port across the accessory mode switch")?;
    start_accessory(&check, |request, index, data| {
        phone
            .handle
            .write_control(0x40, request, 0, index, data, CONTROL_TIMEOUT)
    })?;
    drop(phone.handle);

    // USB device addresses can change. Only follow the selected physical port,
    // and verify the original serial again when the phone reported one.
    let deadline = Instant::now() + SWITCH_TIMEOUT;
    let mut last_error = None;
    while Instant::now() < deadline {
        check()?;
        for device in context.devices().map_err(usb_error)?.iter() {
            let Ok(desc) = device.device_descriptor() else {
                continue;
            };
            if !port.matches_accessory(
                desc.vendor_id(),
                desc.product_id(),
                Port::of(&device).as_ref(),
            ) {
                continue;
            }
            check()?;
            // Permissions and drivers can lag the arrival of the new device.
            match claim(&device, &desc, phone.serial.as_deref(), &check) {
                Ok(accessory) => return Ok(accessory),
                Err(e) => last_error = Some(e),
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(last_error.unwrap_or_else(|| {
        format!("Timed out waiting for the selected phone in USB accessory mode. {ACCESS_HELP}")
    }))
}

fn start_accessory(
    check: impl Fn() -> Result<(), String>,
    mut send: impl FnMut(u8, u16, &[u8]) -> rusb::Result<usize>,
) -> Result<(), String> {
    let strings: &[&[u8]] = &[
        b"PhoneCam\0",
        b"PhoneCam\0",
        b"PhoneCam USB camera\0",
        b"1.0\0",
    ];
    for (index, data) in strings.iter().enumerate() {
        check()?;
        if send(52, index as u16, data).map_err(usb_error)? != data.len() {
            return Err("Incomplete USB accessory identification transfer".into());
        }
    }
    check()?;
    send(53, 0, &[]).map_err(usb_error)?;
    Ok(())
}

struct Accessory {
    handle: Handle,
    input: u8,
    output: u8,
    packet_size: usize,
}

fn claim(
    device: &Device<Context>,
    desc: &DeviceDescriptor,
    serial: Option<&str>,
    check: impl Fn() -> Result<(), String>,
) -> Result<Accessory, String> {
    let handle = device.open().map_err(usb_error)?;
    if !matches_serial(serial, read_serial(&handle, desc).as_deref()) {
        return Err(
            "USB serial changed during the accessory mode switch. Reconnect the selected phone."
                .into(),
        );
    }
    let config = device.config_descriptor(0).map_err(usb_error)?;
    let invalid = "Unexpected Android accessory interface or bulk endpoints";
    let interface = config.interfaces().next().ok_or(invalid)?;
    let descriptor = interface
        .descriptors()
        .find(|d| {
            d.interface_number() == 0
                && d.setting_number() == 0
                && (d.class_code(), d.sub_class_code(), d.protocol_code()) == (0xff, 0xff, 0)
        })
        .ok_or(invalid)?;
    if config.number() != 1 || descriptor.num_endpoints() != 2 {
        return Err(invalid.into());
    }
    let endpoint = |direction| {
        descriptor
            .endpoint_descriptors()
            .find(|e| {
                e.transfer_type() == TransferType::Bulk
                    && e.direction() == direction
                    && e.number() != 0
                    && matches!(e.max_packet_size(), 8 | 16 | 32 | 64 | 512 | 1024)
            })
            .ok_or(invalid)
    };
    let input = endpoint(Direction::In)?;
    let output = endpoint(Direction::Out)?;
    check()?;
    if handle.active_configuration().map_err(usb_error)? != 1 {
        handle.set_active_configuration(1).map_err(usb_error)?;
    }
    check()?;
    handle.claim_interface(0).map_err(usb_error)?;
    // rusb releases the interface on drop, after the last bulk transfer.
    Ok(Accessory {
        handle,
        input: input.address(),
        output: output.address(),
        packet_size: usize::from(output.max_packet_size()),
    })
}

trait Bulk: Send + Sync + 'static {
    fn read(&self, buf: &mut [u8]) -> rusb::Result<usize>;
    fn write(&self, buf: &[u8]) -> rusb::Result<usize>;
    fn packet_size(&self) -> usize;
}

impl Bulk for Accessory {
    fn read(&self, buf: &mut [u8]) -> rusb::Result<usize> {
        self.handle.read_bulk(self.input, buf, BULK_TIMEOUT)
    }

    fn write(&self, buf: &[u8]) -> rusb::Result<usize> {
        self.handle.write_bulk(self.output, buf, BULK_TIMEOUT)
    }

    fn packet_size(&self) -> usize {
        self.packet_size
    }
}

fn bridge(usb: impl Bulk) -> DuplexStream {
    let (application, transport) = duplex(4 * CHUNK);
    let (mut from_app, mut to_app) = split(transport);
    let usb = Arc::new(usb);
    tokio::spawn(async move {
        // One outstanding transfer per direction. Closing either side drops
        // both futures, leaving at most one timed libusb call per direction.
        let incoming = async {
            let mut buf = vec![0; CHUNK];
            loop {
                let reader = usb.clone();
                let result;
                (buf, result) = spawn_blocking(move || {
                    let result = reader.read(&mut buf);
                    (buf, result)
                })
                .await?;
                match result {
                    // A phone waiting for accessory permission can be idle
                    // indefinitely. A zero-length USB packet is not EOF.
                    Ok(0) | Err(Error::Timeout | Error::Interrupted) => continue,
                    Ok(n) => to_app.write_all(&buf[..n]).await?,
                    Err(e) => return Err(io::Error::other(e)),
                }
            }
        };
        let outgoing = async {
            let mut buf = vec![0; CHUNK];
            loop {
                let n = from_app.read(&mut buf).await?;
                if n == 0 {
                    return Ok(());
                }
                let mut offset = 0;
                let deadline = Instant::now() + Duration::from_secs(2);
                while offset < n {
                    if Instant::now() >= deadline {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    // Android's pending read completes on a short packet.
                    // Split exact multiples instead of relying on host ZLP support.
                    let end = if (n - offset) % usb.packet_size() == 0 {
                        n - 1
                    } else {
                        n
                    };
                    let writer = usb.clone();
                    let result;
                    (buf, result) = spawn_blocking(move || {
                        let result = writer.write(&buf[offset..end]);
                        (buf, result)
                    })
                    .await?;
                    match result {
                        Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                        Ok(written) => offset += written,
                        Err(Error::Timeout | Error::Interrupted) => continue,
                        Err(e) => return Err(io::Error::other(e)),
                    }
                }
            }
        };
        let result: io::Result<()> = tokio::select! {
            result = incoming => result,
            result = outgoing => result,
        };
        if let Err(error) = result {
            log::debug!("Android USB session ended: {error}");
        }
        // Releasing a claimed interface can block in libusb.
        spawn_blocking(move || drop(usb));
    });
    application
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use tokio::{sync::mpsc as async_mpsc, time::timeout};

    #[test]
    fn targets_only_supported_phones_and_data_accessories() {
        assert!(phone_interface(6, 1, 1, 3));
        assert!(!phone_interface(0xff, 0xff, 0, 2));
        assert!(!phone_interface(3, 1, 1, 1));
        assert!(supports_aoa(&[1, 0]));
        assert!(supports_aoa(&[2, 0]));
        for reply in [&[1][..], &[0, 1], &[0, 0], &[0xff, 0xff]] {
            assert!(!supports_aoa(reply));
        }
    }

    #[test]
    fn only_follows_the_same_bus_and_full_port_path() {
        let port = Port {
            bus: 1,
            path: vec![2, 4],
        };
        let same = Some(&port);
        assert!(port.matches_accessory(0x18d1, 0x2d00, same));
        assert!(port.matches_accessory(0x18d1, 0x2d01, same));
        assert!(!port.matches_accessory(0x1234, 0x2d00, same));
        assert!(!port.matches_accessory(0x18d1, 0x2d02, same));
        assert!(!port.matches_accessory(0x18d1, 0x2d00, None));
        for other in [
            Port {
                bus: 2,
                path: vec![2, 4],
            },
            Port {
                bus: 1,
                path: vec![3, 4],
            },
        ] {
            assert!(!port.matches_accessory(0x18d1, 0x2d00, Some(&other)));
        }
    }

    #[test]
    fn selection_requires_a_unique_serial_match() {
        assert!(!matches_serial(Some("A"), None));
        assert!(!matches_serial(Some("A"), Some("a")));
        assert!(matches_serial(Some("A"), Some("A")));
        assert!(matches_serial(None, None));
        assert!(select_phone(vec![1, 2], None, None).is_err());
        assert!(select_phone(vec![1, 2], Some("A"), None).is_err());
        assert!(select_phone(vec![1], None, Some(Error::Access)).is_err());
        assert_eq!(select_phone(vec![1], Some("A"), None), Ok(1));
    }

    #[test]
    fn identification_is_complete_and_ordered_before_start() {
        let mut requests = Vec::new();
        start_accessory(
            || Ok(()),
            |request, index, data| {
                requests.push((request, index, data.to_vec()));
                Ok(data.len())
            },
        )
        .unwrap();
        assert_eq!(
            requests,
            [
                (52, 0, b"PhoneCam\0".to_vec()),
                (52, 1, b"PhoneCam\0".to_vec()),
                (52, 2, b"PhoneCam USB camera\0".to_vec()),
                (52, 3, b"1.0\0".to_vec()),
                (53, 0, vec![]),
            ]
        );
    }

    #[test]
    fn cancelled_or_short_identification_never_switches() {
        let cancelled = AtomicBool::new(false);
        assert!(start_accessory(
            || if cancelled.load(Ordering::Relaxed) {
                Err("cancelled".into())
            } else {
                Ok(())
            },
            |request, index, data| {
                assert_eq!(request, 52);
                cancelled.store(index == 3, Ordering::Relaxed);
                Ok(data.len())
            }
        )
        .is_err());
        assert!(start_accessory(
            || Ok(()),
            |request, _, _| {
                assert_eq!(request, 52);
                Ok(1)
            }
        )
        .is_err());
    }

    struct Mock {
        input: Mutex<mpsc::Receiver<rusb::Result<Vec<u8>>>>,
        output: async_mpsc::UnboundedSender<Vec<u8>>,
        first_write: AtomicBool,
    }

    impl Bulk for Mock {
        fn read(&self, buf: &mut [u8]) -> rusb::Result<usize> {
            let packet = self
                .input
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_millis(10))
                .map_err(|_| Error::Timeout)??;
            buf[..packet.len()].copy_from_slice(&packet);
            Ok(packet.len())
        }

        fn write(&self, buf: &[u8]) -> rusb::Result<usize> {
            assert!(buf.len() <= CHUNK);
            assert_ne!(buf.len() % self.packet_size(), 0);
            if self.first_write.swap(false, Ordering::Relaxed) {
                return Err(Error::Timeout);
            }
            let n = buf.len().min(777);
            self.output.send(buf[..n].to_vec()).unwrap();
            Ok(n)
        }

        fn packet_size(&self) -> usize {
            512
        }
    }

    type MockConnection = (
        DuplexStream,
        mpsc::Sender<rusb::Result<Vec<u8>>>,
        async_mpsc::UnboundedReceiver<Vec<u8>>,
    );

    fn mock() -> MockConnection {
        let (send, input) = mpsc::channel();
        let (output, receive) = async_mpsc::unbounded_channel();
        let stream = bridge(Mock {
            input: Mutex::new(input),
            output,
            first_write: AtomicBool::new(true),
        });
        (stream, send, receive)
    }

    #[tokio::test]
    async fn idle_reads_and_empty_packets_are_not_disconnects() {
        let (mut stream, send, mut receive) = mock();
        for result in [
            Err(Error::Timeout),
            Ok(vec![]),
            Err(Error::Interrupted),
            Ok(vec![1]),
            Ok(vec![2, 3]),
            Err(Error::NoDevice),
        ] {
            send.send(result).unwrap();
        }
        timeout(Duration::from_secs(2), async {
            let mut bytes = vec![];
            stream.read_to_end(&mut bytes).await.unwrap();
            assert_eq!(bytes, [1, 2, 3]);
            assert!(stream.write_all(&[4]).await.is_err());
            assert!(receive.recv().await.is_none());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn blocked_reader_allows_short_writes_and_teardown() {
        let (mut stream, send, mut receive) = mock();
        for _ in 0..8 {
            send.send(Ok(vec![42; CHUNK])).unwrap();
        }
        let bytes: Vec<_> = (0..CHUNK * 2).map(|i| i as u8).collect();
        timeout(Duration::from_secs(2), async {
            stream.write_all(&bytes).await.unwrap();
            let mut actual = vec![];
            while actual.len() < bytes.len() {
                actual.extend(receive.recv().await.unwrap());
            }
            assert_eq!(actual, bytes);
            drop(stream);
            assert!(receive.recv().await.is_none());
        })
        .await
        .unwrap();
    }
}
