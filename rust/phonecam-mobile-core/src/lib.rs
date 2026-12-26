#![allow(dead_code, clippy::large_const_arrays)]

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use phonecam_discovery::{parse_qr_code_uri, DiscoveredService, ServiceBrowser};
use phonecam_protocol::{
    framing::MAX_FRAME_BYTES, CameraControl, Handshake, Message, StreamConfigurationOutcome,
    StreamConfigurationResult, StreamProfile, VideoCapabilitiesUpdate, VideoCodec, VideoFrame,
    PROTOCOL_VERSION,
};
use phonecam_transport::{ConnectionState, PhoneCamClient, PhoneCamServer, TransportConnection};
use serde::Deserialize;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::{mpsc::error::TryRecvError, oneshot};

struct CoreState {
    endpoint: String,
    streaming_enabled: bool,
    generation: u64,
    cancel_connect: Option<oneshot::Sender<()>>,
    client: Option<TransportClient>,
}

impl Default for CoreState {
    fn default() -> Self {
        Self {
            endpoint: USB_ENDPOINT.to_owned(),
            streaming_enabled: false,
            generation: 0,
            cancel_connect: None,
            client: None,
        }
    }
}

impl CoreState {
    fn disconnect(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
        if let Some(cancel) = self.cancel_connect.take() {
            let _ = cancel.send(());
        }
        self.streaming_enabled = false;
        if let Some(client) = self.client.take() {
            client.runtime.shutdown_background();
        }
    }
}

struct PendingConfiguration {
    request_id: u32,
    profile: StreamProfile,
    deadline: Instant,
}

struct TransportClient {
    runtime: Runtime,
    connection: TransportConnection,
    supported_profiles: Vec<StreamProfile>,
    active_profile: StreamProfile,
    pending_configuration: Option<PendingConfiguration>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VideoConfig {
    active_profile: StreamProfile,
    supported_profiles: Vec<StreamProfile>,
}

impl VideoConfig {
    fn handshake(&self) -> Handshake {
        Handshake {
            version: PROTOCOL_VERSION,
            device_name: "PhoneCam Mobile".to_owned(),
            supported_profiles: self.supported_profiles.clone(),
            active_profile: Some(self.active_profile),
        }
    }

    fn validate(&self) -> bool {
        self.handshake().validate().is_ok()
    }

    unsafe fn from_ffi(json: *const c_char) -> Option<Self> {
        if json.is_null() {
            return None;
        }
        let config: Self =
            serde_json::from_slice(unsafe { CStr::from_ptr(json) }.to_bytes()).ok()?;
        config.validate().then_some(config)
    }
}

const USB_ENDPOINT: &str = "127.0.0.1:7878";
const USB_WAIT_TIMEOUT: Duration = Duration::from_secs(40);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
// Match the desktop's deadline so a missing native callback cannot stall future controls.
const CONFIGURATION_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(not(test))]
fn usb_endpoint() -> &'static str {
    USB_ENDPOINT
}

// Keep loopback tests independent of a desktop already listening on 7878.
#[cfg(test)]
fn usb_endpoint() -> &'static str {
    static ENDPOINT: OnceLock<String> = OnceLock::new();
    ENDPOINT.get_or_init(|| {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .to_string()
    })
}

fn core_state() -> Option<MutexGuard<'static, CoreState>> {
    static STATE: OnceLock<Mutex<CoreState>> = OnceLock::new();
    let mut state = STATE.get_or_init(Mutex::default).lock().ok()?;
    if let Some(client) = state.client.as_mut() {
        if client.connection.current_state() == ConnectionState::Disconnected {
            state.disconnect();
        } else if client
            .pending_configuration
            .as_ref()
            .is_some_and(|pending| Instant::now() >= pending.deadline)
        {
            client.pending_configuration = None;
        }
    }
    Some(state)
}

fn format_endpoint(host: &str, port: u16) -> String {
    // QR and mDNS records carry the raw IPv6 address separately from the port.
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub fn ffi_test_message() -> String {
    "phonecam-mobile-core ffi ok".to_string()
}

pub fn configure_endpoint(host: String, port: u16) {
    let host = host.trim();
    if host.is_empty() || port == 0 {
        return;
    }
    if let Some(mut state) = core_state() {
        state.endpoint = format_endpoint(host, port);
    }
}

pub fn current_endpoint() -> String {
    core_state()
        .map(|state| state.endpoint.clone())
        .unwrap_or_else(|| CoreState::default().endpoint)
}

pub fn set_streaming_enabled(enabled: bool) {
    if let Some(mut state) = core_state() {
        state.streaming_enabled = enabled;
    }
}

pub fn is_streaming_enabled() -> bool {
    core_state().is_some_and(|state| state.streaming_enabled)
}

enum TransportTarget {
    Client(String),
    Usb,
}

fn initialize_transport(
    request: Option<u64>,
    target: TransportTarget,
    video_config: VideoConfig,
    timeout: Duration,
) -> bool {
    if tokio::runtime::Handle::try_current().is_ok() {
        return false;
    }
    let (cancel, cancelled) = oneshot::channel();
    // Release the lock for the handshake. Shutdown or another init invalidates this attempt.
    let generation = {
        let Some(mut state) = core_state() else {
            return false;
        };
        if request.is_some_and(|id| id == 0 || id != state.generation) {
            return false;
        }
        // Consume the reservation so even a duplicate worker cannot reuse it.
        state.disconnect();
        state.cancel_connect = Some(cancel);
        state.endpoint = match &target {
            TransportTarget::Client(endpoint) => endpoint.clone(),
            TransportTarget::Usb => usb_endpoint().to_owned(),
        };
        state.generation
    };
    let runtime = match Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .thread_name("phonecam-mobile-transport")
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => return false,
    };
    let handshake = video_config.handshake();
    let connect = async {
        match target {
            TransportTarget::Client(endpoint) => {
                // The transport resolves string endpoints synchronously. Keep DNS off the caller.
                let addresses: Vec<_> = tokio::net::lookup_host(endpoint).await?.collect();
                PhoneCamClient::connect(addresses.as_slice(), handshake).await
            }
            TransportTarget::Usb => {
                // A replacement must wait for the cancelled future to drop the old listener.
                static USB_PORT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
                let _port = USB_PORT.lock().await;
                let server = PhoneCamServer::bind(usb_endpoint(), handshake).await?;
                server.accept().await
            }
        }
    };
    let connection = runtime.block_on(async {
        tokio::select! {
            biased;
            _ = cancelled => None,
            result = tokio::time::timeout(timeout, connect) => result.ok().and_then(Result::ok),
        }
    });

    let Some(mut state) = core_state().filter(|state| state.generation == generation) else {
        runtime.shutdown_background();
        return false;
    };
    state.cancel_connect = None;
    let Some(connection) = connection.filter(|c| c.current_state() == ConnectionState::Streaming)
    else {
        // Dropping the runtime normally would wait for a timed-out DNS worker.
        runtime.shutdown_background();
        return false;
    };
    state.client = Some(TransportClient {
        runtime,
        connection,
        supported_profiles: video_config.supported_profiles,
        active_profile: video_config.active_profile,
        pending_configuration: None,
    });
    state.streaming_enabled = true;
    true
}

/// Raw C FFI entry point for codec-bearing Annex-B frame submission.
///
/// # Safety
///
/// Non-null `data` must point to `len` readable bytes for this call.
#[no_mangle]
pub unsafe extern "C" fn phonecam_send_video_frame(
    data: *const u8,
    len: usize,
    pts: u64,
    codec: u8,
    width: u16,
    height: u16,
    is_keyframe: bool,
) -> bool {
    if data.is_null() || len == 0 || len >= MAX_FRAME_BYTES {
        return false;
    }
    let codec = match VideoCodec::try_from(codec) {
        Ok(codec) => codec,
        Err(_) => return false,
    };
    let Some(state) = core_state() else {
        return false;
    };
    let Some(client) = state.client.as_ref() else {
        return false;
    };
    // Keep space for a capability change and its configuration result under video load.
    if !state.streaming_enabled || client.connection.sender().capacity() <= 2 {
        return false;
    }
    let mut frame = VideoFrame {
        data: Default::default(),
        pts_us: pts,
        codec,
        width,
        height,
        is_keyframe,
    };
    if frame.validate_against(client.active_profile).is_err() {
        return false;
    }
    frame.data = unsafe { std::slice::from_raw_parts(data, len) }
        .to_vec()
        .into();
    let message = Message::VideoFrame(frame);
    // Only near the wire limit can the variable-length metadata push the frame over it.
    if len > MAX_FRAME_BYTES - 64 && phonecam_protocol::framing::encode_frame(&message).is_err() {
        return false;
    }
    try_enqueue(client.connection.sender(), message)
}

/// Initialize transport from exact, validated profile metadata.
///
/// # Safety
///
/// `host` and `video_config_json` must be valid NUL-terminated UTF-8 strings.
#[no_mangle]
pub unsafe extern "C" fn phonecam_transport_init(
    host: *const c_char,
    port: u16,
    video_config_json: *const c_char,
) -> bool {
    unsafe { init_client(None, host, port, video_config_json) }
}

/// Cancel previous work and reserve the next connection before dispatching its
/// worker. Shutdown invalidates the token even if that worker has not started.
#[no_mangle]
pub extern "C" fn phonecam_transport_reserve() -> u64 {
    let Some(mut state) = core_state() else {
        return 0;
    };
    state.disconnect();
    state.generation
}

/// Connect on a worker using the most recent reservation.
///
/// # Safety
///
/// Both strings must be valid NUL-terminated UTF-8 for this call.
#[no_mangle]
pub unsafe extern "C" fn phonecam_transport_init_wifi(
    request: u64,
    host: *const c_char,
    port: u16,
    video_config_json: *const c_char,
) -> bool {
    unsafe { init_client(Some(request), host, port, video_config_json) }
}

unsafe fn init_client(
    request: Option<u64>,
    host: *const c_char,
    port: u16,
    video_config_json: *const c_char,
) -> bool {
    if host.is_null() || port == 0 {
        return false;
    }
    let host = match unsafe { CStr::from_ptr(host) }.to_str() {
        Ok(host) if !host.trim().is_empty() => host.trim(),
        _ => return false,
    };
    let Some(config) = (unsafe { VideoConfig::from_ffi(video_config_json) }) else {
        return false;
    };
    initialize_transport(
        request,
        TransportTarget::Client(format_endpoint(host, port)),
        config,
        CONNECT_TIMEOUT,
    )
}

/// Wait on loopback for one usbmuxd peer, including its v2 handshake.
///
/// # Safety
///
/// `video_config_json` must be a valid NUL-terminated UTF-8 string for this call.
#[no_mangle]
pub unsafe extern "C" fn phonecam_transport_init_usb(
    request: u64,
    video_config_json: *const c_char,
) -> bool {
    let Some(config) = (unsafe { VideoConfig::from_ffi(video_config_json) }) else {
        return false;
    };
    initialize_transport(
        Some(request),
        TransportTarget::Usb,
        config,
        USB_WAIT_TIMEOUT,
    )
}

#[no_mangle]
pub extern "C" fn phonecam_transport_shutdown() {
    if let Some(mut state) = core_state() {
        state.disconnect();
    }
}

#[no_mangle]
pub extern "C" fn phonecam_transport_is_connected() -> bool {
    core_state().is_some_and(|state| state.client.is_some())
}

fn control_command_json(control: &CameraControl) -> Option<String> {
    let value = match control {
        CameraControl::SwitchCamera { front } => {
            serde_json::json!({"type": "switch_camera", "front": front})
        }
        CameraControl::RequestKeyframe => serde_json::json!({"type": "request_keyframe"}),
        CameraControl::ConfigureStream {
            request_id,
            profile,
        } => serde_json::json!({
            "type": "configure_stream",
            "request_id": request_id,
            "profile": profile,
        }),
    };
    serde_json::to_string(&value).ok()
}

#[no_mangle]
pub extern "C" fn phonecam_poll_control_command_json() -> *mut c_char {
    let Some(mut state) = core_state() else {
        return std::ptr::null_mut();
    };
    let Some(client) = state.client.as_mut() else {
        return std::ptr::null_mut();
    };
    if client.pending_configuration.is_some() {
        return std::ptr::null_mut();
    }

    loop {
        let control = match client.connection.receiver().try_recv() {
            Ok(Message::CameraControl(control)) => control,
            Ok(Message::Disconnect(_)) | Err(TryRecvError::Disconnected) => {
                state.disconnect();
                return std::ptr::null_mut();
            }
            Ok(_) => continue,
            Err(TryRecvError::Empty) => return std::ptr::null_mut(),
        };
        if let CameraControl::ConfigureStream {
            request_id,
            profile,
        } = control
        {
            if profile.validate().is_err() {
                continue;
            }
            client.pending_configuration = Some(PendingConfiguration {
                request_id,
                profile,
                deadline: Instant::now() + CONFIGURATION_TIMEOUT,
            });
        }
        return control_command_json(&control)
            .and_then(|json| CString::new(json).ok())
            .map(CString::into_raw)
            .unwrap_or(std::ptr::null_mut());
    }
}

fn profile_from_ffi(codec: u8, width: u16, height: u16, fps: u8) -> Option<StreamProfile> {
    let profile = StreamProfile {
        codec: VideoCodec::try_from(codec).ok()?,
        width,
        height,
        fps,
    };
    profile.validate().ok()?;
    Some(profile)
}

fn try_enqueue(sender: &tokio::sync::mpsc::Sender<Message>, message: Message) -> bool {
    sender.try_send(message).is_ok()
}

#[no_mangle]
pub extern "C" fn phonecam_peer_supports_profile(
    codec: u8,
    width: u16,
    height: u16,
    fps: u8,
) -> bool {
    let Some(profile) = profile_from_ffi(codec, width, height, fps) else {
        return false;
    };
    core_state()
        .and_then(|state| {
            state.client.as_ref().map(|client| {
                client
                    .connection
                    .peer_handshake()
                    .supported_profiles
                    .contains(&profile)
            })
        })
        .unwrap_or(false)
}

/// Queue a capability update and commit it locally only after enqueue succeeds.
///
/// # Safety
///
/// Non-null `profiles_json` must point to a NUL-terminated UTF-8 JSON array.
#[no_mangle]
pub unsafe extern "C" fn phonecam_update_video_capabilities(profiles_json: *const c_char) -> bool {
    if profiles_json.is_null() {
        return false;
    }
    let json = match unsafe { CStr::from_ptr(profiles_json) }.to_str() {
        Ok(json) => json,
        Err(_) => return false,
    };
    let profiles: Vec<StreamProfile> = match serde_json::from_str(json) {
        Ok(profiles) => profiles,
        Err(_) => return false,
    };
    let Some(mut state) = core_state() else {
        return false;
    };
    let Some(client) = state.client.as_mut() else {
        return false;
    };
    let update = VideoCapabilitiesUpdate {
        supported_profiles: profiles.clone(),
    };
    if update.validate(client.active_profile).is_err() {
        return false;
    }
    if !try_enqueue(
        client.connection.sender(),
        Message::VideoCapabilitiesUpdate(update),
    ) {
        return false;
    }
    client.supported_profiles = profiles;
    true
}

#[no_mangle]
pub extern "C" fn phonecam_report_stream_configuration(
    request_id: u32,
    result_code: u8,
    codec: u8,
    width: u16,
    height: u16,
    fps: u8,
) -> bool {
    let Some(mut state) = core_state() else {
        return false;
    };
    let Some(client) = state.client.as_mut() else {
        return false;
    };
    let pending = client.pending_configuration.as_ref();
    // Zero denotes a phone-initiated change only when no desktop request is pending.
    if pending.map_or(0, |pending| pending.request_id) != request_id {
        return false;
    }

    let result = match result_code {
        0 => {
            let Some(profile) = profile_from_ffi(codec, width, height, fps) else {
                return false;
            };
            // Both platforms may fall back to a common codec at the requested size and rate.
            if pending.is_some_and(|pending| {
                profile.width != pending.profile.width
                    || profile.height != pending.profile.height
                    || profile.fps != pending.profile.fps
            }) || !client.supported_profiles.contains(&profile)
                || !client
                    .connection
                    .peer_handshake()
                    .supported_profiles
                    .contains(&profile)
            {
                return false;
            }
            StreamConfigurationOutcome::Applied(profile)
        }
        1 => StreamConfigurationOutcome::UnsupportedProfile,
        2 => StreamConfigurationOutcome::CaptureConfigurationFailed,
        3 => StreamConfigurationOutcome::EncoderInitializationFailed,
        _ => return false,
    };
    let applied_profile = match result {
        StreamConfigurationOutcome::Applied(profile) => Some(profile),
        _ => None,
    };
    let message =
        Message::StreamConfigurationResult(StreamConfigurationResult { request_id, result });
    if !try_enqueue(client.connection.sender(), message) {
        return false;
    }
    if let Some(profile) = applied_profile {
        client.active_profile = profile;
    }
    client.pending_configuration = None;
    true
}

/// Parse a QR code URI and return the parsed result as a C string.
///
/// Returns a pointer to an allocated C string in the format "ip|port|name".
/// The caller is responsible for freeing the returned pointer using `phonecam_string_free`.
///
/// # Safety
///
/// - A non-null `uri` must point to a null-terminated UTF-8 string.
/// - The string pointed to by `uri` must remain valid for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn phonecam_parse_qr_code_uri(uri: *const c_char) -> *mut c_char {
    if uri.is_null() {
        return std::ptr::null_mut();
    }

    let uri = match unsafe { CStr::from_ptr(uri) }.to_str() {
        Ok(uri) => uri,
        Err(_) => return std::ptr::null_mut(),
    };

    let parsed = match parse_qr_code_uri(uri) {
        Ok(parsed) if parsed.port != 0 => parsed,
        _ => return std::ptr::null_mut(),
    };

    CString::new(format!("{}|{}|{}", parsed.ip, parsed.port, parsed.name))
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

/// Discover PhoneCam desktop services over mDNS and return newline-delimited records.
///
/// Each record uses `name|ip|port|version`. The returned string must be released
/// with [`phonecam_string_free`]. A null pointer indicates discovery failure.
#[no_mangle]
pub extern "C" fn phonecam_discover_desktops(timeout_ms: u32) -> *mut c_char {
    if tokio::runtime::Handle::try_current().is_ok() {
        return std::ptr::null_mut();
    }
    let timeout = Duration::from_millis(u64::from(timeout_ms.clamp(100, 5_000)));
    let runtime = match Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(_) => return std::ptr::null_mut(),
    };
    let browser = match ServiceBrowser::new() {
        Ok(browser) => browser,
        Err(_) => return std::ptr::null_mut(),
    };
    let services = match runtime.block_on(browser.discover(timeout)) {
        Ok(services) => services,
        Err(_) => return std::ptr::null_mut(),
    };

    CString::new(format_discovered_services(&services))
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

fn format_discovered_services(services: &[DiscoveredService]) -> String {
    services
        .iter()
        .filter(|service| service.port != 0)
        .map(|service| {
            // Swift splits on Unicode newlines, and a single NUL would invalidate every record.
            let separator = |c: char| c.is_control() || matches!(c, '|' | '\u{2028}' | '\u{2029}');
            let name = service.name.replace(separator, " ");
            let version = service.version.replace(separator, " ");
            format!("{name}|{}|{}|{version}", service.ip, service.port)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[no_mangle]
pub extern "C" fn phonecam_ffi_test_message() -> *mut c_char {
    CString::new(ffi_test_message())
        .expect("message string must not contain interior NULs")
        .into_raw()
}

/// Free a string pointer that was returned by a PhoneCam FFI function.
///
/// # Safety
///
/// - Non-null `ptr` must be returned by a PhoneCam FFI function returning `*mut c_char`.
/// - `ptr` must not have been freed before.
/// - After calling this function, `ptr` becomes invalid and must not be used again.
#[no_mangle]
pub unsafe extern "C" fn phonecam_string_free(ptr: *mut c_char) {
    if ptr.is_null() {
        return;
    }

    // SAFETY: The pointer must come from `CString::into_raw` in this crate and be freed once.
    unsafe {
        drop(CString::from_raw(ptr));
    }
}

uniffi::include_scaffolding!("phonecam");

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::io::Read;
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::{LazyLock, Mutex};

    static TEST_MUTEX: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    fn test_lock() -> std::sync::MutexGuard<'static, ()> {
        TEST_MUTEX
            .lock()
            .expect("test mutex should not be poisoned")
    }

    fn hevc_4k60() -> StreamProfile {
        StreamProfile {
            codec: VideoCodec::Hevc,
            width: 3840,
            height: 2160,
            fps: 60,
        }
    }

    #[test]
    fn video_config_json_requires_exact_valid_profiles() {
        let valid = r#"{"active_profile":{"codec":"h264","width":1280,"height":720,"fps":30},"supported_profiles":[{"codec":"h264","width":1280,"height":720,"fps":30},{"codec":"hevc","width":3840,"height":2160,"fps":60}]}"#;
        let config: VideoConfig = serde_json::from_str(valid).unwrap();
        assert!(config.validate());

        for invalid in [
            r#"{"active_profile":{"codec":"h264","width":1280,"height":720,"fps":30},"supported_profiles":[]}"#,
            r#"{"active_profile":{"codec":"h264","width":1280,"height":720,"fps":30},"supported_profiles":[{"codec":"hevc","width":3840,"height":2160,"fps":60}]}"#,
            r#"{"active_profile":{"codec":"av1","width":1280,"height":720,"fps":30},"supported_profiles":[]}"#,
            r#"{"active_profile":{"codec":"h264","width":1024,"height":768,"fps":30},"supported_profiles":[{"codec":"h264","width":1024,"height":768,"fps":30}]}"#,
            r#"{"active_profile":{"codec":"h264","width":1280,"height":720,"fps":30},"supported_profiles":[{"codec":"h264","width":1280,"height":720,"fps":30}],"extra":true}"#,
        ] {
            assert!(!serde_json::from_str::<VideoConfig>(invalid)
                .map(|config| config.validate())
                .unwrap_or(false));
        }
    }

    #[test]
    fn malformed_init_does_not_change_endpoint_or_open_transport() {
        let _lock = test_lock();
        phonecam_transport_shutdown();
        configure_endpoint("127.0.0.1".to_owned(), 7878);
        let host = CString::new("203.0.113.1").unwrap();
        let invalid = CString::new(r#"{"supported_profiles":[]}"#).unwrap();
        assert!(!unsafe { phonecam_transport_init(host.as_ptr(), 9999, invalid.as_ptr()) });
        assert_eq!(current_endpoint(), "127.0.0.1:7878");
    }

    #[test]
    fn control_json_has_typed_profiles_and_request_id_zero() {
        let cases = [
            (
                CameraControl::SwitchCamera { front: true },
                serde_json::json!({"type":"switch_camera","front":true}),
            ),
            (
                CameraControl::RequestKeyframe,
                serde_json::json!({"type":"request_keyframe"}),
            ),
            (
                CameraControl::ConfigureStream {
                    request_id: 0,
                    profile: hevc_4k60(),
                },
                serde_json::json!({
                    "type":"configure_stream",
                    "request_id":0,
                    "profile":{"codec":"hevc","width":3840,"height":2160,"fps":60}
                }),
            ),
        ];
        for (control, expected) in cases {
            let json = control_command_json(&control).unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&json).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn profile_queries_reject_unknown_codec_and_disconnected_peer() {
        let _lock = test_lock();
        phonecam_transport_shutdown();
        assert!(profile_from_ffi(0, 1280, 720, 30).is_some());
        assert!(profile_from_ffi(1, 3840, 2160, 60).is_some());
        assert!(profile_from_ffi(2, 1280, 720, 30).is_none());
        assert!(!phonecam_peer_supports_profile(0, 1280, 720, 30));
    }

    fn h264_4k60() -> StreamProfile {
        StreamProfile {
            codec: VideoCodec::H264,
            ..hevc_4k60()
        }
    }

    fn desktop_handshake() -> Handshake {
        Handshake {
            version: PROTOCOL_VERSION,
            device_name: "desktop".to_owned(),
            supported_profiles: vec![StreamProfile::H264_720P30, hevc_4k60(), h264_4k60()],
            active_profile: None,
        }
    }

    fn desktop() -> (Runtime, PhoneCamServer) {
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let server = runtime
            .block_on(PhoneCamServer::bind("127.0.0.1:0", desktop_handshake()))
            .unwrap();
        (runtime, server)
    }

    fn config_json(active: StreamProfile) -> CString {
        CString::new(
            serde_json::json!({
                "active_profile": active,
                "supported_profiles": [StreamProfile::H264_720P30, hevc_4k60(), h264_4k60()]
            })
            .to_string(),
        )
        .unwrap()
    }

    fn init(port: u16) -> bool {
        let config = config_json(StreamProfile::H264_720P30);
        unsafe { phonecam_transport_init(c"127.0.0.1".as_ptr(), port, config.as_ptr()) }
    }

    fn start_usb() -> std::thread::JoinHandle<bool> {
        let request = phonecam_transport_reserve();
        std::thread::spawn(move || unsafe {
            phonecam_transport_init_usb(request, config_json(hevc_4k60()).as_ptr())
        })
    }

    fn connect() -> (Runtime, TransportConnection) {
        let (runtime, server) = desktop();
        let addr = server.local_addr().unwrap();
        let accept = runtime.spawn(async move { server.accept().await.unwrap() });
        assert!(init(addr.port()));
        let peer = runtime.block_on(accept).unwrap();
        assert_eq!(
            peer.peer_handshake().active_profile,
            Some(StreamProfile::H264_720P30)
        );
        assert_eq!(current_endpoint(), addr.to_string());
        assert!(phonecam_transport_is_connected());
        assert!(is_streaming_enabled());
        (runtime, peer)
    }

    fn wait_until(mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !ready() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for mobile core"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn send_control(peer: &TransportConnection, control: CameraControl) {
        peer.sender()
            .try_send(Message::CameraControl(control.clone()))
            .unwrap();
        let expected = control_command_json(&control).unwrap();
        wait_until(|| {
            let ptr = phonecam_poll_control_command_json();
            if ptr.is_null() {
                return false;
            }
            let json = unsafe { CStr::from_ptr(ptr) }.to_str().unwrap().to_owned();
            unsafe { phonecam_string_free(ptr) };
            assert_eq!(json, expected);
            true
        });
    }

    fn receive(runtime: &Runtime, peer: &mut TransportConnection) -> Message {
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), peer.receiver().recv())
                .await
                .unwrap()
                .unwrap()
        })
    }

    fn send_frame(profile: StreamProfile) -> bool {
        let bytes = [0, 0, 0, 1, 0x65];
        unsafe {
            phonecam_send_video_frame(
                bytes.as_ptr(),
                bytes.len(),
                123,
                profile.codec as u8,
                profile.width,
                profile.height,
                true,
            )
        }
    }

    fn report(request_id: u32, result_code: u8, profile: StreamProfile) -> bool {
        phonecam_report_stream_configuration(
            request_id,
            result_code,
            profile.codec as u8,
            profile.width,
            profile.height,
            profile.fps,
        )
    }

    #[test]
    fn shutdown_cancels_in_flight_handshake() {
        let _lock = test_lock();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let init_thread = std::thread::spawn(move || init(addr.port()));
        let (mut peer, _) = server.accept().unwrap();
        peer.set_read_timeout(Some(CONNECT_TIMEOUT)).unwrap();
        peer.read_exact(&mut [0]).unwrap();
        phonecam_transport_shutdown();
        wait_until(|| init_thread.is_finished());
        assert!(!init_thread.join().unwrap());
        assert!(!phonecam_transport_is_connected());
        assert!(!is_streaming_enabled());
    }

    #[test]
    fn usb_uses_active_profile_and_closes_listener_after_handshake() {
        let _lock = test_lock();
        let runtime = Runtime::new().unwrap();
        for _ in 0..2 {
            let worker = start_usb();
            let mut peer = None;
            wait_until(|| {
                peer = runtime
                    .block_on(PhoneCamClient::connect(usb_endpoint(), desktop_handshake()))
                    .ok();
                peer.is_some()
            });
            let mut peer = peer.unwrap();
            assert!(worker.join().unwrap());
            assert_eq!(current_endpoint(), usb_endpoint());
            assert!(phonecam_transport_is_connected());
            assert_eq!(peer.peer_handshake().active_profile, Some(hevc_4k60()));
            assert!(std::net::TcpStream::connect(usb_endpoint()).is_err());
            send_control(&peer, CameraControl::RequestKeyframe);
            assert!(send_frame(hevc_4k60()));
            assert!(
                matches!(receive(&runtime, &mut peer), Message::VideoFrame(frame)
                if frame.validate_against(hevc_4k60()).is_ok())
            );
            drop(peer);
            wait_until(|| !phonecam_transport_is_connected());
            assert!(!is_streaming_enabled());
        }
    }

    #[test]
    fn usb_shutdown_cancels_queued_worker_accept_and_handshake() {
        let _lock = test_lock();
        let stale = phonecam_transport_reserve();
        phonecam_transport_shutdown();
        assert!(!unsafe { phonecam_transport_init_usb(stale, config_json(hevc_4k60()).as_ptr()) });

        let waiting = start_usb();
        wait_until(|| core_state().unwrap().cancel_connect.is_some());
        phonecam_transport_shutdown();
        wait_until(|| waiting.is_finished());
        assert!(!waiting.join().unwrap());

        let handshaking = start_usb();
        let mut socket = None;
        wait_until(|| {
            socket = std::net::TcpStream::connect(usb_endpoint()).ok();
            socket.is_some()
        });
        let mut socket = socket.unwrap();
        socket.set_read_timeout(Some(CONNECT_TIMEOUT)).unwrap();
        socket.read_exact(&mut [0]).unwrap();
        phonecam_transport_shutdown();
        wait_until(|| handshaking.is_finished());
        assert!(!handshaking.join().unwrap());
        assert!(!phonecam_transport_is_connected());
        assert!(std::net::TcpStream::connect(usb_endpoint()).is_err());
    }

    #[test]
    fn wifi_replaces_usb_and_rejects_late_usb_worker() {
        let _lock = test_lock();
        let stale = phonecam_transport_reserve();
        let waiting = start_usb();
        wait_until(|| core_state().unwrap().cancel_connect.is_some());
        let (runtime, server) = desktop();
        let port = server.local_addr().unwrap().port();
        let accept = runtime.spawn(async move { server.accept().await.unwrap() });
        let request = phonecam_transport_reserve();
        let config = config_json(StreamProfile::H264_720P30);
        assert!(unsafe {
            phonecam_transport_init_wifi(request, c"127.0.0.1".as_ptr(), port, config.as_ptr())
        });
        let peer = runtime.block_on(accept).unwrap();
        wait_until(|| waiting.is_finished());
        assert!(!waiting.join().unwrap());
        assert!(!unsafe { phonecam_transport_init_usb(stale, config.as_ptr()) });
        assert!(!unsafe { phonecam_transport_init_usb(request, config.as_ptr()) });
        send_control(&peer, CameraControl::RequestKeyframe);
        phonecam_transport_shutdown();
    }

    #[test]
    fn usb_timeout_releases_port_and_rejects_invalid_profiles() {
        let _lock = test_lock();
        let request = phonecam_transport_reserve();
        assert!(!unsafe { phonecam_transport_init_usb(request, std::ptr::null()) });
        assert!(!unsafe { phonecam_transport_init_usb(request, c"{}".as_ptr()) });
        let config = unsafe { VideoConfig::from_ffi(config_json(hevc_4k60()).as_ptr()) }.unwrap();
        assert!(!initialize_transport(
            Some(request),
            TransportTarget::Usb,
            config,
            Duration::from_millis(25)
        ));
        assert!(!phonecam_transport_is_connected());
        assert!(core_state().unwrap().cancel_connect.is_none());
        assert!(std::net::TcpStream::connect(usb_endpoint()).is_err());
    }

    #[test]
    fn failed_replacement_does_not_send_to_previous_peer() {
        let _lock = test_lock();
        let (_runtime, _peer) = connect();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let reject = std::thread::spawn(move || drop(listener.accept().unwrap()));
        assert!(!init(port));
        reject.join().unwrap();
        assert!(!phonecam_transport_is_connected());
        assert!(!is_streaming_enabled());
        assert!(!send_frame(StreamProfile::H264_720P30));
    }

    #[test]
    fn disconnect_clears_peer_and_pending_state() {
        let _lock = test_lock();
        let (_runtime, peer) = connect();
        assert!(phonecam_peer_supports_profile(1, 3840, 2160, 60));
        send_control(
            &peer,
            CameraControl::ConfigureStream {
                request_id: 1,
                profile: hevc_4k60(),
            },
        );
        drop(peer);
        wait_until(|| !phonecam_transport_is_connected());
        assert!(!phonecam_peer_supports_profile(1, 3840, 2160, 60));
        assert!(!is_streaming_enabled());
        assert!(!report(1, 0, hevc_4k60()));
    }

    #[test]
    fn stream_reports_match_request_and_allow_common_codec_fallback() {
        let _lock = test_lock();
        let (runtime, mut peer) = connect();
        send_control(
            &peer,
            CameraControl::ConfigureStream {
                request_id: u32::MAX,
                profile: hevc_4k60(),
            },
        );
        assert!(!report(0, 0, hevc_4k60()));
        assert!(!report(1, 1, hevc_4k60()));
        assert!(!report(u32::MAX, 0, StreamProfile::H264_720P30));
        assert!(!send_frame(h264_4k60()));
        assert!(report(u32::MAX, 0, h264_4k60()));
        assert_eq!(
            receive(&runtime, &mut peer),
            Message::StreamConfigurationResult(StreamConfigurationResult {
                request_id: u32::MAX,
                result: StreamConfigurationOutcome::Applied(h264_4k60())
            })
        );
        assert!(!send_frame(StreamProfile::H264_720P30));
        set_streaming_enabled(false);
        assert!(!send_frame(h264_4k60()));
        set_streaming_enabled(true);
        assert!(send_frame(h264_4k60()));
        assert!(
            matches!(receive(&runtime, &mut peer), Message::VideoFrame(frame)
            if frame.pts_us == 123 && frame.is_keyframe && frame.validate_against(h264_4k60()).is_ok())
        );
        assert!(report(0, 0, StreamProfile::H264_720P30));
        phonecam_transport_shutdown();
    }

    #[test]
    fn completed_zero_and_expired_requests_do_not_stall_polling() {
        let _lock = test_lock();
        let (_runtime, peer) = connect();
        send_control(
            &peer,
            CameraControl::ConfigureStream {
                request_id: 0,
                profile: hevc_4k60(),
            },
        );
        assert!(report(0, 1, hevc_4k60()));
        send_control(
            &peer,
            CameraControl::ConfigureStream {
                request_id: 7,
                profile: hevc_4k60(),
            },
        );
        {
            let mut state = core_state().unwrap();
            let client = state.client.as_mut().unwrap();
            client.pending_configuration.as_mut().unwrap().deadline = Instant::now();
        }
        assert!(!report(7, 0, hevc_4k60()));
        send_control(&peer, CameraControl::RequestKeyframe);
        peer.sender()
            .try_send(Message::Disconnect(phonecam_protocol::Disconnect {
                reason: None,
            }))
            .unwrap();
        wait_until(|| {
            assert!(phonecam_poll_control_command_json().is_null());
            !is_streaming_enabled()
        });
        assert!(!phonecam_transport_is_connected());
    }

    #[test]
    fn queue_full_never_commits_followup_state() {
        let _lock = test_lock();
        let (_runtime, peer) = connect();
        send_control(
            &peer,
            CameraControl::ConfigureStream {
                request_id: 5,
                profile: hevc_4k60(),
            },
        );
        let sender = core_state()
            .unwrap()
            .client
            .as_ref()
            .unwrap()
            .connection
            .sender()
            .clone();
        let mut permits = Vec::new();
        while let Ok(permit) = sender.try_reserve() {
            permits.push(permit);
        }
        let reduced =
            CString::new(serde_json::json!([StreamProfile::H264_720P30]).to_string()).unwrap();
        assert!(!unsafe { phonecam_update_video_capabilities(reduced.as_ptr()) });
        assert!(!report(5, 0, hevc_4k60()));
        permits.pop();
        assert!(!send_frame(StreamProfile::H264_720P30));
        assert!(report(5, 0, hevc_4k60()));
        assert!(!unsafe { phonecam_update_video_capabilities(reduced.as_ptr()) });
        phonecam_transport_shutdown();
    }

    #[test]
    fn oversized_frame_does_not_break_capability_updates() {
        let _lock = test_lock();
        let (runtime, mut peer) = connect();
        let bytes = vec![0u8; MAX_FRAME_BYTES];
        for len in [bytes.len(), bytes.len() - 1] {
            assert!(!unsafe {
                phonecam_send_video_frame(bytes.as_ptr(), len, 0, 0, 1280, 720, true)
            });
        }
        let profiles = vec![StreamProfile::H264_720P30];
        let json = CString::new(serde_json::to_string(&profiles).unwrap()).unwrap();
        assert!(unsafe { phonecam_update_video_capabilities(json.as_ptr()) });
        assert_eq!(
            receive(&runtime, &mut peer),
            Message::VideoCapabilitiesUpdate(VideoCapabilitiesUpdate {
                supported_profiles: profiles
            })
        );
        assert!(!report(0, 0, hevc_4k60()));
        assert!(send_frame(StreamProfile::H264_720P30));
        phonecam_transport_shutdown();
    }

    #[test]
    fn nested_runtime_and_invalid_ffi_inputs_fail_cleanly() {
        let _lock = test_lock();
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            assert!(!init(7878));
            assert!(phonecam_discover_desktops(100).is_null());
        });
        assert!(!unsafe { phonecam_send_video_frame(std::ptr::null(), 1, 0, 0, 1280, 720, true) });
        assert!(!unsafe { phonecam_update_video_capabilities(std::ptr::null()) });
        assert!(unsafe { phonecam_parse_qr_code_uri(std::ptr::null()) }.is_null());
        unsafe { phonecam_string_free(std::ptr::null_mut()) };
    }

    #[test]
    fn discovery_endpoints_are_usable_by_both_clients() {
        let uri = c"phonecam://[::1]:7878?name=Desk|top";
        let ptr = unsafe { phonecam_parse_qr_code_uri(uri.as_ptr()) };
        assert!(!ptr.is_null());
        assert_eq!(
            unsafe { CStr::from_ptr(ptr) }.to_str().unwrap(),
            "::1|7878|Desk|top"
        );
        unsafe { phonecam_string_free(ptr) };
        assert_eq!(format_endpoint("::1", 7878), "[::1]:7878");
        assert_eq!(format_endpoint("[::1]", 7878), "[::1]:7878");
        assert!(unsafe {
            phonecam_parse_qr_code_uri(c"phonecam://127.0.0.1:0?name=Desktop".as_ptr())
        }
        .is_null());
        let service = DiscoveredService {
            name: "Office\0Desk\u{2028}top".to_owned(),
            ip: "::1".parse().unwrap(),
            port: 7878,
            version: "2|beta\r".to_owned(),
        };
        assert_eq!(
            format_discovered_services(&[
                service.clone(),
                DiscoveredService { port: 0, ..service }
            ]),
            "Office Desk top|::1|7878|2 beta "
        );
    }

    #[test]
    fn parse_qr_and_discovery_formats_remain_stable() {
        let uri = CString::new("phonecam://192.168.0.42:7878?name=Desktop").unwrap();
        let ptr = unsafe { phonecam_parse_qr_code_uri(uri.as_ptr()) };
        assert!(!ptr.is_null());
        assert_eq!(
            unsafe { CStr::from_ptr(ptr) }.to_str().unwrap(),
            "192.168.0.42|7878|Desktop"
        );
        unsafe { phonecam_string_free(ptr) };

        let services = vec![DiscoveredService {
            name: "Office|Desktop".to_owned(),
            ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)),
            port: 7878,
            version: "0.1.0".to_owned(),
        }];
        assert_eq!(
            format_discovered_services(&services),
            "Office Desktop|192.168.1.20|7878|0.1.0"
        );
    }
}
