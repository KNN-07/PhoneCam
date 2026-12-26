import CoreMedia
import CoreMediaIO
import Foundation
import os.log

final class PhoneCamStreamSource: NSObject, CMIOExtensionStreamSource {
    private(set) var stream: CMIOExtensionStream!
    let clientQueue: DispatchQueue

    private let logger = Logger(
        subsystem: "com.phonecam.driver.cameraextension",
        category: "Stream"
    )

    private let device: CMIOExtensionDevice
    private let streamFormats: [CMIOExtensionStreamFormat]

    init(
        localizedName: String,
        streamID: UUID,
        streamFormats: [CMIOExtensionStreamFormat],
        device: CMIOExtensionDevice,
        clientQueue: DispatchQueue = DispatchQueue(
            label: "com.phonecam.driver.cameraextension.streamsource",
            qos: .userInitiated
        )
    ) {
        self.device = device
        precondition(!streamFormats.isEmpty, "PhoneCam must expose at least one stream format")
        self.streamFormats = streamFormats
        self.clientQueue = clientQueue

        super.init()

        stream = CMIOExtensionStream(
            localizedName: localizedName,
            streamID: streamID,
            direction: .source,
            clockType: .hostTime,
            source: self
        )
    }

    var formats: [CMIOExtensionStreamFormat] {
        streamFormats
    }

    var availableProperties: Set<CMIOExtensionProperty> {
        [.streamActiveFormatIndex, .streamFrameDuration]
    }

    func streamProperties(
        forProperties properties: Set<CMIOExtensionProperty>
    ) throws -> CMIOExtensionStreamProperties {
        guard let source = device.source as? PhoneCamDeviceSource else {
            throw Self.invalidConfiguration()
        }
        let configuration = source.streamConfiguration()
        let streamProperties = CMIOExtensionStreamProperties(dictionary: [:])
        if properties.contains(.streamActiveFormatIndex) {
            streamProperties.activeFormatIndex = configuration.index
        }
        if properties.contains(.streamFrameDuration) {
            streamProperties.frameDuration = configuration.duration
        }
        return streamProperties
    }

    func setStreamProperties(_ streamProperties: CMIOExtensionStreamProperties) throws {
        guard let source = device.source as? PhoneCamDeviceSource else {
            throw Self.invalidConfiguration()
        }
        let index = streamProperties.activeFormatIndex
        let duration = streamProperties.frameDuration
        if let index, !streamFormats.indices.contains(index) {
            throw Self.invalidConfiguration()
        }
        if let duration {
            guard duration.isValid, !duration.isIndefinite,
                  Self.supportedFrameDurations.contains(where: { CMTimeCompare($0, duration) == 0 })
            else { throw Self.invalidConfiguration() }
        }
        // Both values must be valid before changing either or emitting PCFM.
        source.setStreamConfiguration(index: index, duration: duration)
    }

    private static func invalidConfiguration() -> NSError {
        NSError(domain: NSOSStatusErrorDomain, code: Int(kCMIOHardwareIllegalOperationError))
    }

    func authorizedToStartStream(for client: CMIOExtensionClient) -> Bool {
        _ = client
        return true
    }

    func startStream() throws {
        guard let deviceSource = device.source as? PhoneCamDeviceSource else {
            fatalError("Unexpected stream owner for PhoneCam stream")
        }

        deviceSource.startStreaming()
    }

    func stopStream() throws {
        guard let deviceSource = device.source as? PhoneCamDeviceSource else {
            fatalError("Unexpected stream owner for PhoneCam stream")
        }

        deviceSource.stopStreaming()
    }
    private static let supportedFrameDurations = [15, 30, 60].map {
        CMTime(value: 1, timescale: Int32($0))
    }

}
