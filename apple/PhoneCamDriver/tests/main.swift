import Foundation

func packet(width: UInt32, height: UInt32, fill: UInt8) -> [UInt8] {
    var bytes = [UInt8]()
    withUnsafeBytes(of: width.littleEndian) { bytes.append(contentsOf: $0) }
    withUnsafeBytes(of: height.littleEndian) { bytes.append(contentsOf: $0) }
    bytes.append(contentsOf: repeatElement(fill, count: 8 + Int(width * height) * 3 / 2))
    return bytes
}

var reader = FramePacketReader()
let first = packet(width: 640, height: 480, fill: 1)
let second = packet(width: 1280, height: 720, fill: 0xff)
reader.append(first.prefix(7))
let partial = try reader.nextPacket()
precondition(partial == nil)
reader.append(first.dropFirst(7))
reader.append(second.prefix(11))
let a = try reader.nextPacket()!
precondition(a.width == 640 && a.height == 480 && a.timestampNanoseconds == 0x0101010101010101)
precondition(a.payload.count == 460800 && a.payload.last == 1)
reader.append(second.dropFirst(11))
let b = try reader.nextPacket()!
precondition(b.width == 1280 && b.height == 720 && b.timestampNanoseconds == UInt64.max)
precondition(b.payload.count == 1382400 && b.payload.first == 0xff)
reader.append(Array(repeating: 0, count: 16)[...])
do {
    _ = try reader.nextPacket()
    fatalError("accepted an invalid header")
} catch FramePacketReader.PacketError.unsupportedDimensions {}
