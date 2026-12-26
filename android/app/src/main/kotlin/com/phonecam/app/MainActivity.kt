package com.phonecam.app

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.hardware.usb.UsbManager
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.AttributeSet
import android.util.Log
import android.view.View
import android.widget.Button
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.annotation.ColorRes
import androidx.appcompat.app.AppCompatActivity
import androidx.camera.view.PreviewView
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.accessibility.AccessibilityNodeInfoCompat.AccessibilityActionCompat
import androidx.core.view.isVisible
import androidx.core.view.updateLayoutParams
import androidx.core.view.updatePadding
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import kotlin.concurrent.thread

class MainActivity : AppCompatActivity() {
    private enum class Route { NETWORK, ACCESSORY, ADB }

    private data class Target(
        val host: String,
        val port: Int,
        val label: String,
        val route: Route = Route.NETWORK,
    )

    private enum class CameraStatus { STARTING, RUNNING, NEEDS_PERMISSION, BLOCKED, FAILED }

    private enum class LinkStatus { IDLE, CONNECTING, CONNECTED, LOST, FAILED }

    private lateinit var previewView: PreviewView
    private lateinit var cameraStateTextView: TextView
    private lateinit var cameraMessage: View
    private lateinit var cameraMessageTitle: TextView
    private lateinit var cameraMessageBody: TextView
    private lateinit var cameraMessageButton: Button
    private lateinit var statusDot: ImageView
    private lateinit var statusTitle: TextView
    private lateinit var statusTextView: TextView
    private lateinit var streamEventTextView: TextView
    private lateinit var connectActions: View
    private lateinit var reconnectButton: Button
    private lateinit var scanQrButton: Button
    private lateinit var discoverButton: Button
    private lateinit var usbConnectButton: Button
    private lateinit var adbButton: Button
    private lateinit var disconnectButton: Button
    private lateinit var changeDesktopButton: Button
    private lateinit var discoveryTextView: TextView
    private lateinit var desktopList: LinearLayout

    private lateinit var cameraController: CameraController
    private lateinit var streamManager: StreamManager

    private val mainHandler = Handler(Looper.getMainLooper())
    private val connectExecutor: ExecutorService = Executors.newSingleThreadExecutor()

    private var cameraStatus = CameraStatus.STARTING
    private var cameraError: String? = null
    private var linkStatus = LinkStatus.IDLE
    private var target: Target? = null
    private var usbSession: UsbAccessorySession? = null
    private var usbFailure: UsbAccessorySession.Failure? = null
    private var connectWhenCameraRuns = false
    private var connectAttempt = 0
    private var frontCamera = false
    private var streamEvent: String? = null
    private var discovering = false
    private var discoveryMessage: String? = null
    private var showAllConnections = false
    private var pipelineStarted = false
    private var cameraReady = false
    private var retryingPermission = false

    private val cameraStalled =
        Runnable {
            if (cameraStatus == CameraStatus.STARTING) {
                cameraStatus = CameraStatus.FAILED
                render()
            }
        }

    private val cameraPermissionLauncher =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            if (granted) {
                startCameraPipeline()
            } else {
                // The system stops showing its dialog after repeated denials. Only a
                // retry that is refused without a rationale proves Settings is needed.
                val canAsk = shouldShowRequestPermissionRationale(Manifest.permission.CAMERA)
                cameraStatus =
                    if (retryingPermission && !canAsk) CameraStatus.BLOCKED else CameraStatus.NEEDS_PERMISSION
                render()
            }
        }

    private val qrScannerLauncher =
        registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
            val uri = result.data?.getStringExtra(QRScannerActivity.EXTRA_QR_URI)
            val scanned = uri?.takeIf { result.resultCode == RESULT_OK }?.let(StreamManager::parseQrConnectionUri)
            if (scanned != null) {
                connectTo(scanned.toTarget())
            }
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        WindowCompat.setDecorFitsSystemWindows(window, false)
        setContentView(R.layout.activity_main)
        bindViews()
        applyInsets()
        applyOrientation(resources.configuration)

        target = savedInstanceState?.restoreTarget()
        showUsbOptionOnAttach(intent)

        streamManager = StreamManager(streamConfig(), ::onStreamEvent)
        cameraController = CameraController(applicationContext, this)
        streamManager.registerCameraPipeline(cameraController, previewView)
        streamManager.setOnCameraStateChanged { front ->
            runOnUiThread {
                frontCamera = front
                render()
            }
        }
        previewView.previewStreamState.observe(this, ::onPreviewState)

        if (hasCameraPermission()) {
            startCameraPipeline()
        } else {
            cameraStatus = CameraStatus.NEEDS_PERMISSION
            // A recreated activity still receives the answer to a request in flight.
            if (savedInstanceState == null) {
                cameraPermissionLauncher.launch(Manifest.permission.CAMERA)
            }
        }
        render()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        showUsbOptionOnAttach(intent)
        render()
    }

    private fun showUsbOptionOnAttach(intent: Intent) {
        // An attachment can reveal the button, but never replaces a stream or grants consent.
        if (intent.action == UsbManager.ACTION_USB_ACCESSORY_ATTACHED &&
            linkStatus != LinkStatus.CONNECTING && target != null && UsbAccessorySession.isAttached(this)
        ) {
            showAllConnections = true
        }
    }

    override fun onStart() {
        super.onStart()
        if (!pipelineStarted && hasCameraPermission()) {
            startCameraPipeline()
        } else if (pipelineStarted && cameraStatus == CameraStatus.STARTING) {
            watchForStall()
        }
        checkLink()
        render()
    }

    override fun onStop() {
        mainHandler.removeCallbacks(cameraStalled)
        super.onStop()
    }

    override fun onDestroy() {
        mainHandler.removeCallbacksAndMessages(null)
        connectAttempt++
        usbSession?.close()
        connectExecutor.shutdownNow()
        streamManager.stop()
        cameraController.release()
        super.onDestroy()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        target?.let {
            if (it.route != Route.NETWORK) {
                // Never persist a relay port or consent for an ADB fallback.
                outState.putBoolean(STATE_USB, true)
                return
            }
            outState.putString(STATE_HOST, it.host)
            outState.putInt(STATE_PORT, it.port)
            outState.putString(STATE_LABEL, it.label)
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        applyOrientation(newConfig)
        render()
    }

    private fun bindViews() {
        previewView = findViewById(R.id.cameraPreviewView)
        cameraStateTextView = findViewById(R.id.cameraStateTextView)
        cameraMessage = findViewById(R.id.cameraMessageScroll)
        cameraMessageTitle = findViewById(R.id.cameraMessageTitle)
        cameraMessageBody = findViewById(R.id.cameraMessageBody)
        cameraMessageButton = findViewById(R.id.cameraMessageButton)
        statusDot = findViewById(R.id.statusDot)
        statusTitle = findViewById(R.id.statusTitle)
        statusTextView = findViewById(R.id.statusTextView)
        streamEventTextView = findViewById(R.id.streamEventTextView)
        connectActions = findViewById(R.id.connectActions)
        reconnectButton = findViewById(R.id.reconnectButton)
        scanQrButton = findViewById(R.id.scanQrButton)
        discoverButton = findViewById(R.id.discoverButton)
        usbConnectButton = findViewById(R.id.usbConnectButton)
        adbButton = findViewById(R.id.adbButton)
        disconnectButton = findViewById(R.id.disconnectButton)
        changeDesktopButton = findViewById(R.id.changeDesktopButton)
        discoveryTextView = findViewById(R.id.discoveryTextView)
        desktopList = findViewById(R.id.desktopList)

        disconnectButton.setOnClickListener { returnToPreview() }
        scanQrButton.setOnClickListener {
            returnToPreview()
            qrScannerLauncher.launch(Intent(this, QRScannerActivity::class.java))
        }
        discoverButton.setOnClickListener { discoverDesktops() }
        usbConnectButton.setOnClickListener { connectTo(usbTarget()) }
        adbButton.setOnClickListener {
            connectTo(Target(UsbRelay.HOST, DEFAULT_PORT, getString(R.string.target_adb), Route.ADB))
        }
        reconnectButton.setOnClickListener {
            target?.let { connectTo(if (it.route == Route.ADB) usbTarget() else it) }
        }
        changeDesktopButton.setOnClickListener {
            showAllConnections = !showAllConnections
            render()
        }
        cameraMessageButton.setOnClickListener {
            when (cameraStatus) {
                CameraStatus.BLOCKED -> openAppSettings()
                CameraStatus.FAILED -> startCameraPipeline()
                else -> {
                    retryingPermission = true
                    cameraPermissionLauncher.launch(Manifest.permission.CAMERA)
                }
            }
        }
    }

    private fun stackSecondaryActions(stacked: Boolean) {
        findViewById<LinearLayout>(R.id.secondaryActions).orientation =
            if (stacked) LinearLayout.VERTICAL else LinearLayout.HORIZONTAL
        for (button in listOf(discoverButton, usbConnectButton)) {
            button.updateLayoutParams<LinearLayout.LayoutParams> {
                width = if (stacked) LinearLayout.LayoutParams.MATCH_PARENT else 0
                weight = if (stacked) 0f else 1f
            }
        }
    }

    private fun applyInsets() {
        val column = findViewById<View>(R.id.viewfinderColumn)
        val deck = findViewById<View>(R.id.connectionDeck)
        ViewCompat.setOnApplyWindowInsetsListener(findViewById(R.id.mainRoot)) { root, insets ->
            val safe =
                insets.getInsets(
                    WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout(),
                )
            if (isSideBySide(resources.configuration)) {
                val rtl = root.layoutDirection == View.LAYOUT_DIRECTION_RTL
                column.updatePadding(
                    left = if (rtl) 0 else safe.left,
                    top = safe.top,
                    right = if (rtl) safe.right else 0,
                    bottom = safe.bottom,
                )
                deck.updatePadding(
                    left = if (rtl) safe.left else 0,
                    top = safe.top,
                    right = if (rtl) 0 else safe.right,
                    bottom = safe.bottom,
                )
            } else {
                column.updatePadding(left = safe.left, top = safe.top, right = safe.right, bottom = 0)
                deck.updatePadding(left = safe.left, top = 0, right = safe.right, bottom = safe.bottom)
            }
            WindowInsetsCompat.CONSUMED
        }
    }

    private fun isSideBySide(configuration: Configuration) =
        configuration.screenWidthDp > configuration.screenHeightDp && configuration.screenWidthDp >= MIN_SIDE_BY_SIDE_DP

    private fun applyOrientation(configuration: Configuration) {
        val sideBySide = isSideBySide(configuration)
        val root = findViewById<LinearLayout>(R.id.mainRoot)
        val density = resources.displayMetrics.density
        root.orientation = if (sideBySide) LinearLayout.HORIZONTAL else LinearLayout.VERTICAL
        findViewById<View>(R.id.viewfinderColumn).updateLayoutParams<LinearLayout.LayoutParams> {
            width = if (sideBySide) 0 else LinearLayout.LayoutParams.MATCH_PARENT
            height = if (sideBySide) LinearLayout.LayoutParams.MATCH_PARENT else 0
        }
        val deckWidthDp =
            if (sideBySide) {
                (configuration.screenWidthDp * SIDE_DECK_FRACTION).coerceAtMost(MAX_SIDE_DECK_DP)
            } else {
                configuration.screenWidthDp.toFloat()
            }
        stackSecondaryActions(deckWidthDp / configuration.fontScale < MIN_PAIRED_BUTTONS_DP)
        val deck = findViewById<ConnectionDeck>(R.id.connectionDeck)
        deck.limitHeight = !sideBySide
        deck.updateLayoutParams<LinearLayout.LayoutParams> {
            width =
                if (sideBySide) (deckWidthDp * density).toInt() else LinearLayout.LayoutParams.MATCH_PARENT
            height =
                if (sideBySide) LinearLayout.LayoutParams.MATCH_PARENT else LinearLayout.LayoutParams.WRAP_CONTENT
        }
        ViewCompat.requestApplyInsets(root)
    }

    private fun streamConfig(): StreamConfig =
        StreamConfig(
            // Blank means preview only. Pairing always needs a tap in this screen.
            endpointHost = "",
            endpointPort = DEFAULT_PORT,
            resolution = parseResolution(intent.getStringExtra(EXTRA_RESOLUTION)),
            bitRateOverride =
                intent
                    .takeIf { it.hasExtra(EXTRA_BITRATE) }
                    ?.getIntExtra(EXTRA_BITRATE, 0)
                    ?.takeIf { it in MIN_BITRATE_OVERRIDE..MAX_BITRATE_OVERRIDE },
            fps =
                intent
                    .getIntExtra(EXTRA_FPS, DEFAULT_FPS)
                    .takeIf { it in SUPPORTED_FRAME_RATES }
                    ?: DEFAULT_FPS,
            codec = parseCodec(intent.getStringExtra(EXTRA_CODEC)),
        )

    private fun parseResolution(value: String?): StreamResolution =
        when (value?.lowercase()) {
            "480p", "sd" -> StreamResolution.SD_480P
            "1080p", "fullhd", "full_hd" -> StreamResolution.FULL_HD_1080P
            "1440p", "qhd" -> StreamResolution.QHD_1440P
            "2160p", "4k", "uhd" -> StreamResolution.UHD_2160P
            else -> StreamResolution.HD_720P
        }

    private fun parseCodec(value: String?): VideoCodec =
        when (value?.lowercase()) {
            "hevc", "h265", "h.265" -> VideoCodec.HEVC
            else -> VideoCodec.H264
        }

    private fun hasCameraPermission() =
        ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED

    private fun openAppSettings() {
        startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", packageName, null)))
    }

    private fun startCameraPipeline() {
        if (pipelineStarted) {
            if (linkStatus == LinkStatus.CONNECTED || linkStatus == LinkStatus.CONNECTING) {
                endConnection()
                connectWhenCameraRuns = target?.route == Route.NETWORK
                linkStatus = LinkStatus.IDLE
            }
            streamManager.stop()
        }
        pipelineStarted = true
        cameraReady = false
        cameraError = null
        streamEvent = null
        cameraStatus = CameraStatus.STARTING
        runCatching {
            streamManager.start()
            cameraController.start(
                previewView = previewView,
                targetResolution = streamManager.targetResolution(),
                targetFps = streamManager.targetFps(),
                onFrame = streamManager::handleCameraFrame,
                onError = ::onCameraError,
            )
        }.onFailure(::onCameraError)
        watchForStall()
        render()
    }

    private fun onCameraError(error: Throwable) {
        Log.e(TAG, "Camera pipeline failed", error)
        runOnUiThread {
            if (linkStatus == LinkStatus.CONNECTING || linkStatus == LinkStatus.CONNECTED) {
                endConnection()
                linkStatus = LinkStatus.FAILED
            }
            cameraError = error.message
            cameraStatus = CameraStatus.FAILED
            render()
        }
    }

    private fun watchForStall() {
        mainHandler.removeCallbacks(cameraStalled)
        mainHandler.postDelayed(cameraStalled, CAMERA_STALL_MS)
    }

    private fun onPreviewState(state: PreviewView.StreamState) {
        if (!pipelineStarted) {
            return
        }
        if (state == PreviewView.StreamState.STREAMING) {
            mainHandler.removeCallbacks(cameraStalled)
            cameraError = null
            cameraStatus = CameraStatus.RUNNING
            cameraReady = true
            val waiting = target
            if (connectWhenCameraRuns && waiting != null) {
                connectTo(waiting)
            }
        } else if (cameraStatus == CameraStatus.RUNNING) {
            cameraStatus = CameraStatus.STARTING
            watchForStall()
        }
        render()
    }

    private fun usbTarget() = Target(UsbRelay.HOST, 0, getString(R.string.target_usb), Route.ACCESSORY)

    private fun returnToPreview() {
        endConnection()
        target = null
        linkStatus = LinkStatus.IDLE
        showAllConnections = false
        render()
    }

    private fun endConnection() {
        connectAttempt++
        connectWhenCameraRuns = false
        streamEvent = null
        usbSession?.close()
        usbSession = null
        if (linkStatus == LinkStatus.CONNECTED || linkStatus == LinkStatus.CONNECTING) {
            streamManager.disconnect()
        }
    }

    private fun connectTo(next: Target) {
        endConnection()
        target = next
        usbFailure = null
        showAllConnections = false
        if (!cameraReady || cameraStatus == CameraStatus.FAILED) {
            connectWhenCameraRuns = true
            linkStatus = LinkStatus.IDLE
            render()
            return
        }

        connectWhenCameraRuns = false
        linkStatus = LinkStatus.CONNECTING
        render()
        if (next.route == Route.ACCESSORY) {
            val session = UsbAccessorySession(
                this,
                onPermitted = { openRelay -> connectTransport(next.host, openRelay) },
                onFailure = { failure ->
                    usbFailure = failure
                    endConnection()
                    linkStatus = if (linkStatus == LinkStatus.CONNECTED) LinkStatus.LOST else LinkStatus.FAILED
                    render()
                },
            )
            usbSession = session
            session.start()
        } else {
            connectTransport(next.host) { next.port }
        }
    }

    private fun connectTransport(host: String, port: () -> Int) {
        val attempt = connectAttempt
        val connection = streamManager.beginConnection(host, port)
        connectExecutor.execute {
            val connected =
                runCatching { connection?.get() == true }
                    .onFailure { Log.w(TAG, "Connection attempt failed", it) }
                    .getOrDefault(false)
            runOnUiThread {
                if (!isDestroyed && attempt == connectAttempt) {
                    if (!connected) endConnection()
                    linkStatus = if (connected) LinkStatus.CONNECTED else LinkStatus.FAILED
                    streamEvent = null
                    render()
                }
            }
        }
    }

    /** Connection attempts report their own result, so only a dropped link is left to notice here. */
    private fun checkLink() {
        if (linkStatus == LinkStatus.CONNECTED && !streamManager.isConnected()) {
            usbSession?.close()
            usbSession = null
            linkStatus = LinkStatus.LOST
        }
    }

    private fun discoverDesktops() {
        discovering = true
        discoveryMessage = null
        desktopList.removeAllViews()
        render()

        val appContext = applicationContext
        thread(name = "phonecam-discovery") {
            val desktops =
                runCatching { findDesktops(appContext) }
                    .onFailure { Log.w(TAG, "Desktop discovery failed", it) }
                    .getOrDefault(emptyList())
            runOnUiThread {
                if (!isDestroyed) {
                    discovering = false
                    showDesktops(desktops.distinctBy { it.host to it.port })
                    render()
                }
            }
        }
    }

    private fun showDesktops(desktops: List<QrConnectionInfo>) {
        desktopList.removeAllViews()
        discoveryMessage =
            if (desktops.isEmpty()) {
                getString(R.string.discovery_empty)
            } else {
                resources.getQuantityString(R.plurals.discovery_found, desktops.size, desktops.size)
            }
        for (desktop in desktops) {
            val row = layoutInflater.inflate(R.layout.item_desktop, desktopList, false)
            row.findViewById<TextView>(R.id.desktopName).text = desktop.deviceName
            row.findViewById<TextView>(R.id.desktopAddress).text =
                getString(R.string.target_address, desktop.host, desktop.port)
            ViewCompat.replaceAccessibilityAction(
                row,
                AccessibilityActionCompat.ACTION_CLICK,
                getString(R.string.desktop_row_action),
                null,
            )
            row.setOnClickListener { connectTo(desktop.toTarget()) }
            desktopList.addView(row)
        }
    }

    private fun onStreamEvent(event: String) {
        Log.i(TAG, event)
        runOnUiThread {
            streamEvent = event
            checkLink()
            render()
        }
    }

    private fun render() {
        if (isDestroyed) {
            return
        }
        renderFacts()
        renderCameraMessage()
        renderLink()

        val connecting = linkStatus == LinkStatus.CONNECTING
        val linked = linkStatus == LinkStatus.CONNECTED || connecting
        val canReconnect = target != null && !linked && !connectWhenCameraRuns
        reconnectButton.isVisible = canReconnect && !showAllConnections
        adbButton.isVisible = reconnectButton.isVisible && target?.route != Route.NETWORK &&
            (linkStatus == LinkStatus.FAILED || linkStatus == LinkStatus.LOST)
        reconnectButton.setText(
            when {
                target?.route == Route.ADB -> R.string.action_retry_usb
                linkStatus == LinkStatus.FAILED -> R.string.action_try_again
                else -> R.string.action_reconnect
            },
        )
        connectActions.isVisible = !linked && !canReconnect || showAllConnections
        disconnectButton.isVisible = linked || connectWhenCameraRuns
        disconnectButton.setText(
            if (linkStatus == LinkStatus.CONNECTED) R.string.action_disconnect else R.string.action_cancel,
        )
        changeDesktopButton.isVisible = linked && !connecting || canReconnect
        changeDesktopButton.setText(
            if (showAllConnections) R.string.action_keep_desktop else R.string.action_change_desktop,
        )
        discoverButton.isEnabled = !discovering
        discoverButton.setText(if (discovering) R.string.action_finding else R.string.action_find)
        discoveryTextView.showOrHide(discoveryMessage)
    }

    private fun renderFacts() {
        val running = cameraStatus == CameraStatus.RUNNING
        cameraStateTextView.isVisible = running
        if (running) {
            val facts =
                getString(
                    R.string.camera_facts,
                    getString(if (frontCamera) R.string.camera_front else R.string.camera_back),
                    streamManager.targetResolution().height,
                    streamManager.targetFps(),
                )
            if (cameraStateTextView.text.toString() != facts) {
                cameraStateTextView.text = facts
            }
            cameraStateTextView.contentDescription =
                getString(
                    R.string.camera_facts_spoken,
                    getString(if (frontCamera) R.string.camera_front_spoken else R.string.camera_back_spoken),
                    streamManager.targetResolution().height,
                    streamManager.targetFps(),
                )
        }
    }

    private fun renderCameraMessage() {
        cameraMessage.isVisible = cameraStatus != CameraStatus.RUNNING
        cameraMessageTitle.setText(
            when (cameraStatus) {
                CameraStatus.NEEDS_PERMISSION, CameraStatus.BLOCKED -> R.string.camera_permission_title
                CameraStatus.FAILED -> R.string.camera_failed_title
                else -> R.string.camera_starting
            },
        )
        cameraMessageBody.showOrHide(
            when (cameraStatus) {
                CameraStatus.NEEDS_PERMISSION -> getString(R.string.camera_permission_body)
                CameraStatus.BLOCKED -> getString(R.string.camera_permission_blocked_body)
                CameraStatus.FAILED -> cameraError ?: getString(R.string.camera_failed_body)
                else -> null
            },
        )
        val action =
            when (cameraStatus) {
                CameraStatus.NEEDS_PERMISSION -> R.string.action_allow_camera
                CameraStatus.BLOCKED -> R.string.action_open_settings
                CameraStatus.FAILED -> R.string.action_restart_camera
                else -> null
            }
        cameraMessageButton.isVisible = action != null
        action?.let(cameraMessageButton::setText)
    }

    private fun renderLink() {
        val label = target?.label.orEmpty()
        val title: Int
        @ColorRes val color: Int
        val detail: String
        when (linkStatus) {
            LinkStatus.IDLE -> {
                title = R.string.status_not_connected
                color = R.color.text_secondary
                detail =
                    if (connectWhenCameraRuns) {
                        getString(R.string.detail_waiting_for_camera, label)
                    } else {
                        getString(R.string.detail_pick_desktop)
                    }
            }
            LinkStatus.CONNECTING -> {
                title = R.string.status_connecting
                color = R.color.amber
                detail = getString(R.string.detail_connecting, label)
            }
            LinkStatus.CONNECTED -> {
                title = R.string.status_connected
                color = R.color.mint
                val linked = getString(R.string.detail_connected, label)
                detail = if (sendsUprightPicture()) linked else "$linked ${getString(R.string.detail_hold_sideways)}"
            }
            LinkStatus.LOST -> {
                title = R.string.status_lost
                color = R.color.coral
                detail = getString(R.string.detail_lost, label)
            }
            LinkStatus.FAILED -> {
                title = R.string.status_failed
                color = R.color.coral
                detail =
                    when (target?.route) {
                        Route.ACCESSORY -> getString(
                            when (usbFailure) {
                                UsbAccessorySession.Failure.DENIED -> R.string.detail_usb_denied
                                UsbAccessorySession.Failure.DETACHED -> R.string.detail_usb_detached
                                else -> R.string.detail_failed_usb
                            },
                        )
                        Route.ADB -> getString(R.string.detail_failed_adb)
                        else -> getString(R.string.detail_failed_network, label)
                    }
            }
        }
        statusTitle.setText(title)
        statusDot.imageTintList = ColorStateList.valueOf(ContextCompat.getColor(this, color))
        if (statusTextView.text.toString() != detail) {
            statusTextView.text = detail
        }
        streamEventTextView.showOrHide(
            streamEvent.takeIf {
                linkStatus == LinkStatus.CONNECTED ||
                    linkStatus == LinkStatus.LOST ||
                    cameraStatus == CameraStatus.FAILED
            },
        )
    }

    /** Frames leave in sensor orientation, so only one way of holding the phone sends an upright picture. */
    private fun sendsUprightPicture(): Boolean =
        runCatching {
            val facing =
                if (frontCamera) CameraCharacteristics.LENS_FACING_FRONT else CameraCharacteristics.LENS_FACING_BACK
            val manager = getSystemService(CAMERA_SERVICE) as CameraManager
            val sensor =
                manager.cameraIdList
                    .map(manager::getCameraCharacteristics)
                    .first { it.get(CameraCharacteristics.LENS_FACING) == facing }
                    .get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0
            val display = ContextCompat.getDisplayOrDefault(this).rotation * DEGREES_PER_ROTATION
            (if (frontCamera) sensor + display else sensor - display + FULL_TURN) % FULL_TURN == 0
        }.getOrDefault(true)

    private fun TextView.showOrHide(value: String?) {
        if (value != null && text.toString() != value) {
            text = value
        }
        isVisible = value != null
    }

    private fun QrConnectionInfo.toTarget() = Target(host, port, deviceName)

    private fun Bundle.restoreTarget(): Target? {
        if (getBoolean(STATE_USB)) return usbTarget()
        val host = getString(STATE_HOST) ?: return null
        return Target(host, getInt(STATE_PORT), getString(STATE_LABEL) ?: host)
    }

    companion object {
        private const val TAG = "PhoneCamAndroid"

        private const val DEFAULT_PORT = 7878
        private const val DEFAULT_FPS = 30
        private const val MIN_BITRATE_OVERRIDE = 500_000
        private const val MAX_BITRATE_OVERRIDE = 80_000_000
        private val SUPPORTED_FRAME_RATES = setOf(15, 30, 60)

        private const val DEGREES_PER_ROTATION = 90
        private const val FULL_TURN = 360
        private const val CAMERA_STALL_MS = 6_000L
        private const val MIN_PAIRED_BUTTONS_DP = 345f
        private const val MIN_SIDE_BY_SIDE_DP = 480
        private const val SIDE_DECK_FRACTION = 0.44f
        private const val MAX_SIDE_DECK_DP = 380f

        private const val STATE_HOST = "target_host"
        private const val STATE_PORT = "target_port"
        private const val STATE_LABEL = "target_label"
        private const val STATE_USB = "target_usb"

        const val EXTRA_RESOLUTION = "phonecam.resolution"
        const val EXTRA_BITRATE = "phonecam.bitrate"
        const val EXTRA_CODEC = "phonecam.codec"
        const val EXTRA_FPS = "phonecam.fps"

        private fun findDesktops(context: Context): List<QrConnectionInfo> {
            val wifiManager = context.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            val multicastLock =
                wifiManager?.createMulticastLock("phonecam-mdns")?.apply {
                    setReferenceCounted(false)
                    acquire()
                }
            return try {
                StreamManager.discoverDesktops()
            } finally {
                multicastLock?.takeIf { it.isHeld }?.release()
            }
        }
    }
}

/** Scrolling connection controls that always leave room for the viewfinder above them. */
class ConnectionDeck
    @JvmOverloads
    constructor(
        context: Context,
        attrs: AttributeSet? = null,
    ) : ScrollView(context, attrs) {
        var limitHeight = true

        override fun onMeasure(
            widthMeasureSpec: Int,
            heightMeasureSpec: Int,
        ) {
            val available = MeasureSpec.getSize(heightMeasureSpec)
            val spec =
                if (limitHeight && available > 0) {
                    MeasureSpec.makeMeasureSpec((available * MAX_HEIGHT_FRACTION).toInt(), MeasureSpec.AT_MOST)
                } else {
                    heightMeasureSpec
                }
            super.onMeasure(widthMeasureSpec, spec)
        }

        private companion object {
            const val MAX_HEIGHT_FRACTION = 0.62f
        }
    }
