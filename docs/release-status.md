# Release status

PhoneCam is a **developer preview** distributed from source. You can pair a phone and use the desktop preview without installing a virtual camera. Sending frames to other applications requires [native output setup](getting-started.md#prepare-your-computer).

## Local verification on 2026-12-26

| Area | Evidence |
| --- | --- |
| Rust | Workspace formatting, Clippy with warnings denied, and 101 automated tests passed. The manual preview test ran separately. |
| Desktop | Production frontend and integrated Linux Tauri debug builds passed. The npm audit reported zero vulnerabilities. |
| Interface | 49 Chromium product tests and seven screenshot cases passed with a simulated Tauri bridge. |
| Android | All 22 JVM tests passed. The debug APK built for arm64-v8a, armeabi-v7a, and x86_64. Lint reported no errors and 20 warnings. |
| Android emulator | Verified camera permission recovery, QR scanner return, rotation, loss of connection, and the explicit ADB fallback. The Rust receiver generated a JPEG preview from 720p H.264. A separate capture run decoded 780 frames across a switch to 480p and the front camera. |
| Direct USB | Mock Android bulk transfers, Android relay tests, simulated usbmuxd replies, and Rust loopback listener tests passed. Physical Android accessory mode and iPhone cable pairing remain unverified. |
| Apple | The Rust core passed a cross-target check for the Apple Silicon iOS simulator. Swift syntax checks, portable profile and packet tests, and the camera extension frame parser ran on Linux. These checks do not compile Apple SDK interfaces. |
| Windows | The DirectShow DLL cross-compiled, three native tests ran under Wine, and a Rust-to-C++ 4K pipe transfer passed. Windows camera registration and application compatibility remain unverified. |

The desktop preview requests the latest decoded frame at up to 10 fps, scaled to at most 640 pixels wide. Camera output keeps its negotiated format. The README screenshots illustrate the interface and do not measure throughput or latency.

## Release checks still needed

- Run the [CI matrix](../.github/workflows/ci.yml) on the final revision. Verify the iOS app and tests with Xcode and the DirectShow build with Visual Studio.
- Test Android Open Accessory and iPhone USB on each desktop OS with developer settings off. Include permission denial, reconnects, multiple devices, and an unplug during video. Use a distribution-signed iOS build for this test.
- Sign, embed, and activate the macOS camera extension. Register the Windows filter and load a Linux V4L2 loopback device.
- Exercise hardware encoders, camera changes, and format negotiation in real video applications. Measure camera-to-consumer latency and frame pacing on Wi-Fi and USB.
- Keep [releases](../.github/workflows/release.yml) as draft pre-releases until the native checks and signed packaging are complete.
