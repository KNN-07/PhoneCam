package com.phonecam.app

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbAccessory
import android.hardware.usb.UsbManager
import android.os.ParcelFileDescriptor
import android.util.Log
import androidx.core.content.ContextCompat
import androidx.core.content.IntentCompat
import java.io.Closeable
import java.io.IOException
import java.nio.channels.Channels
import java.util.UUID

/** Single user-initiated attempt. Permission and detach callbacks run on the main thread. */
internal class UsbAccessorySession(
    private val context: Context,
    private val onPermitted: (() -> Int) -> Unit,
    private val onFailure: (Failure) -> Unit,
) : Closeable {
    enum class Failure { UNAVAILABLE, DENIED, DETACHED }

    private val manager = context.getSystemService(UsbManager::class.java)
    private val permissionAction = "${context.packageName}.USB_PERMISSION.${UUID.randomUUID()}"
    private var pending: PendingIntent? = null
    private var accessory: UsbAccessory? = null
    private var registered = false
    @Volatile private var closed = false
    private var relay: UsbRelay? = null

    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (closed) return
            when (intent.action) {
                permissionAction -> {
                    if (pending == null) return
                    pending = null
                    checkPermission(request = false)
                }
                UsbManager.ACTION_USB_ACCESSORY_DETACHED -> {
                    val detached = IntentCompat.getParcelableExtra(
                        intent, UsbManager.EXTRA_ACCESSORY, UsbAccessory::class.java,
                    )
                    if (detached != null && isPhoneCam(detached)) onFailure(Failure.DETACHED)
                }
            }
        }
    }

    fun start() = checkPermission(request = true)

    private fun checkPermission(request: Boolean) {
        try {
            if (request) {
                val filter = IntentFilter(permissionAction).apply {
                    addAction(UsbManager.ACTION_USB_ACCESSORY_DETACHED)
                }
                ContextCompat.registerReceiver(context, receiver, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
                registered = true
            }
            val attached = findAccessory(manager)
            if (manager == null || attached == null) {
                onFailure(if (request) Failure.UNAVAILABLE else Failure.DETACHED)
                return
            }
            accessory = attached
            // The immutable reply only signals completion. Verify the grant with the system,
            // never with extras from an attach intent or permission broadcast.
            if (manager.hasPermission(attached)) {
                onPermitted(::openRelay)
            } else if (request) {
                val reply = PendingIntent.getBroadcast(
                    context, 0, Intent(permissionAction).setPackage(context.packageName),
                    PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_ONE_SHOT,
                )
                pending = reply
                manager.requestPermission(attached, reply)
            } else {
                onFailure(Failure.DENIED)
            }
        } catch (error: RuntimeException) {
            Log.w(TAG, "USB permission unavailable", error)
            onFailure(Failure.UNAVAILABLE)
        }
    }

    /** Called on the transport worker immediately before the native handshake. */
    private fun openRelay(): Int {
        check(!closed)
        val descriptor = manager?.openAccessory(checkNotNull(accessory))
            ?: throw IOException("Could not open PhoneCam USB accessory")
        // Separate interruptible channels let close() wake either worker even if the
        // cable remains attached and the host has stopped sending or reading data.
        var writer: ParcelFileDescriptor? = null
        val opened = try {
            writer = descriptor.dup()
            UsbRelay.start(
                Channels.newInputStream(ParcelFileDescriptor.AutoCloseInputStream(descriptor).channel),
                Channels.newOutputStream(ParcelFileDescriptor.AutoCloseOutputStream(writer).channel),
            )
        } catch (error: Throwable) {
            runCatching { descriptor.close() }
            runCatching { writer?.close() }
            throw error
        }
        synchronized(this) {
            if (closed) {
                opened.close()
                throw IOException("USB connection cancelled")
            }
            relay = opened
            return opened.port
        }
    }

    @Synchronized
    override fun close() {
        if (closed) return
        closed = true
        relay?.close()
        pending?.cancel()
        if (registered) context.unregisterReceiver(receiver)
    }

    companion object {
        private const val TAG = "UsbAccessorySession"

        // UsbAccessory.equals reads the protected serial number, which may throw
        // after denial or detach. Android exposes at most one attached accessory.
        private fun isPhoneCam(accessory: UsbAccessory): Boolean =
            accessory.manufacturer == "PhoneCam" && accessory.model == "PhoneCam" && accessory.version == "1.0"

        private fun findAccessory(manager: UsbManager?): UsbAccessory? =
            manager?.accessoryList?.firstOrNull(::isPhoneCam)

        fun isAttached(context: Context): Boolean =
            runCatching { findAccessory(context.getSystemService(UsbManager::class.java)) != null }
                .getOrDefault(false)
    }
}
