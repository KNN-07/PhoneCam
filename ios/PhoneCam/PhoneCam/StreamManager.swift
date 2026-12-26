import AVFoundation
import VideoToolbox
import Foundation
import Combine

enum VideoCodec: String, Codable, CaseIterable {
    case h264
    case hevc

    var nativeID: UInt8 { self == .h264 ? 0 : 1 }
    var cmCodecType: CMVideoCodecType {
        self == .h264 ? kCMVideoCodecType_H264 : kCMVideoCodecType_HEVC
    }
    var profileLevel: CFString {
        self == .h264 ? kVTProfileLevel_H264_Baseline_AutoLevel : kVTProfileLevel_HEVC_Main_AutoLevel
    }
}

struct StreamProfile: Codable, Equatable, Hashable {
    let codec: VideoCodec
    let width: UInt16
    let height: UInt16
    let fps: UInt8
}

func streamConfigurationCandidates(
    requested: StreamProfile,
    available: [StreamProfile]
) -> [StreamProfile] {
    guard available.contains(requested) else { return [] }
    var candidates = [requested]
    if requested.codec == .hevc {
        let fallback = StreamProfile(
            codec: .h264,
            width: requested.width,
            height: requested.height,
            fps: requested.fps
        )
        if available.contains(fallback) {
            candidates.append(fallback)
        }
    }
    return candidates
}

private extension CaptureProfile {
    func streamProfile(codec: VideoCodec) -> StreamProfile {
        let size = resolution.dimensionsU16
        return StreamProfile(codec: codec, width: size.width, height: size.height, fps: UInt8(fps))
    }
}

private struct VideoConfig: Encodable {
    let active_profile: StreamProfile
    let supported_profiles: [StreamProfile]
}

final class StreamManager: ObservableObject {
    struct DesktopEndpoint: Identifiable, Equatable {
        let name: String
        let host: String
        let port: UInt16

        var id: String { "\(host):\(port)" }
    }

    @Published private(set) var statusText = "Idle"
    @Published private(set) var isConnected = false
    @Published private(set) var isConnecting = false
    @Published private(set) var isWaitingForUSB = false
    @Published var selectedResolution: CaptureResolution = .p720
    @Published var selectedFps: Int32 = 30
    @Published var selectedCodec: VideoCodec = .h264
    @Published private(set) var isFrontCamera = false
    @Published private(set) var discoveredDesktops: [DesktopEndpoint] = []
    @Published private(set) var isDiscovering = false

    private let cameraController: CameraController
    private var encoder: VideoEncoder?
    private var connectionStatusTimer: Timer?
    private var cameraControlTimer: Timer?
    private var isStreaming = false
    private var cameraSwitchInProgress = false
    private enum Destination: Equatable {
        case wifi(String, UInt16)
        case usb

        var name: String {
            switch self {
            case .wifi(let host, let port): return "\(host):\(port)"
            case .usb: return "USB"
            }
        }
    }
    private var destination: Destination?

    private var activeProfile = StreamProfile(
        codec: .h264,
        width: 1280,
        height: 720,
        fps: 30
    )
    private var availableProfiles: [StreamProfile] = []

    private struct QrConnectionInfo {
        let host: String
        let port: UInt16
        let name: String
    }

    init(cameraController: CameraController) {
        self.cameraController = cameraController
    }

    private static let probeQueue = DispatchQueue(label: "com.phonecam.ios.probes", qos: .userInitiated)
    private static let transportQueue = DispatchQueue(label: "com.phonecam.ios.transport")
    private var isStarting = false
    private var generation: UInt64 = 0
    private var capabilitiesDirty = false
    private var cameraProfiles: [AVCaptureDevice.Position: [StreamProfile]] = [:]

    deinit {
        connectionStatusTimer?.invalidate()
        cameraControlTimer?.invalidate()
        encoder?.stop()
        if isStreaming || isStarting {
            cameraController.onSampleBuffer = nil
            cameraController.stopSession()
            Self.transportQueue.async { phonecam_transport_shutdown() }
        }
    }

    func startStreaming(host: String = "", port: UInt16 = 7878) {
        guard !isStarting, !isStreaming else { return }
        guard let startupProfile = selectedProfile else {
            statusText = "Unsupported frame rate"
            return
        }
        destination = host.isEmpty ? nil : .wifi(host, port)
        isStarting = true
        generation &+= 1
        let request = generation
        statusText = "Requesting camera permission…"
        cameraController.requestAccessAndConfigure(
            resolution: selectedResolution,
            fps: selectedFps
        ) { [weak self] granted in
            guard let self, self.generation == request else { return }
            guard granted else {
                self.isStarting = false
                self.finishConnecting()
                self.statusText = "Camera permission or requested format unavailable"
                return
            }
            self.cameraController.startSession()
            self.statusText = "Checking camera formats…"
            let camera = self.cameraController
            Self.probeQueue.async { [weak self] in
                let profiles = Self.discoverSupportedProfiles(camera: camera)
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.generation == request else { return }
                    self.isStarting = false
                    self.cameraProfiles = profiles
                    self.availableProfiles = profiles[camera.activeCameraPosition] ?? []
                    guard self.availableProfiles.contains(startupProfile) else {
                        camera.stopSession()
                        self.finishConnecting()
                        self.statusText = "Selected camera/encoder profile is unavailable"
                        return
                    }
                    self.isStreaming = true
                    self.isFrontCamera = camera.isUsingFrontCamera
                    self.commitEncoder(self.makeEncoder(for: startupProfile), profile: startupProfile)
                    self.startConnectionStatusPolling()
                    self.startCameraControlPolling()
                    self.initializeTransport()
                }
            }
        }
    }

    func stopStreaming() {
        guard isStreaming || isStarting else { return }
        generation &+= 1
        isStarting = false
        isStreaming = false
        finishConnecting()
        cameraSwitchInProgress = false
        cameraController.onSampleBuffer = nil
        cameraController.stopSession()
        encoder?.stop()
        encoder = nil
        Self.transportQueue.async { phonecam_transport_shutdown() }
        connectionStatusTimer?.invalidate()
        connectionStatusTimer = nil
        stopCameraControlPolling()
        isConnected = false
        destination = nil
        statusText = "Stopped"
    }

    private var selectedProfile: StreamProfile? {
        guard Self.supportedFrameRates.contains(selectedFps) else { return nil }
        let dimensions = selectedResolution.dimensionsU16
        return StreamProfile(
            codec: selectedCodec, width: dimensions.width, height: dimensions.height, fps: UInt8(selectedFps)
        )
    }

    private func select(_ profile: StreamProfile) {
        guard let resolution = CaptureResolution.matching(width: profile.width, height: profile.height) else { return }
        selectedResolution = resolution
        selectedFps = Int32(profile.fps)
        selectedCodec = profile.codec
    }

    func setResolution(_ resolution: CaptureResolution) {
        guard !isStarting, !cameraSwitchInProgress, !isConnecting, selectedResolution != resolution else {
            return
        }

        selectedResolution = resolution

        guard isStreaming else {
            return
        }

        reconfigureActiveCapture()
    }

    func setFrameRate(_ fps: Int32) {
        guard !isStarting, !cameraSwitchInProgress, !isConnecting, Self.supportedFrameRates.contains(fps), selectedFps != fps else {
            return
        }

        selectedFps = fps
        guard isStreaming else {
            return
        }

        reconfigureActiveCapture()
    }

    func setCodec(_ codec: VideoCodec) {
        guard !isStarting, !cameraSwitchInProgress, !isConnecting, selectedCodec != codec else { return }
        selectedCodec = codec
        guard isStreaming else { return }
        reconfigureActiveCapture()
    }

    func discoverDesktops() {
        guard !isDiscovering else {
            return
        }

        isDiscovering = true
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let endpoints = Self.readDiscoveredDesktops(timeoutMs: 3_000)
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.discoveredDesktops = endpoints
                self.isDiscovering = false
                if endpoints.isEmpty && !self.isConnected && !self.isConnecting && self.destination != .usb {
                    self.statusText = "No desktops found; scan the desktop QR code"
                }
            }
        }
    }

    func connect(to desktop: DesktopEndpoint) {
        guard !desktop.host.isEmpty, desktop.port != 0 else { return }
        connect(.wifi(desktop.host, desktop.port))
    }

    func connectUSB() {
        connect(.usb)
    }

    private func connect(_ target: Destination) {
        guard !cameraSwitchInProgress else { return }
        if !isStreaming && !isStarting {
            startStreaming()
            guard isStreaming || isStarting else { return }
        }
        destination = target
        isWaitingForUSB = target == .usb
        isConnecting = true
        if isStreaming { initializeTransport() }
    }

    func cancelUSB() {
        guard destination == .usb else { return }
        disconnect()
    }

    func disconnect() {
        destination = nil
        finishConnecting()
        // A pending camera start can now finish in preview-only mode.
        guard isStreaming else { return }
        generation &+= 1
        Self.transportQueue.async { phonecam_transport_shutdown() }
        isConnected = false
        attachEncoder()
        statusText = disconnectedStatusText()
    }

    private func finishConnecting() {
        isWaitingForUSB = false
        isConnecting = false
    }

    private func reconfigureActiveCapture() {
        guard let profile = selectedProfile else { select(activeProfile); return }
        applyProfile(profile, requestID: 0, remote: false)
    }

    private func applyProfile(
        _ requested: StreamProfile,
        requestID: UInt32,
        remote: Bool
    ) {
        let needsReport = remote || isConnected
        let candidates = streamConfigurationCandidates(requested: requested, available: availableProfiles)
            .filter { !needsReport || phonecam_peer_supports_profile($0.codec.nativeID, $0.width, $0.height, $0.fps) }
        guard !cameraSwitchInProgress, !isConnecting, candidates.contains(requested),
              let resolution = CaptureResolution.matching(width: requested.width, height: requested.height)
        else {
            select(activeProfile)
            if remote { reportConfiguration(requestID: requestID, result: 1, profile: requested) }
            statusText = "Requested profile unavailable"
            return
        }

        cameraSwitchInProgress = true
        let previous = activeProfile
        // Detach and drain the old session before changing the transport profile.
        // This also frees the hardware encoder on single-session devices.
        cameraController.onSampleBuffer = nil
        encoder?.stop()
        cameraController.stopSession()
        cameraController.requestAccessAndConfigure(
            resolution: resolution, fps: Int32(requested.fps)
        ) { [weak self] success in
            guard let self, self.isStreaming else { return }
            if success {
                for profile in candidates {
                    guard let candidate = self.prepareEncoder(for: profile) else {
                        if profile != previous { self.availableProfiles.removeAll { $0 == profile } }
                        continue
                    }
                    if needsReport && !self.reportConfiguration(requestID: requestID, result: 0, profile: profile) {
                        candidate.stop()
                        break
                    }
                    self.commitEncoder(candidate, profile: profile)
                    if profile != requested { self.updateCapabilities() }
                    self.resumeCapture()
                    self.statusText = self.isConnected ? self.streamingStatusText() : self.disconnectedStatusText()
                    return
                }
            } else {
                self.availableProfiles.removeAll {
                    $0 != previous && $0.width == requested.width && $0.height == requested.height && $0.fps == requested.fps
                }
            }
            if needsReport {
                self.reportConfiguration(requestID: requestID, result: success ? 3 : 2, profile: requested)
            }
            self.updateCapabilities()
            self.restoreCapture(profile: previous)
        }
    }

    private func resumeCapture() {
        cameraSwitchInProgress = false
        cameraController.startSession()
        attachEncoder()
    }

    private func restoreCapture(profile: StreamProfile) {
        guard let resolution = CaptureResolution.matching(width: profile.width, height: profile.height) else {
            stopStreaming()
            return
        }
        select(profile)
        cameraController.requestAccessAndConfigure(resolution: resolution, fps: Int32(profile.fps)) { [weak self] success in
            guard let self, self.isStreaming else { return }
            guard success, let encoder = self.encoder, (try? encoder.start()) != nil else {
                self.stopStreaming()
                self.statusText = "Unable to restore previous stream configuration"
                return
            }
            self.resumeCapture()
            self.statusText = "Unable to apply stream configuration. Restored previous settings."
        }
    }

    @discardableResult
    private func reportConfiguration(requestID: UInt32, result: UInt8, profile: StreamProfile) -> Bool {
        phonecam_report_stream_configuration(
            requestID, result, profile.codec.nativeID, profile.width, profile.height, profile.fps
        )
    }

    private func updateCapabilities() {
        cameraProfiles[cameraController.activeCameraPosition] = availableProfiles
        guard isConnected,
              let data = try? JSONEncoder().encode(availableProfiles),
              let json = String(data: data, encoding: .utf8)
        else { return }
        capabilitiesDirty = !json.withCString { phonecam_update_video_capabilities($0) }
    }

    @discardableResult
    func connectUsingQrUri(_ uri: String) -> Bool {
        guard !cameraSwitchInProgress, let qrInfo = parseQrCodeUri(uri), qrInfo.port != 0 else {
            statusText = "Unable to use this QR code"
            return false
        }
        connect(to: DesktopEndpoint(name: qrInfo.name, host: qrInfo.host, port: qrInfo.port))
        return true
    }

    private func makeEncoder(for profile: StreamProfile) -> VideoEncoder {
        let candidate = VideoEncoder(
            codec: profile.codec,
            width: Int32(profile.width),
            height: Int32(profile.height),
            fps: Int32(profile.fps),
            bitrate: Self.bitrate(for: profile)
        )
        candidate.onEncodedNALUnit = { [weak candidate] nalUnit, ptsUs, isKeyframe in
            let accepted = nalUnit.withUnsafeBytes { rawBuffer -> Bool in
                guard let baseAddress = rawBuffer.baseAddress?.assumingMemoryBound(to: UInt8.self)
                else { return false }
                return phonecam_send_video_frame(
                    baseAddress,
                    rawBuffer.count,
                    ptsUs,
                    profile.codec.nativeID,
                    profile.width,
                    profile.height,
                    isKeyframe
                )
            }
            if !accepted { candidate?.requestKeyFrame() }
        }
        candidate.onFatalError = { [weak self, weak candidate] error in
            DispatchQueue.main.async {
                guard let self, let candidate, self.encoder === candidate, self.isStreaming else { return }
                self.stopStreaming()
                self.statusText = "Encoder error: \(error)"
            }
        }
        return candidate
    }

    private func prepareEncoder(for profile: StreamProfile) -> VideoEncoder? {
        let candidate = makeEncoder(for: profile)
        do {
            try candidate.start()
            return candidate
        } catch {
            candidate.stop()
            return nil
        }
    }

    private func commitEncoder(_ candidate: VideoEncoder, profile: StreamProfile) {
        encoder?.stop()
        activeProfile = profile
        encoder = candidate
        select(profile)
    }

    private func attachEncoder() {
        guard isConnected, let encoder else {
            cameraController.onSampleBuffer = nil
            self.encoder?.stop()
            return
        }
        encoder.requestKeyFrame()
        cameraController.onSampleBuffer = { [weak encoder] sample in
            encoder?.encode(sampleBuffer: sample)
        }
    }

    private func initializeTransport() {
        guard let destination else {
            statusText = disconnectedStatusText()
            return
        }
        generation &+= 1
        let request = generation
        isConnected = false
        isConnecting = true
        cameraController.onSampleBuffer = nil
        encoder?.stop()
        let config = VideoConfig(active_profile: activeProfile, supported_profiles: availableProfiles)
        guard let data = try? JSONEncoder().encode(config),
              let json = String(data: data, encoding: .utf8) else {
            Self.transportQueue.async { phonecam_transport_shutdown() }
            finishConnecting()
            statusText = "Unable to prepare camera profiles"
            return
        }
        statusText = destination == .usb
            ? "Waiting up to 40 seconds for the computer to connect over USB…"
            : "Connecting to \(destination.name)…"
        // Only reserve and shut down on the serial queue. Rust invalidates the
        // reservation on stop or replacement, even before the worker starts.
        Self.transportQueue.async { [weak self] in
            let token = phonecam_transport_reserve()
            DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                let connected = json.withCString { config in
                    switch destination {
                    case .usb:
                        return phonecam_transport_init_usb(token, config)
                    case .wifi(let host, let port):
                        return host.withCString { phonecam_transport_init_wifi(token, $0, port, config) }
                    }
                }
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.generation == request, self.isStreaming else { return }
                    self.completeTransport(connected, destination: destination)
                }
            }
        }
    }

    private func completeTransport(_ connected: Bool, destination: Destination) {
        finishConnecting()
        capabilitiesDirty = false
        isConnected = connected && phonecam_transport_is_connected()
        guard isConnected else {
            statusText = destination == .usb
                ? "USB connection failed. Unlock this device, trust the computer, and try iPhone USB again."
                : "Unable to connect to \(destination.name)"
            return
        }
        guard let encoder, (try? encoder.start()) != nil else {
            stopStreaming()
            statusText = "Unable to start video encoder"
            return
        }
        attachEncoder()
        statusText = "Connected to \(destination.name)"
    }

    private func parseQrCodeUri(_ uri: String) -> QrConnectionInfo? {
        let trimmed = uri.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            return nil
        }

        let parsedPtr: UnsafeMutablePointer<CChar>? = trimmed.withCString { rawUri in
            phonecam_parse_qr_code_uri(rawUri)
        }

        guard let parsedPtr else {
            return nil
        }

        defer {
            phonecam_string_free(parsedPtr)
        }

        let payload = String(cString: parsedPtr)
        let parts = payload.split(separator: "|", maxSplits: 2, omittingEmptySubsequences: false)
        guard parts.count == 3 else {
            return nil
        }

        let host = String(parts[0]).trimmingCharacters(in: .whitespacesAndNewlines)
        let port = UInt16(String(parts[1]))
        let name = String(parts[2]).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !host.isEmpty, let port else {
            return nil
        }

        return QrConnectionInfo(
            host: host,
            port: port,
            name: name.isEmpty ? "PhoneCam Desktop" : name
        )
    }

    private static func readDiscoveredDesktops(timeoutMs: UInt32) -> [DesktopEndpoint] {
        guard let ptr = phonecam_discover_desktops(timeoutMs) else {
            return []
        }
        defer { phonecam_string_free(ptr) }

        return String(cString: ptr)
            .split(whereSeparator: { $0.isNewline })
            .compactMap { record in
                let parts = record.split(separator: "|", maxSplits: 3, omittingEmptySubsequences: false)
                guard
                    parts.count == 4,
                    let port = UInt16(parts[2])
                else {
                    return nil
                }

                let name = String(parts[0]).trimmingCharacters(in: .whitespacesAndNewlines)
                let host = String(parts[1]).trimmingCharacters(in: .whitespacesAndNewlines)
                guard !host.isEmpty else {
                    return nil
                }

                return DesktopEndpoint(
                    name: name.isEmpty ? "PhoneCam Desktop" : name,
                    host: host,
                    port: port
                )
            }
    }

    private func streamingStatusText() -> String {
        "Streaming (\(selectedResolution.rawValue) @ \(selectedFps) FPS, \(isFrontCamera ? "front" : "back") camera)"
    }

    private func disconnectedStatusText() -> String {
        "Camera active, transport disconnected (\(isFrontCamera ? "front" : "back") camera)"
    }

    private func startCameraControlPolling() {
        stopCameraControlPolling()

        let timer = Timer.scheduledTimer(withTimeInterval: Self.cameraControlPollInterval, repeats: true) { [weak self] _ in
            self?.pollCameraControlCommand()
        }

        RunLoop.main.add(timer, forMode: .common)
        cameraControlTimer = timer
    }

    private func stopCameraControlPolling() {
        cameraControlTimer?.invalidate()
        cameraControlTimer = nil
    }

    private func pollCameraControlCommand() {
        guard isStreaming, isConnected, !isConnecting, !cameraSwitchInProgress, let pointer = phonecam_poll_control_command_json() else {
            return
        }
        defer { phonecam_string_free(pointer) }
        guard
            let data = String(cString: pointer).data(using: .utf8),
            let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
            let type = object["type"] as? String
        else {
            return
        }
        switch type {
        case "switch_camera":
            if let front = object["front"] as? Bool {
                handleRemoteCameraSwitch(toFront: front)
            }
        case "request_keyframe":
            encoder?.requestKeyFrame()
        case "configure_stream":
            guard
                let requestNumber = object["request_id"] as? NSNumber,
                let profileObject = object["profile"] as? [String: Any],
                let codecLiteral = profileObject["codec"] as? String,
                let codec = VideoCodec(rawValue: codecLiteral),
                let width = (profileObject["width"] as? NSNumber)?.uint16Value,
                let height = (profileObject["height"] as? NSNumber)?.uint16Value,
                let fps = (profileObject["fps"] as? NSNumber)?.uint8Value
            else {
                return
            }
            handleRemoteStreamConfiguration(
                requestID: requestNumber.uint32Value,
                profile: StreamProfile(codec: codec, width: width, height: height, fps: fps)
            )
        default:
            return
        }
    }

    private func handleRemoteStreamConfiguration(requestID: UInt32, profile: StreamProfile) {
        guard
            CaptureResolution.matching(width: profile.width, height: profile.height) != nil,
            Self.supportedFrameRates.contains(Int32(profile.fps)),
            availableProfiles.contains(profile)
        else {
            reportConfiguration(requestID: requestID, result: 1, profile: profile)
            statusText = "Desktop requested unsupported stream configuration"
            return
        }
        if profile == activeProfile {
            reportConfiguration(requestID: requestID, result: 0, profile: profile)
            encoder?.requestKeyFrame()
            return
        }
        applyProfile(profile, requestID: requestID, remote: true)
    }

    private func handleRemoteCameraSwitch(toFront: Bool) {
        guard isStreaming, !cameraSwitchInProgress, isFrontCamera != toFront else { return }
        let target: AVCaptureDevice.Position = toFront ? .front : .back
        guard let profiles = cameraProfiles[target], profiles.contains(activeProfile) else {
            statusText = "Requested camera does not support the active profile"
            return
        }
        cameraSwitchInProgress = true
        cameraController.onSampleBuffer = nil
        cameraController.stopSession()
        cameraController.switchCamera(toFront: toFront) { [weak self] success, actualFront in
            guard let self, self.isStreaming else { return }
            guard success, actualFront == toFront else {
                self.restoreCapture(profile: self.activeProfile)
                return
            }
            self.isFrontCamera = actualFront
            self.availableProfiles = profiles
            self.updateCapabilities()
            self.resumeCapture()
            self.statusText = self.isConnected ? self.streamingStatusText() : self.disconnectedStatusText()
        }
    }

    private func startConnectionStatusPolling() {
        connectionStatusTimer?.invalidate()
        let timer = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in
            guard let self, self.isStreaming, self.isConnected, !self.isConnecting else { return }
            if !phonecam_transport_is_connected() {
                self.isConnected = false
                self.cameraController.onSampleBuffer = nil
                self.encoder?.stop()
                self.statusText = self.destination == .usb
                    ? "USB disconnected. Check the cable and reconnect."
                    : self.disconnectedStatusText()
            } else if self.capabilitiesDirty {
                self.updateCapabilities()
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        connectionStatusTimer = timer
    }

    private static func discoverSupportedProfiles(
        camera: CameraController
    ) -> [AVCaptureDevice.Position: [StreamProfile]] {
        let captures: [AVCaptureDevice.Position: Set<CaptureProfile>] = [
            .front: camera.supportedCaptureProfiles(position: .front),
            .back: camera.supportedCaptureProfiles(position: .back),
        ]
        // Probe each tuple once, with no active session competing for the encoder.
        // Switching lenses then only needs a lookup on the main thread.
        let allCaptures = Set(captures.values.flatMap { $0 })
        var supported = Set<StreamProfile>()
        for capture in allCaptures {
            for codec in VideoCodec.allCases {
                let profile = capture.streamProfile(codec: codec)
                let probe = VideoEncoder(
                    codec: codec, width: Int32(profile.width), height: Int32(profile.height),
                    fps: Int32(profile.fps), bitrate: bitrate(for: profile)
                )
                if (try? probe.start()) != nil { supported.insert(profile) }
                probe.stop()
            }
        }
        return captures.mapValues { profiles in
            var result: [StreamProfile] = []
            for capture in profiles {
                for codec in VideoCodec.allCases {
                    let profile = capture.streamProfile(codec: codec)
                    if supported.contains(profile) { result.append(profile) }
                }
            }
            return result.sorted { lhs, rhs in
                if lhs.width != rhs.width { return lhs.width < rhs.width }
                if lhs.fps != rhs.fps { return lhs.fps < rhs.fps }
                return lhs.codec.nativeID < rhs.codec.nativeID
            }
        }
    }

    static func bitrate(for profile: StreamProfile) -> Int {
        guard
            let resolution = CaptureResolution.matching(
                width: profile.width,
                height: profile.height
            ),
            let index = [15, 30, 60].firstIndex(of: Int(profile.fps))
        else { preconditionFailure("Invalid stream profile") }
        let values: [Int]
        switch (profile.codec, resolution) {
        case (.h264, .p480): values = [1_000_000, 2_000_000, 3_000_000]
        case (.h264, .p720): values = [2_500_000, 4_000_000, 7_000_000]
        case (.h264, .p1080): values = [4_000_000, 8_000_000, 12_000_000]
        case (.h264, .p1440): values = [8_000_000, 16_000_000, 24_000_000]
        case (.h264, .p2160): values = [16_000_000, 35_000_000, 50_000_000]
        case (.hevc, .p480): values = [750_000, 1_250_000, 2_000_000]
        case (.hevc, .p720): values = [1_500_000, 2_500_000, 4_500_000]
        case (.hevc, .p1080): values = [2_500_000, 5_000_000, 8_000_000]
        case (.hevc, .p1440): values = [5_000_000, 9_000_000, 15_000_000]
        case (.hevc, .p2160): values = [10_000_000, 20_000_000, 32_000_000]
        }
        return values[index]
    }
    private static let supportedFrameRates: Set<Int32> = [15, 30, 60]
    private static let cameraControlPollInterval: TimeInterval = 0.15
}

