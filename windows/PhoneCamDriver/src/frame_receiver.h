#pragma once

#include <array>
#include <atomic>
#include <cstdint>
#include <functional>
#include <mutex>
#include <thread>
#include <vector>

#if defined(_WIN32)
#include <windows.h>
#else
using HRESULT = long;
constexpr HRESULT S_OK = 0;
constexpr HRESULT S_FALSE = 1;
#endif

struct PhoneCamFrame {
    std::uint32_t width = 0;
    std::uint32_t height = 0;
    std::uint64_t timestamp_ns = 0;
    std::vector<std::uint8_t> payload;
};

// One reader per pipe connection. A partial packet never crosses sessions.
class FramePacketReader {
  public:
    bool Append(const std::uint8_t* data, std::size_t size,
                const std::function<void(PhoneCamFrame&&)>& deliver);

  private:
    std::array<std::uint8_t, 16> header_{};
    std::size_t header_bytes_ = 0;
    std::size_t payload_bytes_ = 0;
    PhoneCamFrame frame_;
};

class FrameReceiver {
  public:
    FrameReceiver();
    ~FrameReceiver();

    HRESULT Start();
    void Stop();

    bool TryGetLatestFrame(PhoneCamFrame* frame) const;
    void PublishFormat(std::uint32_t width, std::uint32_t height, std::uint8_t fps);

  private:
    void ReceiverLoop();
#if defined(_WIN32)
    bool ReadFromPipe(void* pipe_handle);
#endif
    static inline constexpr wchar_t kPipeName[] = LR"(\\.\pipe\PhoneCam)";

    std::atomic<bool> running_;
    std::thread receiver_thread_;

    std::array<std::uint8_t, 16> latest_format_event_{};
    bool has_latest_format_event_ = false;
    mutable std::mutex mutex_;

    PhoneCamFrame latest_frame_;
};
