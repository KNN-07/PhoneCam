#include "frame_receiver.h"
#include "stream_formats.h"

#include <cstdlib>
#include <utility>

namespace {
void Check(bool passed) {
    if (!passed) std::abort();
}

std::vector<std::uint8_t> Packet(std::uint32_t width, std::uint32_t height, std::uint8_t fill) {
    std::vector<std::uint8_t> bytes(16 + phonecam::Nv12Size(width, height), fill);
    for (unsigned i = 0; i < 4; ++i) {
        bytes[i] = static_cast<std::uint8_t>(width >> (i * 8));
        bytes[i + 4] = static_cast<std::uint8_t>(height >> (i * 8));
    }
    return bytes;
}
}

int main() {
    FramePacketReader reader;
    std::vector<PhoneCamFrame> frames;
    auto deliver = [&](PhoneCamFrame&& frame) { frames.push_back(std::move(frame)); };
    auto bytes = Packet(3840, 2160, 0x81);
    const auto next = Packet(640, 480, 0x02);
    bytes.insert(bytes.end(), next.begin(), next.end());

    Check(reader.Append(bytes.data(), 7, deliver));
    Check(reader.Append(bytes.data() + 7, phonecam::kMaximumNv12Bytes, deliver));
    Check(frames.empty());
    // Complete a maximum-size frame and read part of the next header together.
    const auto split = 7 + phonecam::kMaximumNv12Bytes;
    Check(reader.Append(bytes.data() + split, 20, deliver));
    Check(frames.size() == 1 && frames[0].width == 3840 && frames[0].height == 2160);
    Check(frames[0].timestamp_ns == 0x8181818181818181ULL);
    Check(frames[0].payload.size() == phonecam::kMaximumNv12Bytes);
    Check(frames[0].payload.back() == 0x81);
    Check(reader.Append(bytes.data() + split + 20, bytes.size() - split - 20, deliver));
    Check(frames.size() == 2 && frames[1].width == 640 && frames[1].height == 480);
    Check(frames[1].payload.size() == next.size() - 16 && frames[1].payload.front() == 2);

    std::array<std::uint8_t, 16> invalid{};
    Check(!reader.Append(invalid.data(), invalid.size(), deliver));
    Check(frames.size() == 2);
}
