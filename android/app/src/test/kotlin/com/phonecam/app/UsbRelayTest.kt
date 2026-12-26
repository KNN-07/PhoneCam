package com.phonecam.app

import com.sun.jna.Native
import com.sun.jna.NativeLong
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.FilterInputStream
import java.net.ConnectException
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class UsbRelayTest {
    // A connected socket pair simulates the two streams of a single USB descriptor.
    private fun withRelay(timeoutMs: Int = 5_000, test: (UsbRelay, Socket) -> Unit) {
        ServerSocket(0, 1, InetAddress.getByName(UsbRelay.HOST)).use { listener ->
            Socket(UsbRelay.HOST, listener.localPort).use { desktop ->
                desktop.soTimeout = 5_000
                listener.accept().use { accessory ->
                    val input = object : FilterInputStream(accessory.getInputStream()) {
                        override fun read(bytes: ByteArray, offset: Int, length: Int): Int {
                            // A shorter read would truncate a maximum-size AOA transfer.
                            check(length >= 16 * 1024)
                            return super.read(bytes, offset, length)
                        }
                    }
                    UsbRelay.start(input, accessory.getOutputStream(), timeoutMs).use { relay ->
                        test(relay, desktop)
                    }
                }
            }
        }
    }

    private fun assertNotListening(port: Int) {
        assertThrows(ConnectException::class.java) { Socket(UsbRelay.HOST, port).close() }
    }

    @Test
    fun singleClientForwardsBinaryDataInBothDirectionsAndClosesOnDetach() {
        withRelay { relay, desktop ->
            Socket(UsbRelay.HOST, relay.port).use { client ->
                client.soTimeout = 5_000
                for (size in listOf(1, 64, 512, 1024, 16_383, 16_384, 16_385, 256 * 1024 + 3)) {
                    val payload = ByteArray(size) { (it * 17).toByte() }
                    for ((sender, receiver) in listOf(client to desktop, desktop to client)) {
                        sender.getOutputStream().write(payload)
                        val received = ByteArray(size)
                        DataInputStream(receiver.getInputStream()).readFully(received)
                        assertArrayEquals(payload, received)
                    }
                }
                assertNotListening(relay.port)
                desktop.close()
                assertEquals(-1, client.getInputStream().read())
            }
        }
    }

    @Test
    fun cancellationClosesBothSidesEvenDuringBlockedReads() {
        withRelay { relay, desktop ->
            Socket(UsbRelay.HOST, relay.port).use { client ->
                client.soTimeout = 5_000
                client.getOutputStream().write(42)
                assertEquals(42, desktop.getInputStream().read())
                relay.close()
                relay.close()
                assertEquals(-1, client.getInputStream().read())
                assertEquals(-1, desktop.getInputStream().read())
            }
        }
    }

    @Test
    fun cancellationAndTimeoutBeforeAcceptReleaseTheAccessoryAndPort() {
        for (cancel in listOf(true, false)) {
            withRelay(timeoutMs = if (cancel) 5_000 else 50) { relay, desktop ->
                if (cancel) relay.close()
                assertEquals(-1, desktop.getInputStream().read())
                assertNotListening(relay.port)
            }
        }
    }

    @Test
    fun nativeHandshakeFailureReleasesRelayAndNextHandshakeSucceeds() {
        val lib = Native.load("phonecam_mobile_core", StreamManager.PhoneCamRustLib::class.java)
        val profile = """{"codec":"h264","width":1280,"height":720,"fps":30}"""
        val config = """{"active_profile":$profile,"supported_profiles":[$profile]}"""
        for (valid in listOf(false, true)) {
            withRelay { relay, desktop ->
                val connect = FutureTask { lib.phonecam_transport_init(UsbRelay.HOST, relay.port.toShort(), config) }
                thread(isDaemon = true) { connect.run() }
                try {
                    // Echo the complete native handshake as a compatible peer, or corrupt the type byte.
                    val input = DataInputStream(desktop.getInputStream())
                    val length = input.readInt()
                    assertTrue(length in 2..16_384)
                    val handshake = ByteArray(length)
                    input.readFully(handshake)
                    assertEquals(1, handshake[0].toInt())
                    assertEquals(2, handshake[1].toInt())
                    if (!valid) handshake[0] = 0
                    val output = DataOutputStream(desktop.getOutputStream())
                    output.writeInt(length)
                    output.write(handshake)
                    val expected = if (valid) 1 else 0
                    assertEquals(expected, connect.get(5, TimeUnit.SECONDS).toInt())
                    assertEquals(expected, lib.phonecam_transport_is_connected().toInt())
                    if (valid) {
                        verifyVideoAndControl(lib, input, output)
                    } else {
                        assertEquals(-1, input.read())
                    }
                } finally {
                    lib.phonecam_transport_shutdown()
                }
                assertNotListening(relay.port)
            }
        }
    }

    private fun verifyVideoAndControl(
        lib: StreamManager.PhoneCamRustLib,
        input: DataInputStream,
        output: DataOutputStream,
    ) {
        val nal = byteArrayOf(0, 0, 0, 1, 0x65)
        val sent = lib.phonecam_send_video_frame(nal, NativeLong(nal.size.toLong(), true), 0, 0, 1280, 720, 1)
        assertEquals(1, sent.toInt())
        val length = input.readInt()
        assertTrue(length in 7..128)
        val frame = ByteArray(length)
        input.readFully(frame)
        // v2 VideoFrame with a short bincode byte string at the start of the payload.
        assertEquals(2, frame[0].toInt())
        assertEquals(nal.size, frame[1].toInt())
        assertArrayEquals(nal, frame.copyOfRange(2, 2 + nal.size))

        // v2 CameraControl::RequestKeyframe in the opposite direction.
        output.writeInt(2)
        output.write(byteArrayOf(4, 1))
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(2)
        while (System.nanoTime() < deadline) {
            val command = lib.phonecam_poll_control_command_json()
            if (command != null) {
                try {
                    assertEquals("""{"type":"request_keyframe"}""", command.getString(0))
                } finally {
                    lib.phonecam_string_free(command)
                }
                return
            }
            Thread.sleep(5)
        }
        error("No camera control received")
    }
}
