import AVFoundation
import SwiftUI
import UIKit

struct ContentView: View {
    private enum LinkTarget {
        case desktop(StreamManager.DesktopEndpoint)
        case code(uri: String, name: String)
        case usb

        var name: String {
            switch self {
            case .desktop(let desktop): return desktop.name
            case .code(_, let name): return name
            case .usb: return "your computer over USB"
            }
        }

        var isUSB: Bool {
            if case .usb = self { return true }
            return false
        }
    }

    private enum LinkStatus: Equatable {
        case idle, waitingForCamera, waitingForUSB, connecting, connected, lost, failed

        var title: String {
            switch self {
            case .idle, .waitingForCamera: return "Not connected"
            case .waitingForUSB: return "Waiting for USB"
            case .connecting: return "Connecting…"
            case .connected: return "Connected"
            case .lost: return "Connection lost"
            case .failed: return "Couldn’t connect"
            }
        }

        var color: Color {
            switch self {
            case .idle, .waitingForCamera: return Theme.textSecondary
            case .waitingForUSB, .connecting: return Theme.amber
            case .connected: return Theme.mint
            case .lost, .failed: return Theme.coral
            }
        }
    }

    @ObservedObject var cameraController: CameraController
    @ObservedObject var streamManager: StreamManager

    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    @State private var isShowingQrScanner = false
    @State private var scanWhenCameraStops = false
    @State private var scannedUri: String?
    @State private var target: LinkTarget?
    @State private var hadLink = false
    @State private var attemptPending = false
    @State private var attempt = 0
    @State private var showAllConnections = false
    @State private var didSearch = false
    @State private var cameraStalled = false
    @State private var deckContentHeight: CGFloat = 0

    var body: some View {
        layout
            .background(Theme.ink.ignoresSafeArea())
            .onAppear {
                UIApplication.shared.isIdleTimerDisabled = true
                streamManager.startStreaming()
            }
            .onDisappear {
                UIApplication.shared.isIdleTimerDisabled = false
                streamManager.stopStreaming()
            }
            .onChange(of: scenePhase) { phase in
                if phase == .active, !isShowingQrScanner {
                    resumeCamera()
                }
            }
            .task(id: cameraController.isSessionRunning) {
                await watchForStall()
            }
            .sheet(isPresented: $isShowingQrScanner, onDismiss: finishScanning) {
                QRScannerView { uri in
                    scannedUri = uri
                }
                .preferredColorScheme(.dark)
                .tint(Theme.mint)
            }
    }

    private var layout: some View {
        GeometryReader { proxy in
            let sideBySide = proxy.size.width > proxy.size.height && proxy.size.width >= 480
            let deckSize = deckSize(in: proxy.size, sideBySide: sideBySide)
            let viewfinderSize = sideBySide
                ? CGSize(width: proxy.size.width - deckSize.width, height: proxy.size.height)
                : CGSize(width: proxy.size.width, height: proxy.size.height - deckSize.height)

            // Frames move instead of swapping stacks, so rotation keeps the same preview layer.
            ZStack {
                viewfinder
                    .frame(width: viewfinderSize.width, height: viewfinderSize.height)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)

                deck(isLandscape: sideBySide)
                    .frame(width: deckSize.width, height: deckSize.height)
                    .background(Theme.surface.ignoresSafeArea(edges: sideBySide ? .all : [.horizontal, .bottom]))
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomTrailing)
            }
        }
        .onChange(of: cameraController.isSessionRunning) { running in
            if !running, scanWhenCameraStops {
                scanWhenCameraStops = false
                isShowingQrScanner = true
            }
        }
        .onChange(of: streamManager.isConnecting) { connecting in
            if !connecting {
                attemptPending = false
            }
        }
        .onChange(of: streamManager.isWaitingForUSB) { waiting in
            if !waiting, !streamManager.isConnecting {
                attemptPending = false
            }
        }
        .onChange(of: streamManager.isConnected) { connected in
            if connected {
                hadLink = true
                attemptPending = false
            }
        }
        .onChange(of: linkStatus) { status in
            UIAccessibility.post(notification: .announcement, argument: status.title)
        }
    }

    private func deckSize(in size: CGSize, sideBySide: Bool) -> CGSize {
        if sideBySide {
            return CGSize(width: min(size.width * 0.44, 380), height: size.height)
        }
        return CGSize(width: size.width, height: min(deckContentHeight, size.height * 0.62))
    }

    // MARK: Viewfinder

    private var viewfinder: some View {
        VStack(spacing: 0) {
            header

            ZStack {
                CameraPreview(
                    session: cameraController.session,
                    gravity: .resizeAspect,
                    revision: PreviewRevision(
                        running: cameraController.isSessionRunning,
                        front: cameraController.isUsingFrontCamera
                    )
                )
                .accessibilityElement()
                .accessibilityLabel("Camera preview")
                .accessibilityHidden(!cameraController.isSessionRunning)

                if !cameraController.isSessionRunning {
                    cameraMessage
                } else if let interruption = cameraController.interruptionDescription {
                    Text(interruption)
                        .font(.subheadline.weight(.medium))
                        .foregroundColor(Theme.amber)
                        .multilineTextAlignment(.center)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 10)
                        .background(Theme.surface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .padding()
                        .frame(maxHeight: .infinity, alignment: .bottom)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .clipped()
        }
    }

    private var header: some View {
        HStack(spacing: 10) {
            BrandMark()
                .frame(width: 26, height: 26)
                .accessibilityHidden(true)

            Text("PhoneCam")
                .font(.headline)
                .foregroundColor(Theme.textPrimary)
                .lineLimit(1)
                .accessibilityAddTraits(.isHeader)

            Spacer(minLength: 12)

            if cameraController.isSessionRunning {
                Text(
                    "\(cameraName) · \(streamManager.selectedResolution.rawValue) · \(streamManager.selectedFps)\u{00A0}fps"
                )
                .font(.footnote.weight(.medium).monospacedDigit())
                .foregroundColor(Theme.textSecondary)
                .multilineTextAlignment(.trailing)
                .accessibilityLabel(
                    "\(cameraName) camera, \(streamManager.selectedResolution.rawValue), \(streamManager.selectedFps) frames per second"
                )
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
        .frame(minHeight: 48)
    }

    private var cameraName: String {
        cameraController.isUsingFrontCamera ? "Front" : "Back"
    }

    private var cameraAccessIsOff: Bool {
        cameraController.authorizationStatus == .denied || cameraController.authorizationStatus == .restricted
    }

    private var cameraMessage: some View {
        GeometryReader { proxy in
            ScrollView {
                VStack(spacing: 8) {
                    if cameraAccessIsOff {
                        Text("Camera access is off")
                            .font(.title3.weight(.semibold))
                            .foregroundColor(Theme.textPrimary)
                        Text(
                            cameraController.authorizationStatus == .restricted
                                ? "This device restricts camera access, so PhoneCam can’t show a preview or send video."
                                : "Turn on Camera for PhoneCam in Settings to show a preview and send video to your computer."
                        )
                        .font(.subheadline)
                        .foregroundColor(Theme.textSecondary)
                        if cameraController.authorizationStatus == .denied {
                            OpenSettingsButton(prominent: false)
                                .padding(.top, 8)
                        }
                    } else if cameraStalled {
                        Text("Camera isn’t running")
                            .font(.title3.weight(.semibold))
                            .foregroundColor(Theme.textPrimary)
                        Text(cameraController.interruptionDescription ?? streamManager.statusText)
                            .font(.subheadline)
                            .foregroundColor(Theme.textSecondary)
                        Button("Restart Camera", action: restartCamera)
                            .buttonStyle(DeckButtonStyle(prominent: false, fillsWidth: false))
                            .padding(.top, 8)
                    } else {
                        Text("Starting camera…")
                            .font(.title3.weight(.semibold))
                            .foregroundColor(Theme.textPrimary)
                    }
                }
                .multilineTextAlignment(.center)
                .frame(maxWidth: 380)
                .padding(.horizontal, 28)
                .padding(.vertical, 16)
                .frame(maxWidth: .infinity, minHeight: proxy.size.height)
            }
        }
        .background(Theme.ink)
    }

    // MARK: Connection deck

    private func deck(isLandscape: Bool) -> some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                linkSummary(isLandscape: isLandscape)

                if linkStatus == .waitingForUSB || (linkStatus == .failed && isUSBTarget) {
                    usbSteps
                }

                if linkStatus == .waitingForUSB || linkStatus == .connecting || linkStatus == .waitingForCamera {
                    Button("Cancel", action: endConnection)
                        .buttonStyle(DeckButtonStyle(prominent: false))
                }

                if canReconnect && !showAllConnections {
                    Button(linkStatus == .failed ? "Try Again" : "Reconnect") {
                        if let target {
                            connect(to: target)
                        }
                    }
                    .buttonStyle(DeckButtonStyle(prominent: true))
                }

                if showsConnectActions {
                    connectActions
                }

                if linkStatus == .connected {
                    Button(isUSBTarget ? "Disconnect USB" : "Disconnect", action: endConnection)
                        .buttonStyle(DeckButtonStyle(prominent: false))
                }

                if linkStatus == .connected || canReconnect {
                    Button(showAllConnections ? "Keep This Computer" : "Use Another Computer") {
                        showAllConnections.toggle()
                    }
                    .buttonStyle(DeckButtonStyle(prominent: false))
                }

                qualityControls

                Text(streamManager.statusText)
                    .font(.footnote)
                    .foregroundColor(Theme.textSecondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityLabel("Stream status: \(streamManager.statusText)")
            }
            .padding(20)
            .frame(maxWidth: 560)
            .frame(maxWidth: .infinity)
            .reportHeight(to: $deckContentHeight)
        }
    }

    private var linkStatus: LinkStatus {
        if streamManager.isConnected { return .connected }
        if streamManager.isWaitingForUSB { return .waitingForUSB }
        if streamManager.isConnecting { return .connecting }
        guard target != nil else { return .idle }
        if attemptPending { return cameraController.isSessionRunning ? .connecting : .waitingForCamera }
        return hadLink ? .lost : .failed
    }

    private var canReconnect: Bool {
        linkStatus == .lost || linkStatus == .failed
    }

    private var showsConnectActions: Bool {
        switch linkStatus {
        case .idle, .waitingForCamera: return true
        case .waitingForUSB, .connecting: return false
        case .connected, .lost, .failed: return showAllConnections
        }
    }

    private var isUSBTarget: Bool {
        target?.isUSB ?? false
    }

    private func linkSummary(isLandscape: Bool) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 10) {
                Circle()
                    .fill(linkStatus.color)
                    .frame(width: 10, height: 10)
                Text(linkStatus.title)
                    .font(.title3.weight(.semibold))
                    .foregroundColor(Theme.textPrimary)
            }
            Text(linkDetail(isLandscape: isLandscape))
                .font(.subheadline)
                .foregroundColor(Theme.textSecondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }

    private func linkDetail(isLandscape: Bool) -> String {
        let name = target?.name ?? "your computer"
        switch linkStatus {
        case .idle:
            return "Open PhoneCam on your computer, then connect this phone to it."
        case .waitingForCamera:
            return "Will connect to \(name) once the camera is running."
        case .waitingForUSB:
            return "Keep PhoneCam open on this \(deviceName) and follow these steps."
        case .connecting:
            return "Trying \(name)."
        case .connected:
            // Frames leave in landscape, so a phone held upright sends a sideways picture.
            return isLandscape
                ? "Linked to \(name)."
                : "Linked to \(name). Hold the phone sideways, top edge to the left, for an upright picture."
        case .lost where isUSBTarget:
            return "The USB link closed. Check the cable, then reconnect."
        case .lost:
            return "The link to \(name) closed. Check that its receiver is running, then reconnect."
        case .failed where isUSBTarget:
            return "Your computer didn’t connect over USB. Check each step, then try again."
        case .failed:
            return "No answer from \(name). Check that its receiver is running, both devices are on the same network, and Local Network is on for PhoneCam in Settings."
        }
    }

    private var deviceName: String {
        UIDevice.current.userInterfaceIdiom == .pad ? "iPad" : "iPhone"
    }

    private var usbSteps: some View {
        VStack(alignment: .leading, spacing: 10) {
            usbStep(1, "Plug this \(deviceName) into your computer with a data cable.")
            usbStep(2, "Unlock it. If it asks whether to trust the computer, tap Trust.")
            usbStep(3, "In PhoneCam on your computer, choose iPhone USB.")
            Text("You don’t need Developer Mode.")
                .font(.footnote)
                .foregroundColor(Theme.textSecondary)
        }
    }

    private func usbStep(_ number: Int, _ text: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text("\(number)")
                .font(.subheadline.weight(.semibold).monospacedDigit())
                .foregroundColor(Theme.mint)
            Text(text)
                .font(.subheadline)
                .foregroundColor(Theme.textPrimary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }

    private var connectActions: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button(action: scanQrCode) {
                Label("Scan QR Code", systemImage: "qrcode.viewfinder")
            }
            .buttonStyle(DeckButtonStyle(prominent: true))
            .disabled(scanWhenCameraStops)

            if dynamicTypeSize.isAccessibilitySize {
                VStack(spacing: 8) { secondaryConnectActions }
            } else {
                HStack(spacing: 8) { secondaryConnectActions }
                    .fixedSize(horizontal: false, vertical: true)
            }

            if didSearch && !streamManager.isDiscovering && streamManager.discoveredDesktops.isEmpty {
                Text("No computers found. Check that both devices are on the same network, or scan the QR code.")
                    .font(.subheadline)
                    .foregroundColor(Theme.textSecondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.top, 4)
            }

            ForEach(streamManager.discoveredDesktops) { desktop in
                desktopRow(desktop)
            }
        }
    }

    @ViewBuilder
    private var secondaryConnectActions: some View {
        Button(streamManager.isDiscovering ? "Searching…" : "Find on Wi-Fi") {
            didSearch = true
            streamManager.discoverDesktops()
        }
        .buttonStyle(DeckButtonStyle(prominent: false, sharesRow: true))
        .disabled(streamManager.isDiscovering)

        Button("Connect via USB") {
            connect(to: .usb)
        }
        .buttonStyle(DeckButtonStyle(prominent: false, sharesRow: true))
    }

    private func desktopRow(_ desktop: StreamManager.DesktopEndpoint) -> some View {
        Button {
            connect(to: .desktop(desktop))
        } label: {
            HStack(spacing: 12) {
                Image(systemName: "desktopcomputer")
                    .foregroundColor(Theme.textPrimary)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    Text(desktop.name)
                        .font(.body.weight(.medium))
                        .foregroundColor(Theme.textPrimary)
                    Text("\(desktop.host), port \(String(desktop.port))")
                        .font(.footnote.monospacedDigit())
                        .foregroundColor(Theme.textSecondary)
                }
                .multilineTextAlignment(.leading)
                Spacer(minLength: 8)
                Image(systemName: "chevron.right")
                    .font(.footnote.weight(.semibold))
                    .foregroundColor(Theme.textSecondary)
                    .accessibilityHidden(true)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .frame(maxWidth: .infinity, minHeight: 56)
            .background(Theme.raised, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
        .accessibilityHint("Connects to this computer")
    }

    // MARK: Quality

    @ViewBuilder
    private var qualityControls: some View {
        Group {
            if dynamicTypeSize.isAccessibilitySize {
                VStack(spacing: 8) { qualityMenus }
            } else {
                HStack(spacing: 8) { qualityMenus }
            }
        }
        .disabled(linkStatus == .connecting || linkStatus == .waitingForUSB)
    }

    @ViewBuilder
    private var qualityMenus: some View {
        QualityMenu(title: "Resolution", value: streamManager.selectedResolution.rawValue) {
            Picker(
                "Resolution",
                selection: Binding(
                    get: { streamManager.selectedResolution },
                    set: { streamManager.setResolution($0) }
                )
            ) {
                ForEach(CaptureResolution.allCases) { resolution in
                    Text(resolution.rawValue).tag(resolution)
                }
            }
        }

        QualityMenu(title: "Frame rate", value: "\(streamManager.selectedFps) fps") {
            Picker(
                "Frame rate",
                selection: Binding(
                    get: { streamManager.selectedFps },
                    set: { streamManager.setFrameRate($0) }
                )
            ) {
                Text("15 fps").tag(Int32(15))
                Text("30 fps").tag(Int32(30))
                Text("60 fps").tag(Int32(60))
            }
        }

        QualityMenu(title: "Codec", value: streamManager.selectedCodec == .hevc ? "HEVC" : "H.264") {
            Picker(
                "Codec",
                selection: Binding(
                    get: { streamManager.selectedCodec },
                    set: { streamManager.setCodec($0) }
                )
            ) {
                Text("H.264").tag(VideoCodec.h264)
                Text("HEVC").tag(VideoCodec.hevc)
            }
        }
    }

    // MARK: Actions

    private func connect(to next: LinkTarget) {
        if isUSBTarget, !next.isUSB {
            streamManager.cancelUSB()
        }
        target = next
        hadLink = false
        attemptPending = true
        showAllConnections = false
        attempt += 1

        switch next {
        case .desktop(let desktop):
            streamManager.connect(to: desktop)
        case .code(let uri, _):
            if !streamManager.connectUsingQrUri(uri) {
                attemptPending = false
            }
        case .usb:
            streamManager.connectUSB()
        }

        // The stream manager ignores requests while it is changing cameras or formats.
        let current = attempt
        Task {
            try? await Task.sleep(nanoseconds: 12_000_000_000)
            if current == attempt, !streamManager.isConnecting, !streamManager.isWaitingForUSB,
               cameraController.isSessionRunning {
                attemptPending = false
            }
        }
    }

    private func endConnection() {
        showAllConnections = false
        target = nil
        hadLink = false
        attemptPending = false
        attempt += 1
        streamManager.disconnect()
    }

    private func watchForStall() async {
        cameraStalled = false
        guard !cameraController.isSessionRunning else { return }
        try? await Task.sleep(nanoseconds: 6_000_000_000)
        if !Task.isCancelled {
            cameraStalled = true
        }
    }

    private func resumeCamera() {
        if let target, attemptPending, !streamManager.isConnecting, !streamManager.isWaitingForUSB {
            connect(to: target)
        } else {
            streamManager.startStreaming()
        }
    }

    private func restartCamera() {
        let previous = target
        streamManager.stopStreaming()
        if let previous {
            connect(to: previous)
        } else {
            streamManager.startStreaming()
        }
    }

    private func scanQrCode() {
        // Two capture sessions cannot share the camera, so this one stops before the scanner opens.
        if cameraController.isSessionRunning {
            scanWhenCameraStops = true
            cameraController.stopSession()
        } else {
            isShowingQrScanner = true
        }
    }

    private func finishScanning() {
        cameraController.startSession()
        if let uri = scannedUri {
            scannedUri = nil
            connect(to: .code(uri: uri, name: Self.desktopName(in: uri)))
        } else {
            resumeCamera()
        }
    }

    private static func desktopName(in uri: String) -> String {
        let name = URLComponents(string: uri)?.queryItems?.first { $0.name == "name" }?.value
        guard let name, !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            return "your computer"
        }
        return name
    }
}

struct ContentView_Previews: PreviewProvider {
    static var previews: some View {
        let cameraController = CameraController()
        let streamManager = StreamManager(cameraController: cameraController)
        ContentView(cameraController: cameraController, streamManager: streamManager)
            .preferredColorScheme(.dark)
    }
}

private struct ContentHeightKey: PreferenceKey {
    static let defaultValue: CGFloat = 0

    static func reduce(value: inout CGFloat, nextValue: () -> CGFloat) {
        value = max(value, nextValue())
    }
}

extension View {
    func reportHeight(to height: Binding<CGFloat>) -> some View {
        background(
            GeometryReader { proxy in
                Color.clear.preference(key: ContentHeightKey.self, value: proxy.size.height)
            }
        )
        .onPreferenceChange(ContentHeightKey.self) { height.wrappedValue = $0 }
    }
}

private struct QualityMenu<Options: View>: View {
    let title: String
    let value: String
    @ViewBuilder let options: () -> Options

    @Environment(\.isEnabled) private var isEnabled

    var body: some View {
        Menu {
            options()
        } label: {
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(.caption)
                    .foregroundColor(Theme.textSecondary)
                HStack(spacing: 4) {
                    Text(value)
                        .font(.subheadline.weight(.semibold).monospacedDigit())
                        .foregroundColor(isEnabled ? Theme.textPrimary : Theme.textSecondary)
                    Spacer(minLength: 0)
                    Image(systemName: "chevron.up.chevron.down")
                        .font(.caption2.weight(.semibold))
                        .foregroundColor(Theme.textSecondary)
                }
            }
            .lineLimit(1)
            .minimumScaleFactor(0.8)
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .frame(maxWidth: .infinity, minHeight: 52, alignment: .leading)
            .background(Theme.raised, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
        .accessibilityLabel(title)
        .accessibilityValue(value)
    }
}

struct OpenSettingsButton: View {
    let prominent: Bool

    @Environment(\.openURL) private var openURL

    var body: some View {
        Button("Open Settings") {
            if let url = URL(string: UIApplication.openSettingsURLString) {
                openURL(url)
            }
        }
        .buttonStyle(DeckButtonStyle(prominent: prominent, fillsWidth: false))
    }
}

enum Theme {
    static let ink = Color(red: 16 / 255, green: 20 / 255, blue: 21 / 255)
    static let surface = Color(red: 24 / 255, green: 29 / 255, blue: 30 / 255)
    static let raised = Color(red: 36 / 255, green: 43 / 255, blue: 44 / 255)
    static let textPrimary = Color(red: 237 / 255, green: 242 / 255, blue: 240 / 255)
    static let textSecondary = Color(red: 165 / 255, green: 177 / 255, blue: 174 / 255)
    static let mint = Color(red: 164 / 255, green: 230 / 255, blue: 201 / 255)
    static let onMint = Color(red: 12 / 255, green: 31 / 255, blue: 23 / 255)
    static let amber = Color(red: 241 / 255, green: 197 / 255, blue: 127 / 255)
    static let coral = Color(red: 255 / 255, green: 164 / 255, blue: 148 / 255)
    static let brandBlades = Color(red: 239 / 255, green: 244 / 255, blue: 242 / 255)
    static let brandLink = Color(red: 143 / 255, green: 227 / 255, blue: 192 / 255)
}

struct DeckButtonStyle: ButtonStyle {
    let prominent: Bool
    var fillsWidth = true
    /// Trims side padding and matches the height of a neighbouring button.
    var sharesRow = false

    func makeBody(configuration: Configuration) -> some View {
        Surface(configuration: configuration, prominent: prominent, fillsWidth: fillsWidth, sharesRow: sharesRow)
    }

    private struct Surface: View {
        let configuration: ButtonStyleConfiguration
        let prominent: Bool
        let fillsWidth: Bool
        let sharesRow: Bool

        @Environment(\.isEnabled) private var isEnabled

        private var highlighted: Bool { prominent && isEnabled }

        private var textColor: Color {
            if highlighted { return Theme.onMint }
            return isEnabled ? Theme.textPrimary : Theme.textSecondary
        }

        var body: some View {
            configuration.label
                .font(.body.weight(.semibold))
                .foregroundColor(textColor)
                .multilineTextAlignment(.center)
                .padding(.horizontal, sharesRow ? 8 : 16)
                .padding(.vertical, 12)
                .frame(maxWidth: fillsWidth ? .infinity : nil, minHeight: 50, maxHeight: sharesRow ? .infinity : nil)
                .background(
                    highlighted ? Theme.mint : Theme.raised,
                    in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                )
                .opacity(configuration.isPressed ? 0.75 : 1)
        }
    }
}

/// Five aperture blades, with a connection point where the sixth would be.
struct BrandMark: View {
    var body: some View {
        ZStack {
            Blades().fill(Theme.brandBlades)
            LinkPoint().fill(Theme.brandLink)
        }
        .aspectRatio(1, contentMode: .fit)
    }

    private struct Blades: Shape {
        private static let radius: CGFloat = 9.2
        private static let blades: [(tip: CGPoint, start: CGPoint, end: CGPoint)] = [
            (CGPoint(x: 15.50, y: 9.52), CGPoint(x: 21.04, y: 10.28), CGPoint(x: 18.97, y: 18.01)),
            (CGPoint(x: 15.89, y: 13.79), CGPoint(x: 18.01, y: 18.97), CGPoint(x: 10.28, y: 21.04)),
            (CGPoint(x: 12.39, y: 16.27), CGPoint(x: 8.97, y: 20.69), CGPoint(x: 3.31, y: 15.03)),
            (CGPoint(x: 8.50, y: 14.48), CGPoint(x: 2.96, y: 13.72), CGPoint(x: 5.03, y: 5.99)),
            (CGPoint(x: 8.11, y: 10.21), CGPoint(x: 5.99, y: 5.03), CGPoint(x: 13.72, y: 2.96)),
        ]

        func path(in rect: CGRect) -> Path {
            let scale = min(rect.width, rect.height) / 24
            let center = CGPoint(x: rect.minX + 12 * scale, y: rect.minY + 12 * scale)

            func place(_ point: CGPoint) -> CGPoint {
                CGPoint(x: rect.minX + point.x * scale, y: rect.minY + point.y * scale)
            }

            func angle(_ point: CGPoint) -> Angle {
                .radians(Double(atan2(point.y - 12, point.x - 12)))
            }

            var path = Path()
            for blade in Self.blades {
                path.move(to: place(blade.tip))
                path.addLine(to: place(blade.start))
                path.addArc(
                    center: center,
                    radius: Self.radius * scale,
                    startAngle: angle(blade.start),
                    endAngle: angle(blade.end),
                    clockwise: false
                )
                path.closeSubpath()
            }
            return path
        }
    }

    private struct LinkPoint: Shape {
        func path(in rect: CGRect) -> Path {
            let scale = min(rect.width, rect.height) / 24
            return Path(
                ellipseIn: CGRect(
                    x: rect.minX + 14.7 * scale,
                    y: rect.minY + 3.8 * scale,
                    width: 5.5 * scale,
                    height: 5.5 * scale
                )
            )
        }
    }
}

/// Changes whenever the session may have rebuilt the preview connection.
struct PreviewRevision: Equatable {
    var running = false
    var front = false
}

struct CameraPreview: UIViewRepresentable {
    let session: AVCaptureSession
    let gravity: AVLayerVideoGravity
    var revision = PreviewRevision()

    func makeUIView(context: Context) -> PreviewView {
        let view = PreviewView()
        view.previewLayer.videoGravity = gravity
        view.previewLayer.session = session
        return view
    }

    func updateUIView(_ uiView: PreviewView, context: Context) {
        uiView.setNeedsLayout()
    }

    static func dismantleUIView(_ uiView: PreviewView, coordinator: ()) {
        uiView.previewLayer.session = nil
    }

    final class PreviewView: UIView {
        override class var layerClass: AnyClass {
            AVCaptureVideoPreviewLayer.self
        }

        var previewLayer: AVCaptureVideoPreviewLayer {
            layer as! AVCaptureVideoPreviewLayer
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            // A rebuilt connection starts in portrait, so match the interface on every pass.
            guard
                let connection = previewLayer.connection,
                connection.isVideoOrientationSupported,
                let interface = window?.windowScene?.interfaceOrientation,
                let orientation = AVCaptureVideoOrientation(rawValue: interface.rawValue)
            else {
                return
            }
            connection.videoOrientation = orientation
        }
    }
}
