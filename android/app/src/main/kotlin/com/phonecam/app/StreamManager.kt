package com.phonecam.app

import android.os.Handler
import android.os.Looper
import android.util.Log
import android.util.Size
import androidx.camera.core.ImageProxy
import androidx.camera.view.PreviewView
import com.sun.jna.Library
import com.sun.jna.Native
import com.sun.jna.NativeLong
import com.sun.jna.Pointer
import org.json.JSONArray
import org.json.JSONObject
import java.net.InetAddress
import java.util.concurrent.Executors
import java.util.concurrent.Future

enum class StreamResolution(
    val width: Int,
    val height: Int,
) {
    SD_480P(width = 640, height = 480),
    HD_720P(width = 1280, height = 720),
    FULL_HD_1080P(width = 1920, height = 1080),
    QHD_1440P(width = 2560, height = 1440),
    UHD_2160P(width = 3840, height = 2160),
}

enum class VideoCodec(
    val wireName: String,
    val nativeId: Byte,
) {
    H264(wireName = "h264", nativeId = 0),
    HEVC(wireName = "hevc", nativeId = 1),
}

data class StreamProfile(
    val codec: VideoCodec,
    val width: Int,
    val height: Int,
    val fps: Int,
) {
    fun toJson(): JSONObject =
        JSONObject()
            .put("codec", codec.wireName)
            .put("width", width)
            .put("height", height)
            .put("fps", fps)

    companion object {
        fun fromJson(json: JSONObject): StreamProfile? {
            val codec =
                VideoCodec.entries.firstOrNull {
                    it.wireName == json.optString("codec")
                } ?: return null
            val profile =
                StreamProfile(
                    codec = codec,
                    width = json.optInt("width"),
                    height = json.optInt("height"),
                    fps = json.optInt("fps"),
                )
            return profile.takeIf {
                StreamResolution.entries.any { resolution ->
                    resolution.width == profile.width && resolution.height == profile.height
                } && profile.fps in setOf(15, 30, 60)
            }
        }
    }
}

data class StreamConfig(
    val endpointHost: String = "",
    val endpointPort: Int = 7878,
    val resolution: StreamResolution = StreamResolution.HD_720P,
    val bitRateOverride: Int? = null,
    val fps: Int = 30,
    val codec: VideoCodec = VideoCodec.H264,
) {
    val targetSize: Size
        get() = Size(resolution.width, resolution.height)
}

data class QrConnectionInfo(
    val host: String,
    val port: Int,
    val deviceName: String,
)

class StreamManager(
    private val config: StreamConfig,
    private val onStatus: (String) -> Unit = {},
) {
    private val main = Handler(Looper.getMainLooper())
    @Volatile private var active = StreamProfile(
        config.codec, config.resolution.width, config.resolution.height, config.fps,
    )
    @Volatile private var encoder = createEncoder(active)
    @Volatile private var started = false
    @Volatile private var paused = true
    @Volatile private var connected = false
    @Volatile private var connectionGeneration = 0L
    private var availableProfiles: List<StreamProfile> = emptyList()
    private var isFrontCamera = false
    private lateinit var cameraController: CameraController
    private lateinit var previewView: PreviewView
    private var onCameraStateChanged: ((Boolean) -> Unit)? = null
    private var capabilitiesDirty = false

    private fun createEncoder(profile: StreamProfile): VideoEncoder {
        val resolution = StreamResolution.entries.first {
            it.width == profile.width && it.height == profile.height
        }
        return VideoEncoder(
            codec = profile.codec,
            width = profile.width,
            height = profile.height,
            bitRate = bitrateFor(profile.codec, resolution, profile.fps, config.bitRateOverride),
            frameRate = profile.fps,
            onNalUnitReady = { bytes, pts, keyframe ->
                if (connected && !paused && started &&
                    !RustBridge.sendVideoFrame(bytes, pts, profile, keyframe)
                ) {
                    encoder.requestKeyFrame()
                }
            },
        )
    }

    private fun profilesFor(front: Boolean): List<StreamProfile> {
        val encoders = VideoEncoder.encoders()
        return intersectProfiles(cameraController.discoverExactCaptureProfiles(front)) { profile, bitrate ->
            val rate = config.bitRateOverride?.coerceIn(MIN_BITRATE_OVERRIDE, MAX_BITRATE_OVERRIDE) ?: bitrate
            encoders.any { VideoEncoder.supports(it, profile, rate) }
        }
    }

    fun registerCameraPipeline(cameraController: CameraController, previewView: PreviewView) {
        this.cameraController = cameraController
        this.previewView = previewView
        cameraController.onStarted = ::onCameraStarted
        cameraController.onStartFailed = ::stop
    }

    fun setOnCameraStateChanged(listener: (Boolean) -> Unit) {
        onCameraStateChanged = listener
        listener(isFrontCamera)
    }

    @Synchronized
    fun start() {
        if (started) return
        check(::cameraController.isInitialized) { "Register the camera pipeline before starting" }
        started = true
        if (cameraController.hasBinding()) onCameraStarted(cameraController.isUsingFrontCamera())
    }

    @Synchronized
    private fun onCameraStarted(front: Boolean) {
        if (!started) return
        // CameraX may select a front-only camera or a different physical device
        // from CameraManager's first ID. Advertise the bound camera only.
        availableProfiles = profilesFor(front)
        require(active in availableProfiles) { "Startup profile $active is unsupported" }
        paused = false
        isFrontCamera = front
        notifyCameraStateChanged(front)
        if (config.endpointHost.isNotBlank()) {
            beginConnection(config.endpointHost) { config.endpointPort }
        } else {
            onStatus("Camera ready. Choose a desktop to connect.")
        }
        main.removeCallbacks(poll)
        main.post(poll)
    }

    @Synchronized
    fun stop() {
        if (!started) return
        started = false
        paused = true
        main.removeCallbacks(poll)
        disconnect()
        cameraController.stop()
        isFrontCamera = false
        notifyCameraStateChanged(false)
        onStatus("Streaming stopped")
    }

    // The transport is process-wide. Queue shutdown behind any outstanding
    // connect, including one from a previous Activity instance.
    @Synchronized
    fun disconnect() {
        connected = false
        connectionGeneration++
        encoder.stop()
        transportExecutor.execute { RustBridge.shutdownTransport() }
    }

    // Reserve the generation before returning to the UI. Open USB only when the
    // transport worker is ready to connect to its one-shot listener.
    @Synchronized
    internal fun beginConnection(host: String, port: () -> Int): Future<Boolean>? {
        if (!started || paused || host.isBlank()) return null
        val generation = ++connectionGeneration
        connected = false
        // Drop any queued pictures from the previous peer before starting a
        // fresh GOP. No camera frames are submitted during connection setup.
        encoder.stop()
        encoder = createEncoder(active)
        val profile = active
        val profiles = availableProfiles
        capabilitiesDirty = false
        return transportExecutor.submit<Boolean> {
            synchronized(this) {
                if (generation != connectionGeneration) return@submit false
                try {
                    encoder.start()
                } catch (error: Exception) {
                    RustBridge.shutdownTransport()
                    onStatus("Could not start encoder: ${error.message}")
                    return@submit false
                }
            }
            val result = try {
                val endpointPort = port()
                require(endpointPort in 1..65535)
                RustBridge.reconnectTransport(host.trim(), endpointPort, profile, profiles)
            } catch (error: Exception) {
                Log.w(TAG, "Could not open transport", error)
                RustBridge.shutdownTransport()
                false
            }
            synchronized(this) {
                if (generation != connectionGeneration) return@submit false
                connected = result
                if (result) encoder.requestKeyFrame() else encoder.stop()
                onStatus(if (result) "Connected to desktop" else "Unable to connect to desktop")
            }
            result
        }
    }

    fun reconnect(host: String, port: Int): Boolean = beginConnection(host) { port }?.get() ?: false

    fun handleCameraFrame(imageProxy: ImageProxy) {
        try {
            val session = encoder
            if (started && !paused && connected) session.encode(imageProxy)
        } catch (error: Exception) {
            Log.e(TAG, "Failed to encode/send frame", error)
            encoder.requestKeyFrame()
            onStatus("Frame pipeline error: ${error.message ?: "unknown"}")
        } finally {
            imageProxy.close()
        }
    }

    fun targetResolution(): Size = active.let { Size(it.width, it.height) }

    fun targetFps(): Int = active.fps

    fun isConnected(): Boolean = connected

    private fun notifyCameraStateChanged(front: Boolean) {
        runCatching { onCameraStateChanged?.invoke(front) }
            .onFailure { Log.w(TAG, "Camera state listener failed", it) }
    }

    // CameraX binding, control transactions and teardown share the main
    // thread. No background poller can rebind the camera after stop().
    private val poll = object : Runnable {
        override fun run() {
            synchronized(this@StreamManager) {
                if (!started) return
                try {
                    if (connected && !RustBridge.isConnected()) {
                        disconnect()
                        onStatus("Disconnected from desktop")
                    }
                    if (connected) {
                        if (capabilitiesDirty) updateCapabilities()
                        when (val command = RustBridge.pollControlCommand()) {
                            is RemoteControl.SwitchCamera -> switchCamera(command.front)
                            RemoteControl.RequestKeyframe -> encoder.requestKeyFrame()
                            is RemoteControl.ConfigureStream -> configure(command.requestId, command.profile)
                            null -> Unit
                        }
                    }
                } catch (error: Exception) {
                    Log.e(TAG, "Control command failed", error)
                    onStatus("Control command failed: ${error.message}")
                } finally {
                    if (started) main.postDelayed(this, CAMERA_CONTROL_POLL_INTERVAL_MS)
                }
            }
        }
    }

    private fun updateCapabilities() {
        capabilitiesDirty = !RustBridge.updateVideoCapabilities(availableProfiles)
    }

    private fun bind(front: Boolean, profile: StreamProfile) {
        cameraController.switchCamera(
            front, previewView, Size(profile.width, profile.height), profile.fps, ::handleCameraFrame,
        )
    }

    private fun switchCamera(front: Boolean) {
        if (isFrontCamera == front) return
        val profiles = profilesFor(front)
        if (active !in profiles) {
            onStatus("Requested camera does not support the active profile")
            return
        }
        paused = true
        try {
            bind(front, active)
            isFrontCamera = front
            availableProfiles = profiles
            updateCapabilities()
            notifyCameraStateChanged(front)
            onStatus("Switched to ${if (front) "front" else "back"} camera")
        } catch (error: Exception) {
            if (!cameraController.hasBinding()) {
                stop()
                onStatus("Camera switch failed and the previous camera could not be restored")
                return
            }
            onStatus("Camera switch failed: ${error.message}")
        } finally {
            encoder.requestKeyFrame()
            paused = !started
        }
    }

    private fun configure(id: Int, requested: StreamProfile) {
        val candidates = configurationCandidates(requested, availableProfiles).filter(RustBridge::peerSupports)
        if (requested !in candidates) {
            RustBridge.reportConfiguration(id, RESULT_UNSUPPORTED, requested)
            return
        }
        val previous = active
        if (previous == requested) {
            if (RustBridge.reportConfiguration(id, RESULT_APPLIED, previous)) encoder.requestKeyFrame()
            return
        }

        paused = true
        val captureChanged = previous.copy(codec = requested.codec) != requested
        var committed = false
        var rebound = false
        var failure = RESULT_CAPTURE_FAILED
        try {
            if (captureChanged) {
                bind(isFrontCamera, requested)
                rebound = true
            }
            // Some devices allow a single hardware encoder. Release the old
            // session before preparing a candidate, and restart it on rollback.
            encoder.stop()
            failure = RESULT_ENCODER_FAILED
            for (profile in candidates) {
                val candidate = createEncoder(profile)
                try {
                    candidate.start()
                } catch (error: Exception) {
                    Log.w(TAG, "Failed to start $profile", error)
                    if (profile != previous) availableProfiles = availableProfiles - profile
                    continue
                }
                if (!RustBridge.reportConfiguration(id, RESULT_APPLIED, profile)) {
                    candidate.stop()
                    break
                }
                committed = true
                active = profile
                encoder = candidate
                candidate.requestKeyFrame()
                if (requested != profile) updateCapabilities()
                onStatus("Streaming ${profile.codec.wireName} ${profile.width}x${profile.height}@${profile.fps}")
                return
            }
        } catch (error: Exception) {
            Log.w(TAG, "Could not apply $requested", error)
            if (!rebound && captureChanged) {
                availableProfiles = availableProfiles.filterNot { it.copy(codec = requested.codec) == requested }
            }
        } finally {
            if (!committed) {
                val restored = runCatching {
                    if (rebound || !cameraController.hasBinding()) bind(isFrontCamera, previous)
                    encoder.start()
                }.onFailure { Log.e(TAG, "Failed restoring stream", it) }
                if (restored.isFailure) {
                    RustBridge.reportConfiguration(id, failure, requested)
                    stop()
                    onStatus("Unable to restore previous stream configuration")
                } else {
                    encoder.requestKeyFrame()
                }
            }
            paused = !started
        }
        if (started) {
            RustBridge.reportConfiguration(id, failure, requested)
            updateCapabilities()
            onStatus("Unable to apply stream configuration. Restored previous settings.")
        }
    }

    private fun bitrateFor(
        codec: VideoCodec,
        resolution: StreamResolution,
        fps: Int,
        override: Int?,
    ): Int {
        val default = defaultBitrate(codec, resolution, fps)
        return override?.coerceIn(MIN_BITRATE_OVERRIDE, MAX_BITRATE_OVERRIDE) ?: default
    }

    // Rust bool is one byte. JNA Boolean maps to C int. Android uses ILP32
    // or LP64, so unsigned NativeLong matches Rust usize on both ABIs.
    internal interface PhoneCamRustLib : Library {
        fun phonecam_transport_init(
            host: String,
            port: Short,
            videoConfigJson: String,
        ): Byte

        fun phonecam_transport_shutdown()

        fun phonecam_transport_is_connected(): Byte

        fun phonecam_send_video_frame(
            data: ByteArray,
            len: NativeLong,
            pts: Long,
            codec: Byte,
            width: Short,
            height: Short,
            isKeyframe: Byte,
        ): Byte

        fun phonecam_poll_control_command_json(): Pointer?

        fun phonecam_peer_supports_profile(
            codec: Byte,
            width: Short,
            height: Short,
            fps: Byte,
        ): Byte

        fun phonecam_update_video_capabilities(profilesJson: String): Byte

        fun phonecam_report_stream_configuration(
            requestId: Int,
            resultCode: Byte,
            codec: Byte,
            width: Short,
            height: Short,
            fps: Byte,
        ): Byte

        fun phonecam_parse_qr_code_uri(uri: String): Pointer?

        fun phonecam_discover_desktops(timeoutMs: Int): Pointer?

        fun phonecam_string_free(ptr: Pointer?)
    }

    private object RustBridge {
        private val lib: PhoneCamRustLib by lazy {
            check(NativeLong.SIZE == Native.SIZE_T_SIZE)
            Native.load("phonecam_mobile_core", PhoneCamRustLib::class.java)
        }

        fun initializeTransport(
            host: String,
            port: Int,
            activeProfile: StreamProfile,
            supportedProfiles: List<StreamProfile>,
        ): Boolean {
            if (host.isBlank() || supportedProfiles.isEmpty() || activeProfile !in supportedProfiles) {
                return false
            }
            val profilesJson = JSONArray()
            supportedProfiles.forEach { profilesJson.put(it.toJson()) }
            val configJson =
                JSONObject()
                    .put("active_profile", activeProfile.toJson())
                    .put("supported_profiles", profilesJson)
                    .toString()
            val safePort = port.coerceIn(1, 65535)
            return runCatching {
                lib.phonecam_transport_init(host, safePort.toShort(), configJson).toInt() != 0
            }.onFailure {
                Log.e(TAG, "Rust transport init failed", it)
            }.getOrDefault(false)
        }

        fun isConnected(): Boolean = runCatching { lib.phonecam_transport_is_connected().toInt() != 0 }.getOrDefault(false)

        fun shutdownTransport() {
            runCatching {
                lib.phonecam_transport_shutdown()
            }.onFailure {
                Log.w(TAG, "Rust transport shutdown failed", it)
            }
        }
        fun updateVideoCapabilities(profiles: List<StreamProfile>): Boolean {
            if (profiles.isEmpty()) {
                return false
            }
            val json = JSONArray()
            profiles.forEach { json.put(it.toJson()) }
            return runCatching {
                lib.phonecam_update_video_capabilities(json.toString()).toInt() != 0
            }.onFailure {
                Log.w(TAG, "Rust capability update failed", it)
            }.getOrDefault(false)
        }

        fun reconnectTransport(
            host: String,
            port: Int,
            activeProfile: StreamProfile,
            supportedProfiles: List<StreamProfile>,
        ): Boolean {
            shutdownTransport()
            return initializeTransport(host, port, activeProfile, supportedProfiles)
        }

        fun parseQrConnectionUri(uri: String): QrConnectionInfo? {
            val ptr =
                runCatching {
                    lib.phonecam_parse_qr_code_uri(uri)
                }.onFailure {
                    Log.w(TAG, "Rust QR URI parse call failed", it)
                }.getOrNull() ?: return null

            return try {
                val payload = ptr.getString(0)
                val parts = payload.split('|', limit = 3)
                if (parts.size != 3) {
                    null
                } else {
                    val host = parts[0].trim()
                    val port = parts[1].toIntOrNull()?.coerceIn(1, 65535)
                    val deviceName = parts[2].trim().ifBlank { "PhoneCam Desktop" }

                    if (host.isBlank() || port == null) {
                        null
                    } else {
                        QrConnectionInfo(host = host, port = port, deviceName = deviceName)
                    }
                }
            } finally {
                runCatching {
                    lib.phonecam_string_free(ptr)
                }.onFailure {
                    Log.w(TAG, "Failed to free Rust QR parse response", it)
                }
            }
        }

        fun discoverDesktops(timeoutMs: Int = 3_000): List<QrConnectionInfo> {
            val ptr =
                runCatching {
                    lib.phonecam_discover_desktops(timeoutMs.coerceIn(100, 5_000))
                }.onFailure {
                    Log.w(TAG, "Rust mDNS discovery failed", it)
                }.getOrNull() ?: return emptyList()

            return try {
                ptr.getString(0)
                    .lineSequence()
                    .filter { it.isNotBlank() }
                    .mapNotNull { record ->
                        val parts = record.split('|', limit = 4)
                        if (parts.size != 4) {
                            return@mapNotNull null
                        }
                        val port = parts[2].toIntOrNull()?.coerceIn(1, 65535) ?: return@mapNotNull null
                        QrConnectionInfo(
                            host = parts[1],
                            port = port,
                            deviceName = parts[0].ifBlank { "PhoneCam Desktop" },
                        )
                    }.toList()
            } finally {
                runCatching { lib.phonecam_string_free(ptr) }
            }
        }

        fun pollControlCommand(): RemoteControl? {
            val ptr =
                runCatching {
                    lib.phonecam_poll_control_command_json()
                }.onFailure {
                    Log.w(TAG, "Rust camera control poll failed", it)
                }.getOrNull() ?: return null
            return try {
                val json = JSONObject(ptr.getString(0))
                when (json.optString("type")) {
                    "switch_camera" -> RemoteControl.SwitchCamera(json.getBoolean("front"))
                    "request_keyframe" -> RemoteControl.RequestKeyframe
                    "configure_stream" -> {
                        val profile = StreamProfile.fromJson(json.getJSONObject("profile")) ?: return null
                        RemoteControl.ConfigureStream(
                            requestId = json.getLong("request_id").toInt(),
                            profile = profile,
                        )
                    }
                    else -> null
                }
            } catch (error: Exception) {
                Log.w(TAG, "Invalid Rust control JSON", error)
                null
            } finally {
                runCatching { lib.phonecam_string_free(ptr) }
            }
        }

        fun peerSupports(profile: StreamProfile): Boolean =
            runCatching {
                lib.phonecam_peer_supports_profile(
                    profile.codec.nativeId, profile.width.toShort(), profile.height.toShort(), profile.fps.toByte(),
                ).toInt() != 0
            }.getOrDefault(false)

        fun reportConfiguration(
            requestId: Int,
            resultCode: Byte,
            profile: StreamProfile,
        ): Boolean =
            runCatching {
                lib.phonecam_report_stream_configuration(
                    requestId,
                    resultCode,
                    profile.codec.nativeId,
                    profile.width.toShort(),
                    profile.height.toShort(),
                    profile.fps.toByte(),
                ).toInt() != 0
            }.getOrDefault(false)

        fun sendVideoFrame(
            nalUnit: ByteArray,
            ptsUs: Long,
            profile: StreamProfile,
            isKeyframe: Boolean,
        ): Boolean {
            if (nalUnit.isEmpty()) {
                return false
            }
            return runCatching {
                lib.phonecam_send_video_frame(
                    nalUnit,
                    NativeLong(nalUnit.size.toLong(), true),
                    ptsUs,
                    profile.codec.nativeId,
                    profile.width.toShort(),
                    profile.height.toShort(),
                    if (isKeyframe) 1 else 0,
                ).toInt() != 0
            }.onFailure {
                Log.w(TAG, "Rust video frame send failed", it)
            }.getOrDefault(false)
        }
    }

    companion object {
        private const val TAG = "StreamManager"
        private const val CAMERA_CONTROL_POLL_INTERVAL_MS = 150L
        private const val RESULT_APPLIED: Byte = 0
        private const val RESULT_UNSUPPORTED: Byte = 1
        private const val RESULT_CAPTURE_FAILED: Byte = 2
        private const val RESULT_ENCODER_FAILED: Byte = 3
        private val transportExecutor = Executors.newSingleThreadExecutor()
        private const val MIN_BITRATE_OVERRIDE = 500_000
        private const val MAX_BITRATE_OVERRIDE = 80_000_000

        internal fun configurationCandidates(
            requested: StreamProfile,
            supported: List<StreamProfile>,
        ): List<StreamProfile> {
            if (requested !in supported) return emptyList()
            val candidates = mutableListOf(requested)
            if (requested.codec == VideoCodec.HEVC) {
                requested.copy(codec = VideoCodec.H264)
                    .takeIf { it in supported }
                    ?.let(candidates::add)
            }
            return candidates
        }

        internal fun defaultBitrate(
            codec: VideoCodec,
            resolution: StreamResolution,
            fps: Int,
        ): Int {
            val rateIndex =
                when (fps) {
                    15 -> 0
                    30 -> 1
                    60 -> 2
                    else -> throw IllegalArgumentException("Unsupported frame rate: $fps")
                }
            val rates =
                when (codec) {
                    VideoCodec.H264 ->
                        when (resolution) {
                            StreamResolution.SD_480P -> intArrayOf(1_000_000, 2_000_000, 3_000_000)
                            StreamResolution.HD_720P -> intArrayOf(2_500_000, 4_000_000, 7_000_000)
                            StreamResolution.FULL_HD_1080P -> intArrayOf(4_000_000, 8_000_000, 12_000_000)
                            StreamResolution.QHD_1440P -> intArrayOf(8_000_000, 16_000_000, 24_000_000)
                            StreamResolution.UHD_2160P -> intArrayOf(16_000_000, 35_000_000, 50_000_000)
                        }
                    VideoCodec.HEVC ->
                        when (resolution) {
                            StreamResolution.SD_480P -> intArrayOf(750_000, 1_250_000, 2_000_000)
                            StreamResolution.HD_720P -> intArrayOf(1_500_000, 2_500_000, 4_500_000)
                            StreamResolution.FULL_HD_1080P -> intArrayOf(2_500_000, 5_000_000, 8_000_000)
                            StreamResolution.QHD_1440P -> intArrayOf(5_000_000, 9_000_000, 15_000_000)
                            StreamResolution.UHD_2160P -> intArrayOf(10_000_000, 20_000_000, 32_000_000)
                        }
                }
            return rates[rateIndex]
        }

        internal fun intersectProfiles(
            captureProfiles: Set<Pair<StreamResolution, Int>>,
            encoderSupports: (StreamProfile, Int) -> Boolean,
        ): List<StreamProfile> =
            captureProfiles
                .flatMap { (resolution, fps) ->
                    VideoCodec.entries.mapNotNull { codec ->
                        val profile =
                            StreamProfile(codec, resolution.width, resolution.height, fps)
                        profile.takeIf {
                            encoderSupports(profile, defaultBitrate(codec, resolution, fps))
                        }
                    }
                }.sortedWith(
                    compareBy<StreamProfile>(
                        { it.width * it.height },
                        { it.fps },
                        { it.codec.nativeId },
                    ),
                )

        // Rust returns numeric IP literals. A QR code or discovery record must never
        // select a local USB relay or the ADB reverse port as a network desktop.
        private fun isNetworkPeer(peer: QrConnectionInfo): Boolean =
            runCatching {
                val address = InetAddress.getByName(peer.host)
                !address.isLoopbackAddress && !address.isAnyLocalAddress
            }.getOrDefault(false)

        fun parseQrConnectionUri(uri: String): QrConnectionInfo? =
            RustBridge.parseQrConnectionUri(uri)?.takeIf(::isNetworkPeer)

        fun discoverDesktops(): List<QrConnectionInfo> = RustBridge.discoverDesktops().filter(::isNetworkPeer)
    }
}

private sealed class RemoteControl {
    data class SwitchCamera(
        val front: Boolean,
    ) : RemoteControl()

    data object RequestKeyframe : RemoteControl()

    data class ConfigureStream(
        val requestId: Int,
        val profile: StreamProfile,
    ) : RemoteControl()
}
