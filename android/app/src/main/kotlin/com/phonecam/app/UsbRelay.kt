package com.phonecam.app

import java.io.Closeable
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import kotlin.concurrent.thread

/** One native transport client, one accessory descriptor, no framing above the USB byte stream. */
internal class UsbRelay private constructor(
    private val input: InputStream,
    private val output: OutputStream,
    private val listener: ServerSocket,
) : Closeable {
    val port = listener.localPort
    private var client: Socket? = null
    private var closed = false

    private fun accept() {
        try {
            val socket = listener.accept()
            synchronized(this) {
                if (closed) {
                    socket.close()
                    return
                }
                client = socket
                listener.close()
            }
            socket.tcpNoDelay = true
            thread(name = "phonecam-usb-read", isDaemon = true) {
                try {
                    input.copyTo(socket.getOutputStream(), TRANSFER_BYTES)
                } catch (_: IOException) {
                    // Detaching either end interrupts the other direction too.
                } finally {
                    close()
                }
            }
            socket.getInputStream().copyTo(output, TRANSFER_BYTES)
        } catch (_: IOException) {
            // Includes accept timeout. Rust reports handshake failure or a dropped connection.
        } finally {
            close()
        }
    }

    @Synchronized
    override fun close() {
        if (closed) return
        closed = true
        listOfNotNull(listener, client, input, output).forEach { runCatching { it.close() } }
    }

    companion object {
        const val HOST = "127.0.0.1"

        // Android discards any part of an accessory transfer that does not fit in one read.
        private const val TRANSFER_BYTES = 16 * 1024

        /** Takes ownership of both streams, including on startup failure. */
        fun start(input: InputStream, output: OutputStream, acceptTimeoutMs: Int = 5_000): UsbRelay {
            var listener: ServerSocket? = null
            try {
                require(acceptTimeoutMs > 0)
                listener = ServerSocket(0, 1, InetAddress.getByName(HOST))
                listener.soTimeout = acceptTimeoutMs
                val relay = UsbRelay(input, output, listener)
                thread(name = "phonecam-usb-write", isDaemon = true) { relay.accept() }
                return relay
            } catch (error: Throwable) {
                runCatching { listener?.close() }
                runCatching { input.close() }
                runCatching { output.close() }
                throw error
            }
        }
    }
}
