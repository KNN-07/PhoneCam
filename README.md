<p align="center">
  <img src="docs/assets/phonecam.svg" alt="" width="88" height="88">
</p>
<h1 align="center">PhoneCam</h1>
<p align="center"><strong>Turn your phone into a webcam.</strong><br>
Pair over Wi-Fi or USB. Preview the shot on Linux, macOS, or Windows.</p>

<p align="center">
  <a href="https://github.com/KNN-07/PhoneCam/actions/workflows/ci.yml"><img src="https://github.com/KNN-07/PhoneCam/actions/workflows/ci.yml/badge.svg" alt="Build and test"></a>
  <a href="docs/release-status.md"><img src="https://img.shields.io/badge/Developer_preview-20392f?style=flat&amp;labelColor=101415" alt="Developer preview"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache_2.0-a4e6c9?labelColor=181d1e" alt="Apache 2.0 license"></a>
</p>
<p align="center">
  <a href="docs/getting-started.md"><strong>Build PhoneCam</strong></a> &nbsp;·&nbsp;
  <a href="#connect-your-camera">Pair your phone</a> &nbsp;·&nbsp;
  <a href="#platform-support">Platform support</a> &nbsp;·&nbsp;
  <a href="docs/release-status.md">Test results</a>
</p>

<p align="center">
  <a href="docs/assets/desktop-connected.png"><img src="docs/assets/desktop-connected.png" width="860" alt="PhoneCam desktop with the live preview, camera switcher, stream settings, and USB options"></a><br>
  <sub>Desktop preview with a generated sample portrait and simulated connection data.</sub>
</p>

PhoneCam sends video directly from your phone to your computer. Frame the shot on the phone, then switch cameras or adjust the stream from your desk. No account or cloud relay is required.

**Developer preview** · Build from source to try the live preview. To use PhoneCam in another app, [set up a virtual camera](docs/getting-started.md#prepare-your-computer). Signed installers and physical USB testing are still in progress.

## Connect your camera

![PhoneCam on desktop showing a pairing code and stream controls, beside the Android camera preview and connection options](docs/assets/pairing.png)

<p align="center"><sub>The Android emulator supplies the checkerboard camera feed. The desktop screenshot uses a sample address. Scan the code on your own computer to connect.</sub></p>

1. **Open PhoneCam on your computer and phone.** Grant camera access on the phone. Video stays on the phone until you choose a connection.
2. **Pair using one of the options below.** The desktop shows a live view as soon as it receives video.
3. **Frame the shot.** For calls and recording, choose **PhoneCam** in your video app. If you see **Preview only**, click it for setup details.

| Connection | How to pair |
| --- | --- |
| **Wi-Fi** | Join the same network. Scan the desktop code in PhoneCam or choose the computer from the phone’s list. |
| **[Android USB](docs/getting-started.md#android-over-usb)** | Plug in and unlock the phone. Choose **Android USB** on the computer, tap **Connect via USB** on the phone, and allow accessory access. |
| **[iPhone USB](docs/getting-started.md#iphone-over-usb)** | Plug in, unlock, and tap **Trust** if prompted. Tap **Connect via USB** on the phone, then choose **iPhone USB** on the computer. |

Direct USB pairing uses Android accessory mode or the iPhone USB service. It needs neither tethering nor phone developer settings. The [ADB fallback](docs/getting-started.md#optional-android-adb-fallback) needs USB debugging. Running a development build from Xcode also has [separate installation requirements](docs/getting-started.md#iphone).

Use Wi-Fi on a trusted local network. This preview sends video over unencrypted TCP and does not authenticate devices. The QR code carries the receiver address and port.

## Adjust the shot from your desk

Start with **720p at 30 fps**. The desktop shows the active stream settings and limits your choices to profiles shared by the phone and camera output. Your video app can also determine the output size and frame rate.

- **Camera** · Switch between front and rear cameras without moving the phone.
- **Picture** · Choose 480p, 720p, 1080p, 1440p, or 4K at 15, 30, or 60 fps.
- **Codec** · Pick H.264 or HEVC Main. Auto prefers HEVC and can fall back to H.264 at the same resolution and frame rate.
- **Preview** · Hide the desktop picture while the virtual camera continues streaming. Choose **Disconnect phone** to end the stream.

## Platform support

| Device | Connection or output | Setup |
| --- | --- | --- |
| Android 8+ | Wi-Fi, Android USB, optional ADB | [Build the APK](docs/getting-started.md#android) |
| iPhone with iOS 15+ | Wi-Fi, iPhone USB | [Build in Xcode](docs/getting-started.md#iphone) |
| Linux | V4L2 loopback | [Load a virtual camera](docs/getting-started.md#linux) |
| macOS 12.3+ | Core Media I/O camera extension | [Sign and activate the extension](apple/PhoneCamDriver/README.md#installation) |
| Windows | DirectShow source filter | [Build and register the filter](docs/getting-started.md#windows) |

PhoneCam currently carries video only. Select your microphone separately in your video app.

## Development

The [mobile apps](docs/getting-started.md#build-the-phone-app) capture and encode video. A shared [Rust core](rust/phonecam-mobile-core) handles [discovery](rust/phonecam-discovery), [transport](rust/phonecam-transport), and the [wire protocol](rust/phonecam-protocol). The [desktop receiver](rust/phonecam-desktop) decodes frames for the native camera output.

[Local checks](docs/getting-started.md#run-the-checks) · [CI workflow](.github/workflows/ci.yml) · [Release status](docs/release-status.md) · [Apache 2.0 license](LICENSE)
