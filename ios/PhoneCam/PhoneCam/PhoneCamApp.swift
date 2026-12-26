import SwiftUI

@main
struct PhoneCamApp: App {
    @StateObject private var cameraController: CameraController
    @StateObject private var streamManager: StreamManager

    init() {
        let cameraController = CameraController()
        let streamManager = StreamManager(cameraController: cameraController)

        _cameraController = StateObject(wrappedValue: cameraController)
        _streamManager = StateObject(wrappedValue: streamManager)

        #if DEBUG
        print("FFI test (UniFFI): \(ffiTestMessage())")
        if let ptr = phonecam_ffi_test_message() {
            print("FFI test (raw C): \(String(cString: ptr))")
            phonecam_string_free(ptr)
        } else {
            print("FFI test (raw C): failed to fetch Rust message")
        }
        #endif
    }

    var body: some Scene {
        WindowGroup {
            ContentView(
                cameraController: cameraController,
                streamManager: streamManager
            )
            .preferredColorScheme(.dark)
            .tint(Theme.mint)
        }
    }
}
