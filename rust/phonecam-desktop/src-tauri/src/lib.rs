use std::net::IpAddr;

use local_ip_address::list_afinet_netifas;
use phonecam_discovery::format_qr_code_uri;
use phonecam_protocol::{StreamProfile, SUPPORTED_DIMENSIONS, SUPPORTED_FRAME_RATES};
use qrcode::{render::svg, QrCode};
use tauri::{Manager, State};

pub mod adb;
pub mod convert;
pub mod decode;
mod output;
pub mod pipeline;
mod preview;
mod receiver;
mod usb_android;
mod usb_ios;

#[cfg(target_os = "macos")]
pub mod driver_macos;

#[cfg(target_os = "windows")]
pub mod driver_windows;

pub struct AppState {
    pub pipeline: pipeline::PipelineManager,
}

const DEFAULT_QR_DEVICE_NAME: &str = "PhoneCam Desktop";

fn desktop_device_name() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .map(|value| value.trim().to_string())
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_QR_DEVICE_NAME.to_string())
}

fn pairing_addresses(ips: impl Iterator<Item = IpAddr>, primary: Option<IpAddr>) -> Vec<IpAddr> {
    // The receiver binds IPv4. Prefer the default route over a container
    // bridge or a VPN selected by lexical address order.
    let mut addresses: Vec<_> = ips
        .filter(|ip| {
            ip.is_ipv4() && !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast()
        })
        .collect();
    addresses.sort_unstable_by_key(|ip| (Some(*ip) != primary, *ip));
    addresses.dedup();
    addresses
}

fn qr_connection_uris(port: u16) -> Result<Vec<String>, String> {
    let device_name = desktop_device_name();
    let interfaces = list_afinet_netifas()
        .map_err(|err| format!("failed to list local network interfaces: {err}"))?;
    let ips = pairing_addresses(
        interfaces.into_iter().map(|(_, ip)| ip),
        local_ip_address::local_ip().ok(),
    );
    if ips.is_empty() {
        return Err("no local IPv4 network interface detected".to_owned());
    }
    Ok(ips
        .into_iter()
        .map(|ip| format_qr_code_uri(ip, port, &device_name))
        .collect())
}

#[tauri::command]
async fn connect(state: State<'_, AppState>, ip: String, port: u16) -> Result<(), String> {
    state
        .pipeline
        .start_with_mode(receiver::ReceiverMode::parse(&ip, port)?)
        .await
}

#[tauri::command]
async fn get_preview_frame(state: State<'_, AppState>) -> Result<tauri::ipc::Response, String> {
    state
        .pipeline
        .preview_frame()
        .await
        .map(tauri::ipc::Response::new)
}

#[tauri::command]
async fn disconnect(state: State<'_, AppState>) -> Result<(), String> {
    state.pipeline.stop().await
}

#[tauri::command]
async fn switch_camera(state: State<'_, AppState>, front: bool) -> Result<(), String> {
    state
        .pipeline
        .switch_camera(front)
        .await
        .map_err(|err| format!("failed to send camera switch command: {err}"))
}

#[tauri::command]
async fn configure_stream(
    state: State<'_, AppState>,
    width: u16,
    height: u16,
    fps: u8,
    codec: String,
) -> Result<StreamProfile, String> {
    validate_stream_configuration(width, height, fps)?;
    let preference = match codec.as_str() {
        "h264" => pipeline::CodecPreference::H264,
        "hevc" => pipeline::CodecPreference::Hevc,
        "auto" => pipeline::CodecPreference::Auto,
        _ => return Err(format!("unsupported codec preference {codec}")),
    };
    state
        .pipeline
        .configure_stream(width, height, fps, preference)
        .await
        .map_err(|err| format!("failed to configure phone stream: {err}"))
}

fn validate_stream_configuration(width: u16, height: u16, fps: u8) -> Result<(), String> {
    if !SUPPORTED_DIMENSIONS.contains(&(width, height)) {
        return Err(format!("unsupported resolution {width}x{height}"));
    }
    if !SUPPORTED_FRAME_RATES.contains(&fps) {
        return Err(format!("unsupported frame rate {fps}"));
    }
    Ok(())
}

#[tauri::command]
async fn get_status(state: State<'_, AppState>) -> Result<pipeline::PipelineStatus, String> {
    Ok(state.pipeline.status().await)
}

#[tauri::command]
async fn generate_qr_code(state: State<'_, AppState>) -> Result<String, String> {
    let uris = get_qr_connection_uris(state).await?;
    let primary_uri = uris
        .first()
        .ok_or_else(|| "no QR connection URI available".to_string())?;

    let qr_code = QrCode::new(primary_uri.as_bytes())
        .map_err(|err| format!("failed to generate QR code: {err}"))?;

    Ok(qr_code
        .render::<svg::Color>()
        .min_dimensions(240, 240)
        .build())
}

#[tauri::command]
async fn get_qr_connection_uris(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    qr_connection_uris(state.pipeline.wifi_port().await?)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let pipeline = pipeline::PipelineManager::new();

    tauri::Builder::default()
        .setup(move |app| {
            tauri::async_runtime::block_on(pipeline.start(pipeline::DEFAULT_LISTEN_PORT))
                .map_err(std::io::Error::other)?;
            app.manage(AppState {
                pipeline: pipeline.clone(),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            connect,
            disconnect,
            switch_camera,
            configure_stream,
            get_status,
            get_preview_frame,
            generate_qr_code,
            get_qr_connection_uris
        ])
        .build(tauri::generate_context!())
        .expect("error building PhoneCam")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                let state = app.state::<AppState>();
                if let Err(error) = tauri::async_runtime::block_on(state.pipeline.stop()) {
                    log::warn!("failed to stop receiver on exit: {error}");
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_only_offers_reachable_address_families_and_prefers_default_route() {
        let primary = "192.0.2.7".parse().unwrap();
        let ips = [
            "127.0.0.1",
            "0.0.0.0",
            "::1",
            "2001:db8::1",
            "172.17.0.1",
            "192.0.2.7",
            "172.17.0.1",
        ];
        assert_eq!(
            pairing_addresses(ips.iter().map(|ip| ip.parse().unwrap()), Some(primary)),
            vec![primary, "172.17.0.1".parse().unwrap()]
        );
    }

    #[test]
    fn stream_configuration_only_accepts_supported_presets() {
        assert!(validate_stream_configuration(640, 480, 15).is_ok());
        assert!(validate_stream_configuration(1280, 720, 30).is_ok());
        assert!(validate_stream_configuration(1920, 1080, 60).is_ok());
        assert!(validate_stream_configuration(800, 600, 30).is_err());
        assert!(validate_stream_configuration(1280, 720, 24).is_err());
    }
}
