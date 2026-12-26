import AVFoundation
import SwiftUI
import UIKit

struct QRScannerView: View {
    let onScannedUri: (String) -> Void

    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @StateObject private var scannerController = QRScannerController()
    @State private var panelContentHeight: CGFloat = 0

    var body: some View {
        GeometryReader { proxy in
            layout(panelHeight: min(panelContentHeight, proxy.size.height * 0.6))
        }
        .background(Theme.ink.ignoresSafeArea())
        .onAppear {
            scannerController.onDetectedUri = { uri in
                onScannedUri(uri)
                dismiss()
            }
            scannerController.start()
        }
        .onDisappear {
            scannerController.stop()
        }
        .onChange(of: scenePhase) { phase in
            if phase == .active {
                scannerController.start()
            }
        }
        .onChange(of: scannerController.hint) { hint in
            UIAccessibility.post(notification: .announcement, argument: hint)
        }
    }

    private func layout(panelHeight: CGFloat) -> some View {
        VStack(spacing: 0) {
            HStack(spacing: 4) {
                Button {
                    dismiss()
                } label: {
                    Image(systemName: "xmark")
                        .font(.body.weight(.semibold))
                        .foregroundColor(Theme.textPrimary)
                        .frame(width: 48, height: 48)
                        .contentShape(Rectangle())
                }
                .accessibilityLabel("Close scanner")

                Text("Scan QR Code")
                    .font(.headline)
                    .foregroundColor(Theme.textPrimary)
                    .accessibilityAddTraits(.isHeader)

                Spacer()
            }
            .padding(.horizontal, 6)
            .padding(.vertical, 4)

            ZStack {
                CameraPreview(
                    session: scannerController.session,
                    gravity: .resizeAspectFill,
                    revision: PreviewRevision(running: scannerController.isRunning)
                )
                .accessibilityElement()
                .accessibilityLabel("Camera preview")

                if scannerController.state == .scanning {
                    ScanReticle()
                        .stroke(Theme.mint, style: StrokeStyle(lineWidth: 5, lineCap: .round, lineJoin: .round))
                        .aspectRatio(1, contentMode: .fit)
                        .frame(maxWidth: 240, maxHeight: 240)
                        .padding(16)
                        .accessibilityHidden(true)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .clipped()

            ScrollView {
                panel.reportHeight(to: $panelContentHeight)
            }
            .frame(height: panelHeight)
            .background(Theme.surface.ignoresSafeArea(edges: [.horizontal, .bottom]))
        }
    }

    private var panel: some View {
        VStack(spacing: 8) {
            if let title = scannerController.state.title {
                Text(title)
                    .font(.title3.weight(.semibold))
                    .foregroundColor(Theme.textPrimary)
            }

            Text(scannerController.hint)
                .font(.subheadline)
                .foregroundColor(Theme.textPrimary)
                .fixedSize(horizontal: false, vertical: true)

            switch scannerController.state {
            case .scanning, .restricted:
                EmptyView()
            case .denied:
                OpenSettingsButton(prominent: true)
                    .padding(.top, 8)
            case .failed:
                Button("Restart Camera") {
                    scannerController.start()
                }
                .buttonStyle(DeckButtonStyle(prominent: true, fillsWidth: false))
                .padding(.top, 8)
            }
        }
        .multilineTextAlignment(.center)
        .frame(maxWidth: 440)
        .padding(20)
        .frame(maxWidth: .infinity)
    }
}

private struct ScanReticle: Shape {
    func path(in rect: CGRect) -> Path {
        let radius: CGFloat = 14
        let arm: CGFloat = 26
        var path = Path()

        path.move(to: CGPoint(x: rect.minX, y: rect.minY + radius + arm))
        path.addArc(
            tangent1End: CGPoint(x: rect.minX, y: rect.minY),
            tangent2End: CGPoint(x: rect.minX + radius + arm, y: rect.minY),
            radius: radius
        )
        path.addLine(to: CGPoint(x: rect.minX + radius + arm, y: rect.minY))

        path.move(to: CGPoint(x: rect.maxX - radius - arm, y: rect.minY))
        path.addArc(
            tangent1End: CGPoint(x: rect.maxX, y: rect.minY),
            tangent2End: CGPoint(x: rect.maxX, y: rect.minY + radius + arm),
            radius: radius
        )
        path.addLine(to: CGPoint(x: rect.maxX, y: rect.minY + radius + arm))

        path.move(to: CGPoint(x: rect.maxX, y: rect.maxY - radius - arm))
        path.addArc(
            tangent1End: CGPoint(x: rect.maxX, y: rect.maxY),
            tangent2End: CGPoint(x: rect.maxX - radius - arm, y: rect.maxY),
            radius: radius
        )
        path.addLine(to: CGPoint(x: rect.maxX - radius - arm, y: rect.maxY))

        path.move(to: CGPoint(x: rect.minX + radius + arm, y: rect.maxY))
        path.addArc(
            tangent1End: CGPoint(x: rect.minX, y: rect.maxY),
            tangent2End: CGPoint(x: rect.minX, y: rect.maxY - radius - arm),
            radius: radius
        )
        path.addLine(to: CGPoint(x: rect.minX, y: rect.maxY - radius - arm))

        return path
    }
}

private final class QRScannerController: NSObject, ObservableObject, AVCaptureMetadataOutputObjectsDelegate {
    enum State {
        case scanning, denied, restricted, failed

        var title: String? {
            switch self {
            case .scanning: return nil
            case .denied, .restricted: return "Camera access is off"
            case .failed: return "Scanner couldn’t start"
            }
        }
    }

    private static let scanHint = "Point the camera at the code shown by PhoneCam on your computer."
    private static let wrongCodeHint = "That code isn’t from PhoneCam. Use the one shown in the desktop app."

    let session = AVCaptureSession()

    @Published private(set) var state = State.scanning
    @Published private(set) var hint = QRScannerController.scanHint
    @Published private(set) var isRunning = false

    var onDetectedUri: ((String) -> Void)?

    private let sessionQueue = DispatchQueue(label: "com.phonecam.ios.qr.session")
    // Touched only on sessionQueue.
    private var isConfigured = false
    // Touched only on the main thread, which also receives metadata.
    private var isActive = false
    private var didEmitResult = false
    private var hintReset: DispatchWorkItem?

    func start() {
        isActive = true
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized:
            startSession()
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .video) { [weak self] _ in
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.isActive else { return }
                    self.start()
                }
            }
        case .restricted:
            show(.restricted, hint: "This device restricts camera access, so PhoneCam can’t scan codes.")
        case .denied:
            show(.denied, hint: "Turn on Camera for PhoneCam in Settings to scan the code.")
        @unknown default:
            show(.denied, hint: "Turn on Camera for PhoneCam in Settings to scan the code.")
        }
    }

    func stop() {
        isActive = false
        hintReset?.cancel()
        sessionQueue.async { [session] in
            if session.isRunning {
                session.stopRunning()
            }
        }
    }

    private func show(_ state: State, hint: String) {
        hintReset?.cancel()
        self.state = state
        self.hint = hint
    }

    private func startSession() {
        show(.scanning, hint: Self.scanHint)
        sessionQueue.async {
            let configured = self.configureIfNeeded()
            if configured, !self.session.isRunning {
                self.session.startRunning()
            }
            let running = self.session.isRunning
            DispatchQueue.main.async {
                guard self.isActive else { return }
                self.isRunning = running
                if !running {
                    self.show(.failed, hint: "Another app may be using the camera. Close it, then restart the camera.")
                }
            }
        }
    }

    private func configureIfNeeded() -> Bool {
        if isConfigured {
            return true
        }
        session.beginConfiguration()
        defer { session.commitConfiguration() }
        session.inputs.forEach { session.removeInput($0) }
        session.outputs.forEach { session.removeOutput($0) }
        session.sessionPreset = .high

        guard
            let camera = AVCaptureDevice.default(.builtInWideAngleCamera, for: .video, position: .back)
                ?? AVCaptureDevice.default(for: .video),
            let input = try? AVCaptureDeviceInput(device: camera),
            session.canAddInput(input)
        else {
            return false
        }
        session.addInput(input)

        let metadataOutput = AVCaptureMetadataOutput()
        guard session.canAddOutput(metadataOutput) else {
            return false
        }
        session.addOutput(metadataOutput)
        guard metadataOutput.availableMetadataObjectTypes.contains(.qr) else {
            return false
        }
        metadataOutput.setMetadataObjectsDelegate(self, queue: .main)
        metadataOutput.metadataObjectTypes = [.qr]
        isConfigured = true
        return true
    }

    func metadataOutput(
        _ output: AVCaptureMetadataOutput,
        didOutput metadataObjects: [AVMetadataObject],
        from connection: AVCaptureConnection
    ) {
        guard isActive, !didEmitResult else {
            return
        }

        let codes = metadataObjects.compactMap { ($0 as? AVMetadataMachineReadableCodeObject)?.stringValue }
        guard !codes.isEmpty else {
            return
        }

        guard let uri = codes.first(where: Self.isPhoneCamCode) else {
            showWrongCode()
            return
        }
        didEmitResult = true
        onDetectedUri?(uri)
    }

    private static func isPhoneCamCode(_ code: String) -> Bool {
        guard code.hasPrefix("phonecam://"), let parsed = code.withCString({ phonecam_parse_qr_code_uri($0) }) else {
            return false
        }
        phonecam_string_free(parsed)
        return true
    }

    private func showWrongCode() {
        hint = Self.wrongCodeHint
        hintReset?.cancel()
        let reset = DispatchWorkItem { [weak self] in
            self?.hint = Self.scanHint
        }
        hintReset = reset
        DispatchQueue.main.asyncAfter(deadline: .now() + 3, execute: reset)
    }
}
