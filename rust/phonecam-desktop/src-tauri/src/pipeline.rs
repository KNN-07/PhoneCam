use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use phonecam_protocol::{
    CameraControl, Handshake, Message, StreamConfigurationOutcome, StreamProfile, VideoCodec,
    PROTOCOL_VERSION, SUPPORTED_DIMENSIONS, SUPPORTED_FRAME_RATES,
};
use phonecam_transport::{ConnectionState, TransportConnection};
use tokio::{
    sync::{mpsc, oneshot, watch, Mutex as TokioMutex},
    task::JoinHandle,
    time::{interval, Instant, MissedTickBehavior},
};

use crate::{
    adb::AdbManager,
    decode::{DecodeEvent, DecodeWorker},
    output::{FrameOutput, NativeOutputFormat, OutputDevice},
    preview::Preview,
    receiver::ReceiverMode,
};

pub const DEFAULT_LISTEN_PORT: u16 = 7_878;
const CONFIGURATION_TIMEOUT: Duration = Duration::from_secs(5);
const PIPELINE_COMMAND_CAPACITY: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecPreference {
    H264,
    Hevc,
    Auto,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PipelineStatus {
    pub connected: bool,
    pub listen_port: Option<u16>,
    pub usb: bool,
    pub usb_mode: Option<&'static str>,
    pub output_error: Option<String>,
    pub state: String,
    pub last_error: Option<String>,
    pub supported_profiles: Vec<StreamProfile>,
    pub active_profile: Option<StreamProfile>,
    pub output_format: Option<NativeOutputFormat>,
}

impl PipelineStatus {
    fn disconnected() -> Self {
        Self {
            connected: false,
            listen_port: None,
            usb: false,
            usb_mode: None,
            output_error: None,
            state: "disconnected".to_owned(),
            last_error: None,
            supported_profiles: Vec::new(),
            active_profile: None,
            output_format: None,
        }
    }

    fn listening() -> Self {
        Self {
            state: "listening".to_owned(),
            ..Self::disconnected()
        }
    }

    fn connected(
        supported_profiles: Vec<StreamProfile>,
        active_profile: StreamProfile,
        output_format: Option<NativeOutputFormat>,
    ) -> Self {
        Self {
            connected: true,
            state: "connected".to_owned(),
            supported_profiles,
            active_profile: Some(active_profile),
            output_format,
            ..Self::disconnected()
        }
    }

    fn error(message: String) -> Self {
        Self {
            state: "error".to_owned(),
            last_error: Some(message),
            ..Self::disconnected()
        }
    }
}

#[derive(Clone)]
pub struct PipelineManager {
    runtime: Arc<TokioMutex<PipelineRuntime>>,
    configure_lock: Arc<TokioMutex<()>>,
    adb_manager: AdbManager,
}

struct PipelineRuntime {
    status_tx: watch::Sender<PipelineStatus>,
    status_rx: watch::Receiver<PipelineStatus>,
    shutdown_tx: Option<watch::Sender<bool>>,
    worker: Option<JoinHandle<()>>,
    active_connection_sender: Arc<TokioMutex<Option<mpsc::Sender<Message>>>>,
    active_command_sender: Arc<TokioMutex<Option<mpsc::Sender<PipelineCommand>>>>,
    session: Option<Arc<Session>>,
}

struct PipelineCommand {
    width: u16,
    height: u16,
    fps: u8,
    preference: CodecPreference,
    reply: ConfigurationReply,
}

impl PipelineRuntime {
    // The worker never takes the runtime lock. Keep it until the listener
    // and tunnel have closed so a concurrent restart cannot lose its state.
    async fn stop(&mut self) -> Result<(), String> {
        if let Some(shutdown) = self.shutdown_tx.take() {
            let _ = shutdown.send(true);
        }
        let result = match self.worker.as_mut() {
            Some(worker) => worker
                .await
                .map_err(|error| format!("pipeline worker join failed: {error}")),
            None => Ok(()),
        };
        self.worker = None;
        self.session = None;
        *self.active_connection_sender.lock().await = None;
        *self.active_command_sender.lock().await = None;
        let _ = self.status_tx.send(PipelineStatus::disconnected());
        result
    }
}

struct Session {
    mode: ReceiverMode,
    preview: Preview,
    output_error: OnceLock<String>,
}

impl PipelineManager {
    pub fn new() -> Self {
        let (status_tx, status_rx) = watch::channel(PipelineStatus::disconnected());
        Self {
            runtime: Arc::new(TokioMutex::new(PipelineRuntime {
                status_tx,
                status_rx,
                shutdown_tx: None,
                worker: None,
                active_connection_sender: Arc::new(TokioMutex::new(None)),
                active_command_sender: Arc::new(TokioMutex::new(None)),
                session: None,
            })),
            configure_lock: Arc::new(TokioMutex::new(())),
            adb_manager: AdbManager::new(),
        }
    }

    pub async fn start(&self, port: u16) -> Result<(), String> {
        self.start_with_mode(ReceiverMode::parse("wifi", port)?)
            .await
    }

    pub(crate) async fn start_with_mode(&self, mode: ReceiverMode) -> Result<(), String> {
        let mut runtime = self.runtime.lock().await;
        runtime.stop().await?;
        let adb = self.adb_manager.clone();
        let adb_serial = if let ReceiverMode::Adb { port, serial } = &mode {
            // Only the explicit debugging fallback may run ADB. The phone
            // always uses its own fixed port, even with a custom host port.
            match adb
                .reverse(DEFAULT_LISTEN_PORT, *port, serial.as_deref())
                .await
            {
                Ok(serial) => Some(serial),
                Err(error) => {
                    let message = format!("failed to set up ADB USB reverse tunnel: {error}");
                    let _ = runtime
                        .status_tx
                        .send(PipelineStatus::error(message.clone()));
                    return Err(message);
                }
            }
        } else {
            None
        };
        let session = Arc::new(Session {
            mode,
            preview: Preview::default(),
            output_error: OnceLock::new(),
        });
        let status_tx = runtime.status_tx.clone();
        let active_connection_sender = runtime.active_connection_sender.clone();
        let active_command_sender = runtime.active_command_sender.clone();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        runtime.session = Some(session.clone());
        runtime.shutdown_tx = Some(shutdown_tx);
        runtime.worker = Some(tokio::spawn(async move {
            run_pipeline(
                &session,
                status_tx,
                shutdown_rx,
                active_connection_sender,
                active_command_sender,
            )
            .await;
            session.preview.clear();
            if let Some(serial) = adb_serial {
                if let Err(error) = adb.kill_reverse(DEFAULT_LISTEN_PORT, Some(&serial)).await {
                    log::warn!("failed to remove ADB reverse tunnel: {error}");
                }
            }
        }));
        Ok(())
    }

    pub async fn stop(&self) -> Result<(), String> {
        self.runtime.lock().await.stop().await
    }

    pub async fn wifi_port(&self) -> Result<u16, String> {
        let runtime = self.runtime.lock().await;
        match runtime.session.as_deref().map(|s| &s.mode) {
            Some(ReceiverMode::Wifi(port)) => Ok(*port),
            _ => Err("start the Wi-Fi receiver to pair by QR code".to_owned()),
        }
    }

    pub async fn preview_frame(&self) -> Result<Vec<u8>, String> {
        let Some(session) = self.runtime.lock().await.session.clone() else {
            return Ok(Vec::new());
        };
        let jpeg = session.preview.take_jpeg().await?;
        // Compression may finish after a disconnect or another pairing.
        let runtime = self.runtime.lock().await;
        if runtime
            .session
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(s, &session))
            && runtime.status_rx.borrow().connected
        {
            Ok(jpeg)
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn status(&self) -> PipelineStatus {
        let runtime = self.runtime.lock().await;
        let mut status = runtime.status_rx.borrow().clone();
        if let Some(session) = &runtime.session {
            status.usb_mode = session.mode.usb_mode();
            status.usb = status.usb_mode.is_some();
            if status.connected || status.state == "listening" {
                status.listen_port = session.mode.listen_addr().map(|addr| addr.port());
                status.output_error = session.output_error.get().cloned();
            }
        }
        status
    }

    pub async fn switch_camera(&self, front: bool) -> Result<(), String> {
        let sender = {
            let runtime = self.runtime.lock().await;
            runtime.active_connection_sender.clone()
        }
        .lock()
        .await
        .clone()
        .ok_or_else(|| "no active phone connection for camera switch".to_owned())?;
        send_control(&sender, CameraControl::SwitchCamera { front }).await
    }

    pub async fn configure_stream(
        &self,
        width: u16,
        height: u16,
        fps: u8,
        preference: CodecPreference,
    ) -> Result<StreamProfile, String> {
        let _serialized = self.configure_lock.lock().await;
        let command_sender = {
            let runtime = self.runtime.lock().await;
            runtime.active_command_sender.clone()
        }
        .lock()
        .await
        .clone()
        .ok_or_else(|| "no active phone connection for stream configuration".to_owned())?;
        let (reply, response) = oneshot::channel();
        command_sender
            .send(PipelineCommand {
                width,
                height,
                fps,
                preference,
                reply,
            })
            .await
            .map_err(|_| "stream configuration actor stopped".to_owned())?;
        response
            .await
            .map_err(|_| "stream configuration actor dropped its reply".to_owned())?
    }
}

impl Default for PipelineManager {
    fn default() -> Self {
        Self::new()
    }
}

async fn run_pipeline(
    session: &Session,
    status_tx: watch::Sender<PipelineStatus>,
    mut shutdown_rx: watch::Receiver<bool>,
    active_connection_sender: Arc<TokioMutex<Option<mpsc::Sender<Message>>>>,
    active_command_sender: Arc<TokioMutex<Option<mpsc::Sender<PipelineCommand>>>>,
) {
    *active_connection_sender.lock().await = None;
    *active_command_sender.lock().await = None;

    let output = OutputDevice::open()
        .map_err(|error| {
            let _ = session.output_error.set(error);
        })
        .ok();
    let local_profiles = qualified_output_profiles(&output);
    if local_profiles.is_empty() {
        let _ = status_tx.send(PipelineStatus::error(
            "The selected camera output supports no PhoneCam profiles.".to_owned(),
        ));
        return;
    }
    let local_handshake = Handshake {
        version: PROTOCOL_VERSION,
        device_name: crate::desktop_device_name(),
        supported_profiles: local_profiles.clone(),
        active_profile: None,
    };
    let _ = status_tx.send(PipelineStatus::listening());
    let mut connection = tokio::select! {
        _ = shutdown_rx.changed() => return,
        result = session.mode.pair(local_handshake) => match result {
            Ok(connection) => connection,
            Err(error) => {
                let _ = status_tx.send(PipelineStatus::error(error));
                return;
            }
        },
    };
    let (command_tx, command_rx) = mpsc::channel(PIPELINE_COMMAND_CAPACITY);
    *active_connection_sender.lock().await = Some(connection.sender().clone());
    *active_command_sender.lock().await = Some(command_tx);

    let result = stream_connection(
        &mut connection,
        output,
        local_profiles,
        command_rx,
        &status_tx,
        &session.preview,
        &mut shutdown_rx,
    )
    .await;
    match result {
        Ok(StreamExit::PeerDisconnected | StreamExit::ShutdownRequested) => {
            let _ = status_tx.send(PipelineStatus::disconnected());
        }
        Err(error) => {
            let _ = status_tx.send(PipelineStatus::error(error));
        }
    }
    *active_connection_sender.lock().await = None;
    *active_command_sender.lock().await = None;
}

fn qualified_output_profiles(output: &impl FrameOutput) -> Vec<StreamProfile> {
    let mut profiles = Vec::new();
    for codec in [VideoCodec::H264, VideoCodec::Hevc] {
        for (width, height) in SUPPORTED_DIMENSIONS {
            for fps in SUPPORTED_FRAME_RATES {
                let profile = StreamProfile {
                    codec,
                    width,
                    height,
                    fps,
                };
                if output.preflight(&profile).is_ok() {
                    profiles.push(profile);
                }
            }
        }
    }
    profiles
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamExit {
    PeerDisconnected,
    ShutdownRequested,
}

type ConfigurationReply = oneshot::Sender<Result<StreamProfile, String>>;

struct PendingConfiguration {
    request_id: u32,
    requested: StreamProfile,
    deadline: Instant,
    reply: Option<ConfigurationReply>,
    // Set when restoring the last committed profile after a failed change.
    restore_reason: Option<String>,
}

impl PendingConfiguration {
    fn requires_native_format(&self) -> bool {
        self.reply.is_none() && self.restore_reason.is_none()
    }

    async fn match_output(
        connection: &TransportConnection,
        counter: &mut u32,
        profiles: &[StreamProfile],
        active: StreamProfile,
    ) -> Result<Self, String> {
        let requested = profiles.iter().find(|p| p.codec == active.codec)
            .or_else(|| profiles.first())
            .ok_or("The phone cannot produce the format selected by the video app. Try 720p at 30 fps.")?;
        Self::send(connection, counter, *requested, None, None).await
    }

    async fn send(
        connection: &TransportConnection,
        counter: &mut u32,
        requested: StreamProfile,
        reply: Option<ConfigurationReply>,
        restore_reason: Option<String>,
    ) -> Result<Self, String> {
        let request_id = next_request_id(counter);
        send_control(
            connection.sender(),
            CameraControl::ConfigureStream {
                request_id,
                profile: requested,
            },
        )
        .await?;
        Ok(Self {
            request_id,
            requested,
            deadline: Instant::now() + CONFIGURATION_TIMEOUT,
            reply,
            restore_reason,
        })
    }
}

async fn send_control(
    sender: &mpsc::Sender<Message>,
    control: CameraControl,
) -> Result<(), String> {
    sender
        .send_timeout(Message::CameraControl(control), Duration::from_secs(1))
        .await
        .map_err(|error| format!("could not queue camera control: {error}"))
}

fn next_request_id(counter: &mut u32) -> u32 {
    *counter = counter.wrapping_add(1);
    if *counter == 0 {
        *counter = 1;
    }
    *counter
}

fn common_profiles(
    local: &[StreamProfile],
    peer: &[StreamProfile],
    required: Option<NativeOutputFormat>,
) -> Vec<StreamProfile> {
    local
        .iter()
        .copied()
        .filter(|profile| {
            peer.contains(profile) && required.is_none_or(|format| format.matches(*profile))
        })
        .collect()
}

fn resolve_profile(
    common: &[StreamProfile],
    width: u16,
    height: u16,
    fps: u8,
    preference: CodecPreference,
) -> Result<StreamProfile, String> {
    let codec_order: &[VideoCodec] = match preference {
        CodecPreference::H264 => &[VideoCodec::H264],
        CodecPreference::Hevc => &[VideoCodec::Hevc],
        CodecPreference::Auto => &[VideoCodec::Hevc, VideoCodec::H264],
    };
    codec_order
        .iter()
        .find_map(|codec| {
            common.iter().copied().find(|profile| {
                profile.codec == *codec
                    && profile.width == width
                    && profile.height == height
                    && profile.fps == fps
            })
        })
        .ok_or_else(|| format!("unsupported common stream profile {width}x{height}@{fps}"))
}

fn accepts_applied_profile(
    common: &[StreamProfile],
    requested: StreamProfile,
    applied: StreamProfile,
) -> bool {
    common.contains(&applied)
        && applied.width == requested.width
        && applied.height == requested.height
        && applied.fps == requested.fps
}

async fn commit_profile(
    output: &mut impl FrameOutput,
    decoder: &mut DecodeWorker,
    profile: StreamProfile,
) -> Result<(), String> {
    output.commit(&profile)?;
    decoder
        .reset(profile.codec)
        .await
        .map_err(|error| format!("decoder reset failed: {error:?}"))
}

async fn stream_connection(
    connection: &mut TransportConnection,
    mut output: impl FrameOutput,
    local_profiles: Vec<StreamProfile>,
    mut command_rx: mpsc::Receiver<PipelineCommand>,
    status_tx: &watch::Sender<PipelineStatus>,
    preview: &Preview,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<StreamExit, String> {
    let peer_handshake = connection.peer_handshake().clone();
    let mut peer_profiles = peer_handshake.supported_profiles;
    let mut required = output.required_format()?;
    let mut common = common_profiles(&local_profiles, &peer_profiles, required);
    let mut active = peer_handshake
        .active_profile
        .ok_or_else(|| "mobile handshake omitted its active stream profile".to_owned())?;
    let mut decoder = DecodeWorker::new()
        .map_err(|error| format!("decoder worker initialization failed: {error:?}"))?;
    let mut request_counter = 0u32;
    // DirectShow and CMIO may already have selected a different format
    // from the camera's default. Negotiate before writing the first frame.
    let mut pending = if common.contains(&active) {
        commit_profile(&mut output, &mut decoder, active).await?;
        let _ = status_tx.send(PipelineStatus::connected(
            common.clone(),
            active,
            output.output_format(),
        ));
        None
    } else {
        Some(
            PendingConfiguration::match_output(connection, &mut request_counter, &common, active)
                .await?,
        )
    };

    let mut state_rx = connection.subscribe_state();
    let mut ticker = interval(Duration::from_millis(100));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut keyframe_retry: Option<Instant> = None;

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                let _ = changed;
                return Ok(StreamExit::ShutdownRequested);
            }
            changed = state_rx.changed() => {
                if changed.is_err() || *state_rx.borrow() == ConnectionState::Disconnected {
                    return Ok(StreamExit::PeerDisconnected);
                }
            }
            _ = ticker.tick() => {
                if pending.is_none() {
                    let selected = output.required_format()?;
                    if selected != required {
                        required = selected;
                        common = common_profiles(&local_profiles, &peer_profiles, required);
                        if !common.contains(&active) {
                            pending = Some(PendingConfiguration::match_output(
                                connection, &mut request_counter, &common, active,
                            ).await?);
                        }
                    }
                }
                if keyframe_retry.is_some_and(|deadline| Instant::now() >= deadline) {
                    send_control(connection.sender(), CameraControl::RequestKeyframe).await?;
                    keyframe_retry = Some(Instant::now() + Duration::from_secs(1));
                }
                if pending.as_ref().is_some_and(|pending| Instant::now() >= pending.deadline) {
                    let expired = pending.take().expect("checked pending");
                    if expired.requires_native_format() {
                        return Err("Timed out matching the video app’s output format".into());
                    }
                    if let Some(error) = expired.restore_reason {
                        if let Some(reply) = expired.reply {
                            let _ = reply.send(Err(error.clone()));
                        }
                        return Err(format!("profile restore timed out after: {error}"));
                    }
                    // A delayed success may arrive after the caller timed out.
                    // Reassert the old profile with a fresh ID before continuing.
                    let error = "stream configuration timed out".to_owned();
                    if let Some(reply) = expired.reply {
                        let _ = reply.send(Err(error.clone()));
                    }
                    pending = Some(PendingConfiguration::send(
                        connection, &mut request_counter, active, None, Some(error),
                    ).await?);
                }
            }
            maybe_command = command_rx.recv(), if pending.is_none() => {
                let Some(command) = maybe_command else {
                    return Err("pipeline command channel closed".to_owned());
                };
                let requested = match resolve_profile(
                    &common,
                    command.width,
                    command.height,
                    command.fps,
                    command.preference,
                ) {
                    Ok(profile) => profile,
                    Err(error) => {
                        let _ = command.reply.send(Err(error));
                        continue;
                    }
                };
                if let Err(error) = output.preflight(&requested) {
                    let _ = command.reply.send(Err(error));
                    continue;
                }
                if requested == active {
                    let _ = command.reply.send(Ok(active));
                    continue;
                }
                pending = Some(PendingConfiguration::send(
                    connection, &mut request_counter, requested, Some(command.reply), None,
                ).await?);
            }
            maybe_event = decoder.recv() => {
                let Some(event) = maybe_event else {
                    return Err("decoder worker stopped".to_owned());
                };
                match event {
                    DecodeEvent::Frame(frame) => {
                        if pending.as_ref().is_none_or(|p| !p.requires_native_format() && p.restore_reason.is_none()) {
                            output.write_frame(&frame, frame.pts_us.saturating_mul(1_000))?;
                            preview.publish(frame);
                        }
                    }
                    DecodeEvent::RecoveryRequired => {
                        keyframe_retry.get_or_insert_with(Instant::now);
                    }
                    DecodeEvent::Error(error) => {
                        log::warn!("decoder error: {error}");
                    }
                }
            }
            maybe_message = connection.receiver().recv() => {
                let Some(message) = maybe_message else {
                    return Ok(StreamExit::PeerDisconnected);
                };
                match message {
                    Message::VideoFrame(frame) => {
                        if pending.as_ref().is_some_and(|p| p.requires_native_format() || p.restore_reason.is_some())
                            || frame.validate_against(active).is_err()
                            || (keyframe_retry.is_some() && !frame.is_keyframe) {
                            continue;
                        }
                        let is_keyframe = frame.is_keyframe;
                        if decoder.try_send(frame).is_err() {
                            // Losing a reference frame also invalidates delta frames.
                            keyframe_retry.get_or_insert_with(Instant::now);
                        } else if is_keyframe {
                            keyframe_retry = None;
                        }
                    }
                    Message::VideoCapabilitiesUpdate(update) => {
                        if update.validate(active).is_ok() {
                            peer_profiles = update.supported_profiles;
                            common = common_profiles(&local_profiles, &peer_profiles, required);
                            if !common.contains(&active) {
                                continue;
                            }
                            let _ = status_tx.send(PipelineStatus::connected(
                                common.clone(),
                                active,
                                output.output_format(),
                            ));
                        }
                    }
                    Message::StreamConfigurationResult(result) => {
                        // Request 0 denotes an independent phone-side change.
                        // Ignore stale replies without consuming a newer request.
                        if result.request_id != pending.as_ref().map_or(0, |p| p.request_id) {
                            continue;
                        }
                        let current = pending.take();
                        let native_change = current.as_ref().is_some_and(PendingConfiguration::requires_native_format);
                        let requested = current.as_ref().map(|p| p.requested);
                        let (reply, restore_reason) = current
                            .map(|p| (p.reply, p.restore_reason))
                            .unwrap_or_default();
                        let StreamConfigurationOutcome::Applied(applied) = result.result else {
                            let error = format!("phone rejected stream configuration: {:?}", result.result);
                            if native_change {
                                return Err(error);
                            }
                            if let Some(reply) = reply {
                                let _ = reply.send(Err(error.clone()));
                            }
                            if let Some(reason) = restore_reason {
                                return Err(format!("profile restore failed after {reason}: {error}"));
                            }
                            continue;
                        };

                        let valid = if restore_reason.is_some() {
                            applied == active
                        } else {
                            accepts_applied_profile(&common, requested.unwrap_or(applied), applied)
                        };
                        let commit = if valid {
                            commit_profile(&mut output, &mut decoder, applied).await
                        } else {
                            Err(format!("unexpected profile applied by phone: {applied:?}"))
                        };
                        if let Err(error) = commit {
                            if native_change {
                                return Err(error);
                            }
                            if let Some(reason) = restore_reason {
                                if let Some(reply) = reply {
                                    let _ = reply.send(Err(error.clone()));
                                }
                                return Err(format!("profile restore failed after {reason}: {error}"));
                            }
                            pending = Some(PendingConfiguration::send(
                                connection, &mut request_counter, active, reply, Some(error),
                            ).await?);
                            continue;
                        }
                        preview.clear();
                        active = applied;
                        keyframe_retry = None;
                        let _ = status_tx.send(PipelineStatus::connected(
                            common.clone(), active, output.output_format(),
                        ));
                        if let Some(reply) = reply {
                            let _ = reply.send(restore_reason.map_or(Ok(active), Err));
                        }
                    }
                    Message::Disconnect(_) => return Ok(StreamExit::PeerDisconnected),
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::decode::Nv12Frame;
    use phonecam_protocol::StreamConfigurationResult;
    use phonecam_transport::{PhoneCamClient, PhoneCamServer};

    #[tokio::test]
    async fn qr_uses_current_wifi_port_and_clears_it_on_stop() {
        let manager = PipelineManager::new();
        assert!(manager.wifi_port().await.is_err());
        manager.start(9412).await.unwrap();
        assert_eq!(manager.wifi_port().await, Ok(9412));
        manager.stop().await.unwrap();
        assert!(manager.wifi_port().await.is_err());
    }

    fn handshake(active_profile: Option<StreamProfile>) -> Handshake {
        Handshake {
            version: PROTOCOL_VERSION,
            device_name: "Loopback".to_owned(),
            supported_profiles: vec![
                StreamProfile::H264_720P30,
                StreamProfile {
                    width: 1920,
                    height: 1080,
                    ..StreamProfile::H264_720P30
                },
            ],
            active_profile,
        }
    }

    #[derive(Default)]
    struct TestOutput(Option<NativeOutputFormat>);

    impl FrameOutput for TestOutput {
        fn required_format(&mut self) -> Result<Option<NativeOutputFormat>, String> {
            Ok(self.0)
        }

        fn preflight(&self, _: &StreamProfile) -> Result<(), String> {
            Ok(())
        }
        fn commit(&mut self, profile: &StreamProfile) -> Result<(), String> {
            if self
                .0
                .map_or(*profile == StreamProfile::H264_720P30, |format| {
                    format.matches(*profile)
                })
            {
                Ok(())
            } else {
                Err("output busy".into())
            }
        }
        fn output_format(&self) -> Option<NativeOutputFormat> {
            None
        }
        fn write_frame(&mut self, _: &Nv12Frame, _: u64) -> Result<(), String> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn matches_the_video_app_format_before_reporting_connected() {
        let handshake = handshake(None);
        let expected = handshake.supported_profiles[1];
        let server = PhoneCamServer::bind("127.0.0.1:0", handshake.clone())
            .await
            .unwrap();
        let addr = server.local_addr().unwrap();
        let (desktop, phone) = tokio::join!(
            server.accept(),
            PhoneCamClient::connect(
                addr,
                Handshake {
                    active_profile: Some(StreamProfile::H264_720P30),
                    ..handshake.clone()
                }
            )
        );
        let mut desktop = desktop.unwrap();
        let mut phone = phone.unwrap();
        let output = TestOutput(Some(NativeOutputFormat {
            width: expected.width,
            height: expected.height,
            fps: expected.fps,
            pixel_format: crate::output::NativePixelFormat::Nv12,
        }));
        let (stop, mut shutdown) = watch::channel(false);
        let (_commands, command_rx) = mpsc::channel(1);
        let (status_tx, mut status) = watch::channel(PipelineStatus::listening());
        let receiver = tokio::spawn(async move {
            stream_connection(
                &mut desktop,
                output,
                handshake.supported_profiles,
                command_rx,
                &status_tx,
                &Preview::default(),
                &mut shutdown,
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(3), async {
            let Some(Message::CameraControl(CameraControl::ConfigureStream {
                request_id,
                profile,
            })) = phone.receiver().recv().await
            else {
                panic!("expected a profile change")
            };
            assert_eq!(profile, expected);
            assert!(!status.borrow().connected);
            phone
                .sender()
                .send(Message::StreamConfigurationResult(
                    StreamConfigurationResult {
                        request_id,
                        result: StreamConfigurationOutcome::Applied(profile),
                    },
                ))
                .await
                .unwrap();
            status.changed().await.unwrap();
            assert_eq!(status.borrow().active_profile, Some(expected));
            assert_eq!(status.borrow().supported_profiles, vec![expected]);
            stop.send(true).unwrap();
            assert_eq!(receiver.await.unwrap(), Ok(StreamExit::ShutdownRequested));
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn failed_commit_restores_camera_before_reply_and_ignores_stale_success() {
        let original = StreamProfile::H264_720P30;
        let server = PhoneCamServer::bind("127.0.0.1:0", handshake(None))
            .await
            .unwrap();
        let addr = server.local_addr().unwrap();
        let (desktop, phone) = tokio::join!(
            server.accept(),
            PhoneCamClient::connect(addr, handshake(Some(original)))
        );
        let mut desktop = desktop.unwrap();
        let mut phone = phone.unwrap();
        let (stop, mut shutdown) = watch::channel(false);
        let (commands, command_rx) = mpsc::channel(1);
        let (status_tx, status) = watch::channel(PipelineStatus::listening());
        let receiver = tokio::spawn(async move {
            stream_connection(
                &mut desktop,
                TestOutput::default(),
                handshake(None).supported_profiles,
                command_rx,
                &status_tx,
                &Preview::default(),
                &mut shutdown,
            )
            .await
        });
        let (reply, mut result) = oneshot::channel();
        commands
            .send(PipelineCommand {
                width: 1920,
                height: 1080,
                fps: 30,
                preference: CodecPreference::H264,
                reply,
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            let mut previous = None;
            for expected in [1920, 1280] {
                let Some(Message::CameraControl(CameraControl::ConfigureStream {
                    request_id,
                    profile,
                })) = phone.receiver().recv().await
                else {
                    panic!("expected a profile change")
                };
                assert_eq!(profile.width, expected);
                assert!(matches!(
                    result.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ));
                if let Some(stale) = previous {
                    phone.sender().send(stale).await.unwrap();
                }
                let applied = Message::StreamConfigurationResult(StreamConfigurationResult {
                    request_id,
                    result: StreamConfigurationOutcome::Applied(profile),
                });
                phone.sender().send(applied.clone()).await.unwrap();
                previous = Some(applied);
            }
            assert_eq!(result.await.unwrap(), Err("output busy".into()));
            assert_eq!(status.borrow().active_profile, Some(original));
            stop.send(true).unwrap();
            assert_eq!(receiver.await.unwrap(), Ok(StreamExit::ShutdownRequested));
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn preview_without_driver_delivers_a_real_decoded_frame() {
        use openh264::{encoder::Encoder, formats::YUVBuffer};
        let server = PhoneCamServer::bind("127.0.0.1:0", handshake(None))
            .await
            .unwrap();
        let (desktop, phone) = tokio::join!(
            server.accept(),
            PhoneCamClient::connect(
                server.local_addr().unwrap(),
                handshake(Some(StreamProfile::H264_720P30))
            )
        );
        let mut desktop = desktop.unwrap();
        let phone = phone.unwrap();
        let preview = Arc::new(Preview::default());
        let sink = preview.clone();
        let (stop, mut shutdown) = watch::channel(false);
        let (_commands, command_rx) = mpsc::channel(1);
        let (status_tx, status) = watch::channel(PipelineStatus::listening());
        let receiver = tokio::spawn(async move {
            stream_connection(
                &mut desktop,
                None::<OutputDevice>,
                handshake(None).supported_profiles,
                command_rx,
                &status_tx,
                &sink,
                &mut shutdown,
            )
            .await
        });
        let data = Encoder::new()
            .unwrap()
            .encode(&YUVBuffer::new(1280, 720))
            .unwrap()
            .to_vec();
        phone
            .sender()
            .send(Message::VideoFrame(phonecam_protocol::VideoFrame {
                codec: VideoCodec::H264,
                width: 1280,
                height: 720,
                pts_us: 1,
                is_keyframe: true,
                data: data.into(),
            }))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let jpeg = preview.take_jpeg().await.unwrap();
                if !jpeg.is_empty() {
                    assert!(jpeg.starts_with(&[0xff, 0xd8]));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(status.borrow().connected);
        assert_eq!(status.borrow().output_format, None);
        stop.send(true).unwrap();
        assert_eq!(receiver.await.unwrap(), Ok(StreamExit::ShutdownRequested));
    }

    #[tokio::test]
    #[ignore = "requires a phone and an explicit PHONECAM_TEST_RECEIVER selection"]
    async fn phone_to_desktop_preview() {
        let target = std::env::var("PHONECAM_TEST_RECEIVER").expect("choose usb, ios, adb or wifi");
        let mode = ReceiverMode::parse(&target, DEFAULT_LISTEN_PORT).unwrap();
        let manager = PipelineManager::new();
        manager.start_with_mode(mode).await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let status = manager.status().await;
                if let Some(error) = status.last_error {
                    return Err(error);
                }
                if status.connected {
                    let bytes = manager.preview_frame().await?;
                    if bytes.starts_with(&[0xff, 0xd8]) && bytes.ends_with(&[0xff, 0xd9]) {
                        return Ok((status.active_profile, bytes.len()));
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        manager.stop().await.unwrap();
        assert!(manager.preview_frame().await.unwrap().is_empty());
        let (profile, size) = result.expect("pairing timed out").unwrap();
        eprintln!("Decoded {profile:?} into a {size}-byte preview");
        assert!(profile.is_some());
    }

    #[test]
    fn default_status_and_port_are_stable() {
        let status = PipelineStatus::disconnected();
        assert!(!status.connected);
        assert_eq!(status.state, "disconnected");
        assert!(status.supported_profiles.is_empty());
        assert_eq!(DEFAULT_LISTEN_PORT, 7_878);
    }

    #[test]
    fn auto_prefers_hevc_and_falls_back_to_h264() {
        let h264 = StreamProfile::H264_720P30;
        let hevc = StreamProfile {
            codec: VideoCodec::Hevc,
            ..h264
        };
        assert_eq!(
            resolve_profile(&[h264, hevc], 1280, 720, 30, CodecPreference::Auto),
            Ok(hevc)
        );
        assert_eq!(
            resolve_profile(&[h264], 1280, 720, 30, CodecPreference::Auto),
            Ok(h264)
        );
    }

    #[test]
    fn applied_result_accepts_exact_tuple_and_codec_fallback_only_when_common() {
        let requested = StreamProfile {
            codec: VideoCodec::Hevc,
            width: 3840,
            height: 2160,
            fps: 60,
        };
        let fallback = StreamProfile {
            codec: VideoCodec::H264,
            ..requested
        };
        assert!(accepts_applied_profile(
            &[requested, fallback],
            requested,
            requested
        ));
        assert!(accepts_applied_profile(
            &[requested, fallback],
            requested,
            fallback
        ));
        assert!(!accepts_applied_profile(&[requested], requested, fallback));
        assert!(!accepts_applied_profile(
            &[requested, fallback],
            requested,
            StreamProfile {
                fps: 30,
                ..fallback
            }
        ));
    }

    #[test]
    fn request_ids_wrap_without_zero() {
        let mut counter = u32::MAX;
        assert_eq!(next_request_id(&mut counter), 1);
    }
}
