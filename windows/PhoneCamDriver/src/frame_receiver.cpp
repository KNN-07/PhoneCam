#include "frame_receiver.h"
#include "stream_formats.h"

#include <algorithm>
#include <array>
#include <chrono>
#include <cstring>
#include <utility>

#if defined(_WIN32)
#include <windows.h>
#endif

namespace {

constexpr std::size_t kReadBufferSize = 64 * 1024;
inline std::uint32_t ReadUInt32LE(const std::uint8_t* data) {
    return static_cast<std::uint32_t>(data[0]) | (static_cast<std::uint32_t>(data[1]) << 8) |
           (static_cast<std::uint32_t>(data[2]) << 16) | (static_cast<std::uint32_t>(data[3]) << 24);
}

inline std::uint64_t ReadUInt64LE(const std::uint8_t* data) {
    return static_cast<std::uint64_t>(data[0]) | (static_cast<std::uint64_t>(data[1]) << 8) |
           (static_cast<std::uint64_t>(data[2]) << 16) | (static_cast<std::uint64_t>(data[3]) << 24) |
           (static_cast<std::uint64_t>(data[4]) << 32) | (static_cast<std::uint64_t>(data[5]) << 40) |
           (static_cast<std::uint64_t>(data[6]) << 48) | (static_cast<std::uint64_t>(data[7]) << 56);
}

}

FrameReceiver::FrameReceiver() : running_(false) {}

FrameReceiver::~FrameReceiver() {
    Stop();
}

HRESULT FrameReceiver::Start() {
    if (running_.exchange(true)) {
        return S_FALSE;
    }

    try {
        receiver_thread_ = std::thread(&FrameReceiver::ReceiverLoop, this);
    } catch (...) {
        running_.store(false);
        return static_cast<HRESULT>(0x80004005L);
    }

    return S_OK;
}

void FrameReceiver::Stop() {
    const bool was_running = running_.exchange(false);
    if (!was_running) {
        return;
    }

    if (receiver_thread_.joinable()) {
        receiver_thread_.join();
    }
}


bool FrameReceiver::TryGetLatestFrame(PhoneCamFrame* frame) const {
    if (frame == nullptr) {
        return false;
    }

    std::lock_guard<std::mutex> lock(mutex_);
    if (latest_frame_.payload.empty()) {
        return false;
    }

    *frame = latest_frame_;
    return true;
}

void FrameReceiver::PublishFormat(
    std::uint32_t width,
    std::uint32_t height,
    std::uint8_t fps) {
    std::array<std::uint8_t, 16> event{
        'P', 'C', 'F', 'M',
        static_cast<std::uint8_t>(width),
        static_cast<std::uint8_t>(width >> 8),
        static_cast<std::uint8_t>(width >> 16),
        static_cast<std::uint8_t>(width >> 24),
        static_cast<std::uint8_t>(height),
        static_cast<std::uint8_t>(height >> 8),
        static_cast<std::uint8_t>(height >> 16),
        static_cast<std::uint8_t>(height >> 24),
        fps, 0, 0, 0};
    std::lock_guard<std::mutex> lock(mutex_);
    latest_format_event_ = event;
    has_latest_format_event_ = true;
}

void FrameReceiver::ReceiverLoop() {
#if defined(_WIN32)
    while (running_.load()) {
        HANDLE pipe_handle = CreateNamedPipeW(
            kPipeName,
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            static_cast<DWORD>(latest_format_event_.size()),
            4 * 1024 * 1024,
            250,
            nullptr);
        if (pipe_handle == INVALID_HANDLE_VALUE) {
            std::this_thread::sleep_for(std::chrono::milliseconds(250));
            continue;
        }

        bool connected = false;
        while (running_.load() && !connected) {
            if (ConnectNamedPipe(pipe_handle, nullptr)) {
                connected = true;
                break;
            }

            const DWORD connect_error = GetLastError();
            if (connect_error == ERROR_PIPE_CONNECTED) {
                connected = true;
            } else if (connect_error == ERROR_PIPE_LISTENING) {
                std::this_thread::sleep_for(std::chrono::milliseconds(10));
            } else {
                break;
            }
        }

        if (connected) {
            // A DirectShow connection has one negotiated format for its lifetime.
            // A failed or partial event cannot be recovered on this byte stream.
            bool sent = false;
            {
                std::lock_guard<std::mutex> lock(mutex_);
                DWORD written = 0;
                sent = has_latest_format_event_ &&
                       WriteFile(pipe_handle, latest_format_event_.data(),
                                 static_cast<DWORD>(latest_format_event_.size()), &written, nullptr) &&
                       written == latest_format_event_.size();
            }
            if (sent) ReadFromPipe(pipe_handle);
            {
                std::lock_guard<std::mutex> lock(mutex_);
                latest_frame_ = {};
            }
            DisconnectNamedPipe(pipe_handle);
        }
        CloseHandle(pipe_handle);
    }
#else
    while (running_.load()) {
        std::this_thread::sleep_for(std::chrono::milliseconds(200));
    }
#endif
}

#if defined(_WIN32)
bool FrameReceiver::ReadFromPipe(void* pipe_handle) {
    std::array<std::uint8_t, kReadBufferSize> buffer{};
    FramePacketReader reader;
    auto deliver = [this](PhoneCamFrame&& frame) {
        std::lock_guard<std::mutex> lock(mutex_);
        latest_frame_ = std::move(frame);
    };

    while (running_.load()) {
        DWORD bytes_read = 0;
        const BOOL read_ok = ReadFile(
            pipe_handle,
            buffer.data(),
            static_cast<DWORD>(buffer.size()),
            &bytes_read,
            nullptr);

        if (!read_ok) {
            const DWORD read_error = GetLastError();
            if (read_error == ERROR_BROKEN_PIPE || read_error == ERROR_PIPE_NOT_CONNECTED) {
                return true;
            }
            if (read_error == ERROR_NO_DATA) {
                std::this_thread::sleep_for(std::chrono::milliseconds(1));
                continue;
            }

            return false;
        }

        if (bytes_read == 0) {
            return true;
        }

        if (!reader.Append(buffer.data(), bytes_read, deliver)) return false;
    }

    return true;
}
#endif

bool FramePacketReader::Append(
    const std::uint8_t* data, std::size_t size,
    const std::function<void(PhoneCamFrame&&)>& deliver) {
    while (size > 0) {
        if (header_bytes_ < header_.size()) {
            const auto count = std::min(size, header_.size() - header_bytes_);
            std::memcpy(header_.data() + header_bytes_, data, count);
            header_bytes_ += count;
            data += count;
            size -= count;
            if (header_bytes_ < header_.size()) return true;

            frame_.width = ReadUInt32LE(header_.data());
            frame_.height = ReadUInt32LE(header_.data() + 4);
            frame_.timestamp_ns = ReadUInt64LE(header_.data() + 8);
            // No synchronization marker exists. Disconnect on a malformed header.
            if (!phonecam::IsSupportedDimensions(frame_.width, frame_.height)) return false;
            const auto bytes = phonecam::Nv12Size(frame_.width, frame_.height);
            if (bytes > phonecam::kMaximumNv12Bytes) return false;
            frame_.payload.resize(static_cast<std::size_t>(bytes));
        }

        const auto count = std::min(size, frame_.payload.size() - payload_bytes_);
        std::memcpy(frame_.payload.data() + payload_bytes_, data, count);
        payload_bytes_ += count;
        data += count;
        size -= count;
        if (payload_bytes_ == frame_.payload.size()) {
            deliver(std::move(frame_));
            header_bytes_ = 0;
            payload_bytes_ = 0;
        }
    }
    return true;
}
