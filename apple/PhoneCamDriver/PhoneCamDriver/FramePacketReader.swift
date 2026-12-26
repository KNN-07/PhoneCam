import Foundation

struct NV12FramePacket {
    let width: Int
    let height: Int
    let timestampNanoseconds: UInt64
    let payload: Data
}

struct FramePacketReader {
    enum PacketError: Error { case unsupportedDimensions }

    private var pending = Data()

    mutating func append(_ bytes: ArraySlice<UInt8>) {
        pending.append(contentsOf: bytes)
    }

    mutating func nextPacket() throws -> NV12FramePacket? {
        guard pending.count >= 16 else { return nil }
        // Data.removeFirst advances startIndex, including on a partial next header.
        let start = pending.startIndex
        let width = Int(readUInt32(at: start))
        let height = Int(readUInt32(at: start + 4))
        guard let size = Self.nv12PayloadSize(width: width, height: height) else {
            // There is no resynchronization marker, so discard the connection.
            throw PacketError.unsupportedDimensions
        }
        guard pending.count >= 16 + size else { return nil }

        let timestamp = UInt64(readUInt32(at: start + 8)) | (UInt64(readUInt32(at: start + 12)) << 32)
        let payload = pending[(start + 16)..<(start + 16 + size)]
        pending.removeFirst(16 + size)
        return NV12FramePacket(width: width, height: height, timestampNanoseconds: timestamp, payload: payload)
    }

    private func readUInt32(at offset: Int) -> UInt32 {
        UInt32(pending[offset])
            | (UInt32(pending[offset + 1]) << 8)
            | (UInt32(pending[offset + 2]) << 16)
            | (UInt32(pending[offset + 3]) << 24)
    }

    private static let legalDimensions: Set<FrameDimensions> = [
        FrameDimensions(width: 640, height: 480),
        FrameDimensions(width: 1280, height: 720),
        FrameDimensions(width: 1920, height: 1080),
        FrameDimensions(width: 2560, height: 1440),
        FrameDimensions(width: 3840, height: 2160),
    ]

    private static func nv12PayloadSize(width: Int, height: Int) -> Int? {
        guard
            width % 2 == 0,
            height % 2 == 0,
            legalDimensions.contains(FrameDimensions(width: width, height: height))
        else { return nil }
        let lumaSamples = Int64(width) * Int64(height)
        let totalSamples = lumaSamples + lumaSamples / 2
        guard
            totalSamples > 0,
            totalSamples <= 12_441_600,
            totalSamples <= Int64(Int.max)
        else { return nil }
        return Int(totalSamples)
    }
}

private struct FrameDimensions: Hashable {
    let width: Int
    let height: Int
}
