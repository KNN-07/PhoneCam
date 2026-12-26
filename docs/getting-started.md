# Build and run PhoneCam

[Back to PhoneCam](../README.md) · [Release status](release-status.md)

Use the same source revision for both apps. You need a stable Rust toolchain with rustup, Node.js 22, npm, and the [Tauri desktop prerequisites](https://v2.tauri.app/start/prerequisites/) for your system.

```bash
git clone https://github.com/KNN-07/PhoneCam.git
cd PhoneCam
```

Commands below start at the repository root unless noted. For a live preview, go straight to [running the desktop app](#run-the-desktop-app) and [building the phone app](#build-the-phone-app). To send video into another app, set up the native camera output below.

## Prepare your computer

### Linux

Install the V4L2 development headers and the `v4l2loopback` module for your running kernel. On Debian or Ubuntu, the relevant packages are `libv4l-dev` and `v4l2loopback-dkms`. Choose a free video device number. This example uses 10.

```bash
sudo modprobe v4l2loopback devices=1 video_nr=10 card_label=PhoneCam exclusive_caps=1
export PHONECAM_V4L2_DEVICE=/dev/video10
```

Keep the same terminal for the desktop build. If the module is already loaded, point the environment variable at an existing writable loopback device. Without that variable, PhoneCam looks for a writable V4L2 loopback output. Start the phone stream before opening the camera picker in your video app.

### macOS

Use Xcode to build the [camera extension](../apple/PhoneCamDriver/README.md). The containing app and extension need signing and the same `group.com.phonecam.shared` App Group. A signed host must embed the system extension, run from Applications, and request activation. Approve the extension in System Settings.

The source bundle does not automate embedding or activation. An unsigned CI build verifies compilation only.

### Windows

Use the x64 Native Tools Command Prompt for Visual Studio 2022 with CMake and Ninja. Build and test the DirectShow filter.

```powershell
cmake -S windows/PhoneCamDriver -B build/windows-driver -G Ninja -DCMAKE_BUILD_TYPE=Release
cmake --build build/windows-driver
ctest --test-dir build/windows-driver --output-on-failure
```

Move `PhoneCamDriver.dll` to a permanent location and follow the [registration steps](../windows/PhoneCamDriver/README.md#installation) from an elevated terminal. Open **PhoneCam** in a compatible DirectShow video app first. The filter creates its named pipe when that app starts the camera. If the receiver already shows **Preview only**, restart the receiver after the video app opens the camera. To change the native size or rate, stop the camera in the video app, select the new format, then reopen it and restart the receiver.

## Run the desktop app

```bash
cd rust/phonecam-desktop
npm ci
npm run tauri dev
```

The default Wi-Fi receiver listens on TCP port `7878`. Allow local traffic to that port on a trusted network. To use a different port, enter it under **Connection → Advanced** and choose **Wi-Fi**. The new QR code uses that port.

## Build the phone app

### Android

Install JDK 17, Android SDK 34, build tools 34.0.0, and NDK 26.1.10909125. Set `ANDROID_HOME` to your SDK. Gradle uses rustup, cargo-ndk, and UniFFI to prepare the native libraries and Kotlin bindings.

```bash
cd android
./gradlew --no-daemon testDebugUnitTest assembleDebug
```

Install `app/build/outputs/apk/debug/app-debug.apk` on your Android phone. Open PhoneCam, grant camera permission, and tap **Find on Wi-Fi** or **Scan QR code**.

### Android over USB

This is the default cable path. It uses [Android Open Accessory](https://developer.android.com/develop/connectivity/usb/accessory) with the computer acting as the USB host. The phone must support accessory mode. Leave USB debugging and tethering off.

1. Unlock the phone and plug it into the computer with a data cable. Select **File transfer** or **PTP** if the phone is charging only.
2. On the computer, choose **Android USB**. The phone switches to accessory mode and may ask to open PhoneCam.
3. In the phone app, tap **Connect via USB** and allow accessory access. The desktop waits up to a minute for the app after the accessory is ready.

The desktop uses libusb. It needs access to both the original USB device and the accessory that appears after the switch. Linux may require udev permissions for both device IDs. Windows may require a compatible USB driver such as WinUSB. On macOS, close other apps using the phone for photo import. When several phones are attached, set **Advanced → USB device ID** to the Android serial first.

To restart an accessory session, unplug and reconnect the cable, then select **Android USB** again. PhoneCam leaves already active accessories alone.

### Optional Android ADB fallback

If you already use USB debugging, install Android platform tools on the computer and authorize it on the phone. Check that `adb devices` shows the phone as `device`.

On the desktop, choose **Advanced → Use Android ADB**. On the phone, tap **Connect via USB**, then select **Use Android ADB** if accessory mode is unavailable. The fallback maps phone port `7878` to a loopback listener on the chosen desktop port. PhoneCam removes its mapping when the session ends.

### iPhone

Use a Mac with Xcode. Build the Rust libraries and Swift bindings before opening the Xcode project.

```bash
bash ios/build-xcframework.sh
open ios/PhoneCam/PhoneCam.xcodeproj
```

For a physical iPhone, select your team and a unique bundle ID, enable development signing for the app target, and choose the phone as the run destination. The checked-in build settings disable signing for CI. Allow camera and local network access when prompted. [Apple requires Developer Mode for running a development build from Xcode](https://developer.apple.com/documentation/xcode/enabling-developer-mode-on-a-device). TestFlight and App Store installations do not require it. This repository currently distributes source.

For a simulator build and test run, change the destination to a simulator installed in Xcode.

```bash
xcodebuild -project ios/PhoneCam/PhoneCam.xcodeproj -scheme PhoneCam \
  -destination 'platform=iOS Simulator,name=iPhone 16,OS=latest' \
  CODE_SIGNING_ALLOWED=NO test
```

### iPhone over USB

The iPhone app listens on its own loopback port `7878` only while you request a connection. The desktop opens a tunnel through the [usbmuxd service](https://github.com/libimobiledevice/libusbmuxd) and selects USB devices only. Use the system service on macOS, install and start `usbmuxd` on Linux, or install Apple Devices and check Apple Mobile Device Service on Windows.

1. Connect the iPhone with a data cable, unlock it, and choose **Trust** if asked.
2. On the iPhone, tap **Connect via USB**. You can cancel the 40-second wait at any time.
3. On the desktop, choose **iPhone USB**. With multiple devices, set **Advanced → USB device ID** to the iPhone UDID first. The desktop retries for up to 30 seconds.
4. To pair again after unplugging, reconnect the cable and repeat the two USB actions.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Preview only | Click **Preview only** to read the driver error. Set up the camera output for your OS and restart the receiver. |
| Receiver error at launch | Check that another program isn’t using the same port. Choose another under **Advanced**. |
| Computer missing from the phone | Check both devices are on the same network. If multicast discovery is unavailable, scan the QR code. |
| QR pairing fails | Check the address under the code. A VPN or another network adapter can change the primary address. Choose **Refresh code** after switching networks. |
| A setting is dimmed | The current camera, encoder, or video app cannot use that combination. Try 720p, 30 fps, H.264. |
| The phone disconnects | Start the receiver again and reconnect from the phone. |

## Run the checks

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

cd rust/phonecam-desktop
npm ci
npm audit --audit-level=high
npm run build
npx playwright install chromium
npm test
npm run tauri -- build --debug --no-bundle
```

On macOS and Windows add `--exclude phonecam-driver-linux` to the workspace Clippy and test commands. From the desktop directory, use `PHONECAM_SCREENSHOTS=/absolute/output/directory npm test -- screenshots` to render the desktop screens with sample receiver data.

The [build workflow](../.github/workflows/ci.yml) covers the platform builds and tests. The [release workflow](../.github/workflows/release.yml) runs the same gate for version tags and produces draft pre-releases.

### Check a phone connection

With the desktop app closed, run the manual preview test from the repository root. Select one receiver explicitly with `PHONECAM_TEST_RECEIVER`. Supported values are `wifi`, `usb`, `ios`, and `adb`. Append a colon and a device ID for a particular USB phone.

```bash
PHONECAM_TEST_RECEIVER=wifi cargo test -p phonecam-desktop --locked phone_to_desktop_preview -- --ignored --nocapture
```

Connect from the phone while the test runs. It checks for a decoded JPEG preview, stops the receiver, and verifies the preview has cleared.
