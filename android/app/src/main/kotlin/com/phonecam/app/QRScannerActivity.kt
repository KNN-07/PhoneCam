package com.phonecam.app

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Bundle
import android.provider.Settings
import android.util.Log
import android.view.View
import android.widget.Button
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.annotation.OptIn
import androidx.appcompat.app.AppCompatActivity
import androidx.camera.core.CameraSelector
import androidx.camera.core.ExperimentalGetImage
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.isVisible
import androidx.core.view.updatePadding
import com.google.mlkit.vision.barcode.BarcodeScannerOptions
import com.google.mlkit.vision.barcode.BarcodeScanning
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.common.InputImage
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

class QRScannerActivity : AppCompatActivity() {
    private enum class Mode { SCANNING, NEEDS_PERMISSION, BLOCKED, FAILED }

    private lateinit var previewView: PreviewView
    private lateinit var reticle: View
    private lateinit var titleTextView: TextView
    private lateinit var hintTextView: TextView
    private lateinit var actionButton: Button

    private val analysisExecutor: ExecutorService = Executors.newSingleThreadExecutor()
    private var cameraProvider: ProcessCameraProvider? = null
    private var preview: Preview? = null
    private var analysis: ImageAnalysis? = null
    private var mode = Mode.SCANNING
    private var retryingPermission = false

    @Volatile
    private var didReturnResult = false

    private val restoreHint = Runnable { showHint(R.string.scan_hint) }

    private val scannerDelegate =
        lazy {
            BarcodeScanning.getClient(
                BarcodeScannerOptions.Builder()
                    .setBarcodeFormats(Barcode.FORMAT_QR_CODE)
                    .build(),
            )
        }
    private val scanner by scannerDelegate

    private val cameraPermissionLauncher =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            if (granted) {
                startScannerCamera()
            } else {
                val canAsk = shouldShowRequestPermissionRationale(Manifest.permission.CAMERA)
                show(if (retryingPermission && !canAsk) Mode.BLOCKED else Mode.NEEDS_PERMISSION)
            }
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        WindowCompat.setDecorFitsSystemWindows(window, false)
        setContentView(R.layout.activity_qr_scanner)

        previewView = findViewById(R.id.qrPreviewView)
        reticle = findViewById(R.id.qrScannerReticle)
        titleTextView = findViewById(R.id.qrScannerTitle)
        hintTextView = findViewById(R.id.qrScannerHintText)
        actionButton = findViewById(R.id.qrScannerActionButton)
        applyInsets()

        setResult(RESULT_CANCELED)
        findViewById<View>(R.id.qrScannerCancelButton).setOnClickListener { finish() }
        actionButton.setOnClickListener {
            when (mode) {
                Mode.BLOCKED ->
                    startActivity(
                        Intent(
                            Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                            Uri.fromParts("package", packageName, null),
                        ),
                    )
                Mode.FAILED -> startScannerCamera()
                else -> {
                    retryingPermission = true
                    cameraPermissionLauncher.launch(Manifest.permission.CAMERA)
                }
            }
        }

        if (hasCameraPermission()) {
            startScannerCamera()
        } else {
            show(Mode.NEEDS_PERMISSION)
            if (savedInstanceState == null) {
                cameraPermissionLauncher.launch(Manifest.permission.CAMERA)
            }
        }
    }

    override fun onStart() {
        super.onStart()
        if ((mode == Mode.BLOCKED || mode == Mode.NEEDS_PERMISSION) && hasCameraPermission()) {
            startScannerCamera()
        }
    }

    override fun onDestroy() {
        hintTextView.removeCallbacks(restoreHint)
        unbindOwnUseCases()
        if (scannerDelegate.isInitialized()) {
            scanner.close()
        }
        analysisExecutor.shutdown()
        super.onDestroy()
    }

    private fun applyInsets() {
        val header = findViewById<View>(R.id.qrScannerHeader)
        val panel = findViewById<View>(R.id.qrScannerPanel)
        val space = (PANEL_PADDING_DP * resources.displayMetrics.density).toInt()
        ViewCompat.setOnApplyWindowInsetsListener(findViewById(android.R.id.content)) { _, insets ->
            val safe =
                insets.getInsets(
                    WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout(),
                )
            header.updatePadding(left = safe.left, top = safe.top, right = safe.right)
            panel.updatePadding(space + safe.left, space, space + safe.right, space + safe.bottom)
            WindowInsetsCompat.CONSUMED
        }
    }

    private fun hasCameraPermission() =
        ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED

    private fun show(next: Mode) {
        mode = next
        val scanning = next == Mode.SCANNING
        hintTextView.removeCallbacks(restoreHint)
        reticle.isVisible = scanning
        titleTextView.isVisible = !scanning
        actionButton.isVisible = !scanning
        when (next) {
            Mode.SCANNING -> showHint(R.string.scan_hint)
            Mode.NEEDS_PERMISSION -> {
                titleTextView.setText(R.string.camera_permission_title)
                showHint(R.string.scan_permission_body)
                actionButton.setText(R.string.action_allow_camera)
            }
            Mode.BLOCKED -> {
                titleTextView.setText(R.string.camera_permission_title)
                showHint(R.string.camera_permission_blocked_body)
                actionButton.setText(R.string.action_open_settings)
            }
            Mode.FAILED -> {
                titleTextView.setText(R.string.scan_failed_title)
                showHint(R.string.camera_failed_body)
                actionButton.setText(R.string.action_restart_camera)
            }
        }
    }

    private fun showHint(text: Int) {
        val value = getString(text)
        if (hintTextView.text.toString() != value) {
            hintTextView.text = value
        }
    }

    private fun startScannerCamera() {
        show(Mode.SCANNING)
        val providerFuture = ProcessCameraProvider.getInstance(this)
        providerFuture.addListener(
            {
                if (!isDestroyed && !isFinishing) {
                    runCatching { bindScanner(providerFuture.get()) }
                        .onFailure {
                            Log.e(TAG, "Failed to start QR scanner camera", it)
                            unbindOwnUseCases()
                            show(Mode.FAILED)
                        }
                }
            },
            ContextCompat.getMainExecutor(this),
        )
    }

    private fun bindScanner(provider: ProcessCameraProvider) {
        unbindOwnUseCases()
        cameraProvider = provider
        val selector =
            if (provider.hasCamera(CameraSelector.DEFAULT_BACK_CAMERA)) {
                CameraSelector.DEFAULT_BACK_CAMERA
            } else {
                CameraSelector.DEFAULT_FRONT_CAMERA
            }
        val newPreview =
            Preview.Builder()
                .build()
                .also { it.setSurfaceProvider(previewView.surfaceProvider) }
        val newAnalysis =
            ImageAnalysis.Builder()
                .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                .build()
                .also { it.setAnalyzer(analysisExecutor, ::analyzeFrame) }
        preview = newPreview
        analysis = newAnalysis
        provider.bindToLifecycle(this, selector, newPreview, newAnalysis)
    }

    /**
     * The camera provider is shared by the whole process, so unbinding everything here
     * would also remove the main screen's stream.
     */
    private fun unbindOwnUseCases() {
        analysis?.clearAnalyzer()
        val owned = listOfNotNull(preview, analysis)
        if (owned.isNotEmpty()) {
            cameraProvider?.unbind(*owned.toTypedArray())
        }
        preview = null
        analysis = null
    }

    @OptIn(ExperimentalGetImage::class)
    private fun analyzeFrame(imageProxy: ImageProxy) {
        val mediaImage = imageProxy.image
        if (didReturnResult || mediaImage == null) {
            imageProxy.close()
            return
        }

        runCatching {
            scanner.process(InputImage.fromMediaImage(mediaImage, imageProxy.imageInfo.rotationDegrees))
        }.onFailure {
            Log.w(TAG, "QR scanner frame processing failed", it)
            imageProxy.close()
        }.onSuccess { task ->
            task
                .addOnSuccessListener { barcodes -> onCodes(barcodes.mapNotNull { it.rawValue }) }
                .addOnFailureListener { Log.w(TAG, "QR scanner frame processing failed", it) }
                .addOnCompleteListener { imageProxy.close() }
        }
    }

    private fun onCodes(codes: List<String>) {
        if (codes.isEmpty() || didReturnResult || isFinishing || isDestroyed) {
            return
        }
        val uri =
            codes.firstOrNull { it.startsWith(URI_PREFIX) && StreamManager.parseQrConnectionUri(it) != null }
        if (uri == null) {
            showHint(R.string.scan_wrong_code)
            hintTextView.removeCallbacks(restoreHint)
            hintTextView.postDelayed(restoreHint, WRONG_CODE_MS)
            return
        }
        didReturnResult = true
        setResult(RESULT_OK, Intent().putExtra(EXTRA_QR_URI, uri))
        finish()
    }

    companion object {
        private const val TAG = "QRScannerActivity"
        private const val URI_PREFIX = "phonecam://"
        private const val WRONG_CODE_MS = 3_000L
        private const val PANEL_PADDING_DP = 20
        const val EXTRA_QR_URI = "phonecam.qr_uri"
    }
}
