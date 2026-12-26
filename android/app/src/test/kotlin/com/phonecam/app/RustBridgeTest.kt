package com.phonecam.app

import com.sun.jna.Library
import com.sun.jna.Native
import com.sun.jna.NativeLong
import com.sun.jna.Pointer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class RustBridgeTest {
    @Test
    fun networkPairingCannotImplicitlySelectAdbOrALocalRelay() {
        for (host in listOf("127.0.0.1", "127.0.0.2", "0.0.0.0", "[::1]", "[::ffff:127.0.0.1]")) {
            assertNull(StreamManager.parseQrConnectionUri("phonecam://$host:7878?name=Local"))
        }
        assertEquals(
            QrConnectionInfo("192.168.1.2", 7878, "Desktop"),
            StreamManager.parseQrConnectionUri("phonecam://192.168.1.2:7878?name=Desktop"),
        )
    }

    private interface PhoneCamRustLib : Library {
        fun phonecam_ffi_test_message(): Pointer?

        fun phonecam_string_free(ptr: Pointer?)
    }

    @Test
    fun kotlin_can_call_rust_ffi_test_message() {
        val lib = Native.load("phonecam_mobile_core", PhoneCamRustLib::class.java)

        val raw = lib.phonecam_ffi_test_message()
            ?: error("phonecam_ffi_test_message returned null")

        val message =
            try {
                raw.getString(0)
            } finally {
                lib.phonecam_string_free(raw)
            }

        assertEquals("phonecam-mobile-core ffi ok", message)
    }

    @Test
    fun disconnectedTransportUsesNativeSizeAndByteFlags() {
        assertEquals(Native.SIZE_T_SIZE, NativeLong.SIZE)
        val lib = Native.load("phonecam_mobile_core", StreamManager.PhoneCamRustLib::class.java)
        lib.phonecam_transport_shutdown()
        assertEquals(0.toByte(), lib.phonecam_transport_is_connected())
        val frame = byteArrayOf(0, 0, 0, 1, 0x65)
        assertEquals(
            0.toByte(),
            lib.phonecam_send_video_frame(frame, NativeLong(frame.size.toLong(), true), 0, 0, 1280, 720, 1),
        )
    }
}
