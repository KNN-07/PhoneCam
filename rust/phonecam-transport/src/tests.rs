use std::time::{Duration, Instant};

use phonecam_protocol::{
    framing::encode_frame, Disconnect, Handshake, Message, StatusUpdate, StreamProfile, VideoCodec,
    VideoFrame, PROTOCOL_VERSION,
};
use tokio::io::AsyncWriteExt;

use crate::{ConnectionState, PhoneCamClient, PhoneCamServer, TransportConnection, TransportError};

fn h264_1080p30() -> StreamProfile {
    StreamProfile {
        codec: VideoCodec::H264,
        width: 1920,
        height: 1080,
        fps: 30,
    }
}

fn handshake(name: &str, active_profile: Option<StreamProfile>) -> Handshake {
    Handshake {
        version: PROTOCOL_VERSION,
        device_name: name.to_owned(),
        supported_profiles: vec![StreamProfile::H264_720P30, h264_1080p30()],
        active_profile,
    }
}

fn make_frame(size: usize, pts_us: u64, is_keyframe: bool) -> Message {
    Message::VideoFrame(VideoFrame {
        data: vec![0xAB; size].into(),
        pts_us,
        codec: VideoCodec::H264,
        width: 1920,
        height: 1080,
        is_keyframe,
    })
}

async fn connected_pair() -> (TransportConnection, TransportConnection) {
    let server = PhoneCamServer::bind("127.0.0.1:0", handshake("desktop", None))
        .await
        .unwrap();
    let (client, server) = tokio::join!(
        PhoneCamClient::connect(
            server.local_addr().unwrap(),
            handshake("phone", Some(h264_1080p30()))
        ),
        server.accept(),
    );
    (client.unwrap(), server.unwrap())
}

#[tokio::test]
async fn resolved_addresses_fall_back_on_bind_and_connect() {
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind_targets = [
        occupied.local_addr().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
    ];
    let server = PhoneCamServer::bind(&bind_targets[..], handshake("desktop", None))
        .await
        .unwrap();
    let targets = ["127.0.0.1:0".parse().unwrap(), server.local_addr().unwrap()];
    let (client, server) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::try_join!(
            PhoneCamClient::connect(&targets[..], handshake("phone", Some(h264_1080p30()))),
            server.accept(),
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(client.peer_handshake().device_name, "desktop");
    assert_eq!(server.peer_handshake().device_name, "phone");
}

#[tokio::test]
async fn dropping_owner_drains_queued_messages_and_closes_retained_senders() {
    let (client, mut server) = connected_pair().await;
    let sender = client.sender().clone();
    let queued = make_frame(12, 42, false);
    sender.try_send(queued.clone()).unwrap();
    drop(client);
    tokio::time::timeout(Duration::from_secs(2), async {
        sender.closed().await;
        assert_eq!(server.receiver().recv().await, Some(queued));
        assert_eq!(server.receiver().recv().await, None);
    })
    .await
    .expect("cloned sender must not keep a dropped connection alive");
}

#[tokio::test]
async fn disconnect_is_delivered_once_and_ends_both_sides() {
    let (client, mut server) = connected_pair().await;
    let goodbye = Message::Disconnect(Disconnect {
        reason: Some("finished".to_owned()),
    });
    client.sender().try_send(goodbye.clone()).unwrap();
    client.sender().try_send(make_frame(12, 42, false)).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        assert_eq!(server.receiver().recv().await, Some(goodbye));
        assert_eq!(server.receiver().recv().await, None);
        client.sender().closed().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn idle_connections_exchange_keepalives_without_delivering_them() {
    let (mut client, mut server) = connected_pair().await;
    tokio::time::sleep(Duration::from_millis(5500)).await;
    for connection in [&mut client, &mut server] {
        assert_eq!(connection.current_state(), ConnectionState::Streaming);
        assert!(connection.receiver().is_empty());
    }
}

#[tokio::test]
async fn stalled_application_cannot_suspend_keepalive_forever() {
    let (client, mut server) = connected_pair().await;
    for _ in 0..=server.receiver().max_capacity() {
        client
            .sender()
            .send(make_frame(1, 42, false))
            .await
            .unwrap();
    }
    wait_for_state(
        &server,
        ConnectionState::Disconnected,
        Duration::from_secs(7),
    )
    .await;
}

async fn wait_for_state(
    connection: &TransportConnection,
    expected: ConnectionState,
    timeout: Duration,
) {
    let deadline = Instant::now() + timeout;
    loop {
        if connection.current_state() == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected:?}; current={:?}",
            connection.current_state()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn caller_supplied_handshakes_are_exchanged_and_not_polled() {
    let server_handshake = handshake("desktop", None);
    let client_handshake = handshake("phone", Some(h264_1080p30()));
    let server = PhoneCamServer::bind("127.0.0.1:0", server_handshake.clone())
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let server_task = tokio::spawn(async move { server.accept().await.unwrap() });

    let client = PhoneCamClient::connect(addr, client_handshake.clone())
        .await
        .unwrap();
    let mut server = server_task.await.unwrap();
    assert_eq!(client.peer_handshake(), &server_handshake);
    assert_eq!(server.peer_handshake(), &client_handshake);
    assert_eq!(client.current_state(), ConnectionState::Streaming);
    assert_eq!(server.current_state(), ConnectionState::Streaming);

    client
        .sender()
        .send(Message::StatusUpdate(StatusUpdate {
            status: "application-message".to_owned(),
        }))
        .await
        .unwrap();
    let received = tokio::time::timeout(Duration::from_secs(1), server.receiver().recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        received,
        Message::StatusUpdate(StatusUpdate { status }) if status == "application-message"
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn protocol_version_mismatch_is_rejected() {
    let server = PhoneCamServer::bind("127.0.0.1:0", handshake("desktop", None))
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let accept = tokio::spawn(async move { server.accept().await });
    let mut raw_peer = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut invalid = handshake("old-phone", Some(StreamProfile::H264_720P30));
    invalid.version = 1;
    raw_peer
        .write_all(&encode_frame(&Message::Handshake(invalid)).unwrap())
        .await
        .unwrap();

    let error = accept.await.unwrap().unwrap_err();
    assert!(matches!(error, TransportError::InvalidHandshake(_)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn active_profile_outside_common_set_is_rejected() {
    let server_handshake = Handshake {
        version: PROTOCOL_VERSION,
        device_name: "desktop".to_owned(),
        supported_profiles: vec![StreamProfile::H264_720P30],
        active_profile: None,
    };
    let client_handshake = Handshake {
        version: PROTOCOL_VERSION,
        device_name: "phone".to_owned(),
        supported_profiles: vec![h264_1080p30()],
        active_profile: Some(h264_1080p30()),
    };
    let server = PhoneCamServer::bind("127.0.0.1:0", server_handshake)
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let accept = tokio::spawn(async move { server.accept().await });

    let client_error = PhoneCamClient::connect(addr, client_handshake)
        .await
        .unwrap_err();
    let server_error = accept.await.unwrap().unwrap_err();
    assert!(matches!(
        client_error,
        TransportError::ActiveProfileNotCommon(_)
    ));
    assert!(matches!(
        server_error,
        TransportError::ActiveProfileNotCommon(_)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn throughput_1080p30() {
    let server = PhoneCamServer::bind("127.0.0.1:0", handshake("desktop", None))
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let server_task = tokio::spawn(async move { server.accept().await.unwrap() });
    let client = PhoneCamClient::connect(addr, handshake("phone", Some(h264_1080p30())))
        .await
        .unwrap();
    let mut server = server_task.await.unwrap();

    let frame_count = 30u64;
    let frame_size = 150 * 1024usize;
    let expected_bytes = frame_count as usize * frame_size;
    let start = Instant::now();
    for index in 0..frame_count {
        client
            .sender()
            .send(make_frame(frame_size, index * 33_333, index == 0))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(33)).await;
    }

    let mut total_bytes = 0usize;
    while total_bytes < expected_bytes {
        let message = tokio::time::timeout(Duration::from_secs(2), server.receiver().recv())
            .await
            .unwrap()
            .unwrap();
        if let Message::VideoFrame(frame) = message {
            total_bytes += frame.data.len();
        }
    }
    assert_eq!(total_bytes, expected_bytes);
    let mbps = ((total_bytes as f64) * 8.0) / start.elapsed().as_secs_f64() / 1_000_000.0;
    assert!(mbps >= 5.0, "throughput too low: {mbps:.2} Mbps");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn established_connection_still_enforces_keepalive_timeout() {
    let server = PhoneCamServer::bind("127.0.0.1:0", handshake("desktop", None))
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let accept = tokio::spawn(async move { server.accept().await.unwrap() });
    let mut raw_peer = tokio::net::TcpStream::connect(addr).await.unwrap();
    raw_peer
        .write_all(
            &encode_frame(&Message::Handshake(handshake(
                "phone",
                Some(StreamProfile::H264_720P30),
            )))
            .unwrap(),
        )
        .await
        .unwrap();
    let connection = accept.await.unwrap();
    wait_for_state(
        &connection,
        ConnectionState::Disconnected,
        Duration::from_secs(7),
    )
    .await;
}

#[cfg_attr(
    tarpaulin,
    ignore = "wall-clock latency is invalid under coverage instrumentation"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn latency() {
    let server = PhoneCamServer::bind("127.0.0.1:0", handshake("desktop", None))
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let mut connection = server.accept().await.unwrap();
        while let Some(message) = connection.receiver().recv().await {
            if let Message::StatusUpdate(update) = message {
                if update.status.starts_with("latency:") {
                    connection
                        .sender()
                        .send(Message::StatusUpdate(update))
                        .await
                        .unwrap();
                    return;
                }
            }
        }
    });
    let mut client =
        PhoneCamClient::connect(addr, handshake("phone", Some(StreamProfile::H264_720P30)))
            .await
            .unwrap();
    let token = format!("latency:{}", std::process::id());
    let send_at = Instant::now();
    client
        .sender()
        .send(Message::StatusUpdate(StatusUpdate {
            status: token.clone(),
        }))
        .await
        .unwrap();
    loop {
        let message = tokio::time::timeout(Duration::from_secs(2), client.receiver().recv())
            .await
            .unwrap()
            .unwrap();
        if matches!(message, Message::StatusUpdate(StatusUpdate { status }) if status == token) {
            break;
        }
    }
    assert!(
        send_at.elapsed() < Duration::from_millis(10),
        "round-trip latency exceeded 10 ms"
    );
    server_task.await.unwrap();
}

#[tokio::test]
async fn fragmented_usb_stream_supports_video_controls_and_unplug() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let (desktop, phone) = tokio::io::duplex(7);
        let (mut desktop, mut phone) = tokio::try_join!(
            TransportConnection::from_stream(desktop, handshake("desktop", None)),
            TransportConnection::from_stream(phone, handshake("phone", Some(h264_1080p30()))),
        )
        .unwrap();
        let control = Message::CameraControl(phonecam_protocol::CameraControl::RequestKeyframe);
        let frame = make_frame(32769, 1234, true);
        phone.sender().send(frame.clone()).await.unwrap();
        desktop.sender().send(control.clone()).await.unwrap();
        assert_eq!(phone.receiver().recv().await, Some(control));
        assert_eq!(desktop.receiver().recv().await, Some(frame));
        drop(phone);
        assert_eq!(desktop.receiver().recv().await, None);
        assert_eq!(desktop.current_state(), ConnectionState::Disconnected);
    })
    .await
    .expect("small bidirectional buffers must not deadlock during pairing");
}
