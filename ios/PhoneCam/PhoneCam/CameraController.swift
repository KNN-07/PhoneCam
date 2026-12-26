import AVFoundation
import Combine
import Foundation

enum CaptureResolution: String, CaseIterable, Identifiable {
    case p480 = "480p"
    case p720 = "720p"
    case p1080 = "1080p"
    case p1440 = "1440p"
    case p2160 = "2160p"

    var id: String { rawValue }

    var dimensions: (width: Int32, height: Int32) {
        switch self {
        case .p480: return (640, 480)
        case .p720: return (1280, 720)
        case .p1080: return (1920, 1080)
        case .p1440: return (2560, 1440)
        case .p2160: return (3840, 2160)
        }
    }

    var dimensionsU16: (width: UInt16, height: UInt16) {
        let size = dimensions
        return (UInt16(size.width), UInt16(size.height))
    }

    var sessionPreset: AVCaptureSession.Preset {
        switch self {
        case .p480: return .vga640x480
        case .p720: return .hd1280x720
        case .p1080: return .hd1920x1080
        case .p1440, .p2160: return .inputPriority
        }
    }

    var targetBitrate: Int {
        switch self {
        case .p480: return 2_000_000
        case .p720: return 4_000_000
        case .p1080: return 8_000_000
        case .p1440: return 16_000_000
        case .p2160: return 35_000_000
        }
    }

    static func matching(width: UInt16, height: UInt16) -> CaptureResolution? {
        allCases.first {
            let value = $0.dimensionsU16
            return value.width == width && value.height == height
        }
    }
}

struct CaptureProfile: Hashable {
    let resolution: CaptureResolution
    let fps: Int32
}

struct CaptureFormatDescriptor: Equatable {
    let index: Int
    let width: Int32
    let height: Int32
    let minimumFrameRate: Double
    let maximumFrameRate: Double
    let isFullRangeNV12: Bool
    let isBinned: Bool
}

func selectCaptureFormat(
    from descriptors: [CaptureFormatDescriptor],
    width: Int32,
    height: Int32,
    fps: Int32
) -> CaptureFormatDescriptor? {
    let requestedFps = Double(fps)
    return descriptors
        .filter {
            $0.width == width && $0.height == height
                && $0.minimumFrameRate <= requestedFps
                && requestedFps <= $0.maximumFrameRate
        }
        .max { lhs, rhs in
            if lhs.isFullRangeNV12 != rhs.isFullRangeNV12 {
                return !lhs.isFullRangeNV12 && rhs.isFullRangeNV12
            }
            if lhs.isBinned != rhs.isBinned {
                return lhs.isBinned && !rhs.isBinned
            }
            if lhs.maximumFrameRate != rhs.maximumFrameRate {
                return lhs.maximumFrameRate < rhs.maximumFrameRate
            }
            return lhs.index > rhs.index
        }
}

final class CameraController: NSObject, ObservableObject {
    let session = AVCaptureSession()

    @Published private(set) var authorizationStatus: AVAuthorizationStatus = AVCaptureDevice.authorizationStatus(for: .video)
    @Published private(set) var isSessionRunning = false
    @Published private(set) var interruptionDescription: String?
    @Published private(set) var activeCameraPosition: AVCaptureDevice.Position = .back

    var isUsingFrontCamera: Bool {
        activeCameraPosition == .front
    }

    private var sampleHandler: ((CMSampleBuffer) -> Void)?
    var onSampleBuffer: ((CMSampleBuffer) -> Void)? {
        get { outputQueue.sync { sampleHandler } }
        set { outputQueue.sync { sampleHandler = newValue } }
    }
    private var configurationID: UInt64 = 0
    private var wantsRunning = false

    private let sessionQueue = DispatchQueue(label: "com.phonecam.ios.camera.session")
    private let outputQueue = DispatchQueue(label: "com.phonecam.ios.camera.output")
    private let videoOutput = AVCaptureVideoDataOutput()

    private var isConfigured = false
    private var configuredPosition: AVCaptureDevice.Position?
    private var configuredResolution: CaptureResolution = .p720
    private var configuredFps: Int32 = 30
    private var notificationTokens: [NSObjectProtocol] = []

    deinit {
        notificationTokens.forEach { NotificationCenter.default.removeObserver($0) }
    }

    func requestAccessAndConfigure(
        resolution: CaptureResolution,
        fps: Int32,
        completion: @escaping (Bool) -> Void
    ) {
        configurationID &+= 1
        let request = configurationID
        let configure = { [weak self] in
            guard let self, self.configurationID == request else { return }
            self.authorizationStatus = AVCaptureDevice.authorizationStatus(for: .video)
            guard self.authorizationStatus == .authorized else {
                completion(false)
                return
            }
            self.sessionQueue.async {
                let configured = self.configureSession(for: resolution, fps: fps)
                let position = self.currentInput?.device.position
                DispatchQueue.main.async {
                    guard self.configurationID == request else { return }
                    if let position { self.activeCameraPosition = position }
                    completion(configured)
                }
            }
        }
        if AVCaptureDevice.authorizationStatus(for: .video) == .notDetermined {
            AVCaptureDevice.requestAccess(for: .video) { _ in
                DispatchQueue.main.async(execute: configure)
            }
        } else {
            configure()
        }
    }

    func startSession() {
        sessionQueue.async {
            self.wantsRunning = true
            self.startIfNeeded()
        }
    }

    private func startIfNeeded() {
        guard wantsRunning, isConfigured, AVCaptureDevice.authorizationStatus(for: .video) == .authorized else {
            return
        }
        if !session.isRunning { session.startRunning() }
        let running = session.isRunning
        DispatchQueue.main.async {
            self.isSessionRunning = running
            self.interruptionDescription = running ? nil : "Unable to start camera session"
        }
    }

    func stopSession() {
        configurationID &+= 1
        sessionQueue.async {
            self.wantsRunning = false
            if self.session.isRunning { self.session.stopRunning() }
            DispatchQueue.main.async {
                self.isSessionRunning = false
                self.interruptionDescription = nil
            }
        }
    }

    private var currentInput: AVCaptureDeviceInput? {
        session.inputs.compactMap { $0 as? AVCaptureDeviceInput }.first
    }

    func switchCamera(toFront: Bool, completion: @escaping (Bool, Bool) -> Void) {
        let request = configurationID
        sessionQueue.async {
            let position: AVCaptureDevice.Position = toFront ? .front : .back
            let result = self.replaceInput(position: position)
            let actual = self.currentInput?.device.position
            DispatchQueue.main.async {
                guard self.configurationID == request else { return }
                if let actual { self.activeCameraPosition = actual }
                completion(result, self.isUsingFrontCamera)
            }
        }
    }

    private func replaceInput(position: AVCaptureDevice.Position) -> Bool {
        guard isConfigured, let currentInput else { return false }
        if currentInput.device.position == position { return true }
        guard let device = Self.cameraDevice(for: position),
              let replacement = try? AVCaptureDeviceInput(device: device)
        else { return false }
        session.beginConfiguration()
        defer { session.commitConfiguration() }
        session.removeInput(currentInput)
        if session.canAddInput(replacement) {
            session.addInput(replacement)
            if Self.applyCaptureFormat(resolution: configuredResolution, fps: configuredFps, to: device) {
                configureVideoOutputConnection()
                configuredPosition = position
                return true
            }
            session.removeInput(replacement)
        }

        isConfigured = false
        if session.canAddInput(currentInput) {
            session.addInput(currentInput)
            isConfigured = Self.applyCaptureFormat(
                resolution: configuredResolution, fps: configuredFps, to: currentInput.device
            )
            configureVideoOutputConnection()
        }
        return false
    }

    // Called only on sessionQueue. Return after the configuration transaction
    // commits, so callers can safely start the session in their completion.
    private func configureSession(for resolution: CaptureResolution, fps: Int32) -> Bool {
        if isConfigured, configuredResolution == resolution, configuredFps == fps { return true }
        session.beginConfiguration()
        defer { session.commitConfiguration() }

        if isConfigured, let device = currentInput?.device {
            // Preserve the selected lens and its connections on a format change.
            guard Self.applyCaptureFormat(resolution: resolution, fps: fps, to: device) else { return false }
        } else {
            session.inputs.forEach { session.removeInput($0) }
            session.outputs.forEach { session.removeOutput($0) }
            guard let device = currentInputDevice(),
                  let input = try? AVCaptureDeviceInput(device: device),
                  session.canAddInput(input)
            else { return false }
            session.addInput(input)
            if session.canSetSessionPreset(.inputPriority) { session.sessionPreset = .inputPriority }
            guard Self.applyCaptureFormat(resolution: resolution, fps: fps, to: device),
                  session.canAddOutput(videoOutput)
            else {
                session.removeInput(input)
                return false
            }
            session.addOutput(videoOutput)
            videoOutput.alwaysDiscardsLateVideoFrames = true
            videoOutput.automaticallyConfiguresOutputBufferDimensions = false
            videoOutput.deliversPreviewSizedOutputBuffers = false
            videoOutput.videoSettings = [
                kCVPixelBufferPixelFormatTypeKey as String: Int(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange),
            ]
            videoOutput.setSampleBufferDelegate(self, queue: outputQueue)
            configuredPosition = device.position
            registerSessionObserversIfNeeded()
        }
        configureVideoOutputConnection()
        isConfigured = true
        configuredResolution = resolution
        configuredFps = fps
        return true
    }

    private func currentInputDevice() -> AVCaptureDevice? {
        if let configuredPosition { return Self.cameraDevice(for: configuredPosition) }
        return Self.cameraDevice(for: .back) ?? Self.cameraDevice(for: .front)
    }

    private func configureVideoOutputConnection() {
        guard let connection = videoOutput.connection(with: .video) else {
            return
        }

        if connection.isVideoOrientationSupported {
            connection.videoOrientation = .landscapeRight
        }

        if connection.isVideoMirroringSupported {
            connection.automaticallyAdjustsVideoMirroring = false
            connection.isVideoMirrored = false
        }
    }

    private static func cameraDevice(for position: AVCaptureDevice.Position) -> AVCaptureDevice? {
        AVCaptureDevice.default(.builtInWideAngleCamera, for: .video, position: position)
            ?? AVCaptureDevice.DiscoverySession(
                deviceTypes: [.builtInWideAngleCamera],
                mediaType: .video,
                position: position
            ).devices.first
    }

    private static func applyCaptureFormat(
        resolution: CaptureResolution,
        fps: Int32,
        to device: AVCaptureDevice
    ) -> Bool {
        let dimensions = resolution.dimensions
        let descriptors = device.formats.enumerated().flatMap { index, format in
            let value = CMVideoFormatDescriptionGetDimensions(format.formatDescription)
            return format.videoSupportedFrameRateRanges.map { range in
                CaptureFormatDescriptor(
                    index: index,
                    width: value.width,
                    height: value.height,
                    minimumFrameRate: range.minFrameRate,
                    maximumFrameRate: range.maxFrameRate,
                    isFullRangeNV12:
                        CMFormatDescriptionGetMediaSubType(format.formatDescription)
                            == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                    isBinned: format.isVideoBinned
                )
            }
        }
        guard
            fps > 0,
            let selected = selectCaptureFormat(
                from: descriptors,
                width: dimensions.width,
                height: dimensions.height,
                fps: fps
            )
        else { return false }
        let format = device.formats[selected.index]

        do {
            try device.lockForConfiguration()
            defer { device.unlockForConfiguration() }
            device.activeFormat = format
            let frameDuration = CMTime(value: 1, timescale: fps)
            device.activeVideoMinFrameDuration = frameDuration
            device.activeVideoMaxFrameDuration = frameDuration
            return true
        } catch {
            return false
        }
    }

    func supportedCaptureProfiles(
        position: AVCaptureDevice.Position = .back
    ) -> Set<CaptureProfile> {
        guard let device = Self.cameraDevice(for: position) else { return [] }
        return Set(device.formats.flatMap { format -> [CaptureProfile] in
            let dimensions = CMVideoFormatDescriptionGetDimensions(format.formatDescription)
            guard let resolution = CaptureResolution.allCases.first(where: {
                let value = $0.dimensions
                return value.width == dimensions.width && value.height == dimensions.height
            }) else { return [] }
            return [15, 30, 60].compactMap { fps in
                format.videoSupportedFrameRateRanges.contains {
                    $0.minFrameRate <= Double(fps) && Double(fps) <= $0.maxFrameRate
                } ? CaptureProfile(resolution: resolution, fps: Int32(fps)) : nil
            }
        })
    }

    private func registerSessionObserversIfNeeded() {
        guard notificationTokens.isEmpty else {
            return
        }

        let center = NotificationCenter.default

        notificationTokens.append(
            center.addObserver(
                forName: .AVCaptureSessionWasInterrupted,
                object: session,
                queue: .main
            ) { [weak self] notification in
                self?.interruptionDescription = Self.interruptionMessage(from: notification)
            }
        )

        notificationTokens.append(
            center.addObserver(
                forName: .AVCaptureSessionInterruptionEnded,
                object: session,
                queue: .main
            ) { [weak self] _ in
                self?.interruptionDescription = nil
            }
        )

        notificationTokens.append(
            center.addObserver(
                forName: .AVCaptureSessionRuntimeError,
                object: session,
                queue: .main
            ) { [weak self] notification in
                guard let self else {
                    return
                }

                if
                    let error = notification.userInfo?[AVCaptureSessionErrorKey] as? AVError,
                    error.code == .mediaServicesWereReset
                {
                    self.sessionQueue.async { self.startIfNeeded() }
                    return
                }

                self.interruptionDescription = "Camera runtime error"
            }
        )
    }

    private static func interruptionMessage(from notification: Notification) -> String {
        guard
            let reasonValue = notification.userInfo?[AVCaptureSessionInterruptionReasonKey] as? NSNumber,
            let reason = AVCaptureSession.InterruptionReason(rawValue: reasonValue.intValue)
        else {
            return "Camera session interrupted"
        }

        switch reason {
        case .audioDeviceInUseByAnotherClient:
            return "Camera audio device is in use by another app"
        case .videoDeviceInUseByAnotherClient:
            return "Camera is in use by another app"
        case .videoDeviceNotAvailableInBackground:
            return "Camera is unavailable in background"
        case .videoDeviceNotAvailableWithMultipleForegroundApps:
            return "Camera unavailable with multiple foreground apps"
        case .videoDeviceNotAvailableDueToSystemPressure:
            return "Camera paused due to system pressure"
        @unknown default:
            return "Camera session interrupted"
        }
    }
}

extension CameraController: AVCaptureVideoDataOutputSampleBufferDelegate {
    func captureOutput(
        _ output: AVCaptureOutput,
        didOutput sampleBuffer: CMSampleBuffer,
        from connection: AVCaptureConnection
    ) {
        sampleHandler?(sampleBuffer)
    }
}
