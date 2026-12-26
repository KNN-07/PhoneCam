package com.phonecam.app

import android.content.Context
import android.graphics.ImageFormat
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.os.Looper
import android.util.Log
import android.util.Range
import android.util.Size
import androidx.camera.camera2.interop.Camera2CameraInfo
import androidx.camera.camera2.interop.Camera2Interop
import androidx.camera.camera2.interop.ExperimentalCamera2Interop
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.core.content.ContextCompat
import androidx.lifecycle.LifecycleOwner
import java.util.concurrent.Executors

internal fun supportsExactRate(
    fps: Int,
    fixedRates: Set<Int>,
    minimumFrameDurationNs: Long,
): Boolean =
    fps > 0 && fps in fixedRates &&
        // Camera HALs may round a fractional nanosecond up.
        minimumFrameDurationNs <= (1_000_000_000L + fps - 1) / fps

class CameraController(
    private val context: Context,
    private val lifecycleOwner: LifecycleOwner,
) {
    private val mainExecutor = ContextCompat.getMainExecutor(context)
    private val analysisExecutor = Executors.newSingleThreadExecutor()
    private val manager = context.getSystemService(Context.CAMERA_SERVICE) as CameraManager

    private var cameraProvider: ProcessCameraProvider? = null
    private var generation = 0L
    private var released = false
    private var preview: Preview? = null
    @Volatile private var analysis: ImageAnalysis? = null
    @Volatile private var usingFrontCamera = false
    internal var onStarted: ((Boolean) -> Unit)? = null
    internal var onStartFailed: (() -> Unit)? = null

    fun start(
        previewView: PreviewView,
        targetResolution: Size,
        targetFps: Int,
        onFrame: (ImageProxy) -> Unit,
        onError: (Throwable) -> Unit = {},
    ) {
        check(!released) { "Camera controller has been released" }
        val request = ++generation
        val providerFuture = ProcessCameraProvider.getInstance(context)
        providerFuture.addListener(
            {
                if (request == generation && !released) {
                    runCatching {
                        val provider = providerFuture.get()
                        cameraProvider = provider
                        val front = !provider.hasCamera(CameraSelector.DEFAULT_BACK_CAMERA)
                        bindUseCases(front, previewView, targetResolution, targetFps, onFrame)
                        onStarted?.invoke(front)
                    }.onFailure {
                        Log.e(TAG, "Failed to start CameraX", it)
                        onStartFailed?.invoke()
                        onError(it)
                    }
                }
            },
            mainExecutor,
        )
    }

    fun switchCamera(
        useFrontCamera: Boolean,
        previewView: PreviewView,
        targetResolution: Size,
        targetFps: Int,
        onFrame: (ImageProxy) -> Unit,
    ): Boolean {
        check(Looper.myLooper() == Looper.getMainLooper()) { "Camera switches must run on the main thread" }
        bindUseCases(useFrontCamera, previewView, targetResolution, targetFps, onFrame)
        return usingFrontCamera
    }

    fun isUsingFrontCamera(): Boolean = usingFrontCamera

    @androidx.annotation.OptIn(ExperimentalCamera2Interop::class)
    private fun bindUseCases(
        useFrontCamera: Boolean,
        previewView: PreviewView,
        targetResolution: Size,
        targetFps: Int,
        onFrame: (ImageProxy) -> Unit,
    ) {
        val provider = checkNotNull(cameraProvider) { "Camera provider is not initialized" }
        val cameraSelector = selector(useFrontCamera)
        check(discoverExactCaptureProfiles(useFrontCamera).any { (resolution, fps) ->
            fps == targetFps && resolution.width == targetResolution.width && resolution.height == targetResolution.height
        }) { "Camera does not support ${targetResolution}@${targetFps}" }

        val exactResolution =
            ResolutionSelector.Builder()
                .setResolutionStrategy(ResolutionStrategy(targetResolution, ResolutionStrategy.FALLBACK_RULE_NONE))
                .build()
        val fpsRange = Range(targetFps, targetFps)
        // Only analysis supplies encoder pixels. A second full-resolution preview can
        // exceed the camera's supported stream combinations, especially at 4K.
        val previewBuilder = Preview.Builder()
        Camera2Interop.Extender(previewBuilder)
            .setCaptureRequestOption(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, fpsRange)
        val newPreview = previewBuilder.build().also { it.setSurfaceProvider(previewView.surfaceProvider) }
        val analysisBuilder =
            ImageAnalysis.Builder()
                .setResolutionSelector(exactResolution)
                .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
        Camera2Interop.Extender(analysisBuilder)
            .setCaptureRequestOption(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, fpsRange)
        val newAnalysis = analysisBuilder.build()
        newAnalysis.setAnalyzer(analysisExecutor) { image ->
            if (analysis === newAnalysis) onFrame(image) else image.close()
        }

        val previousPreview = preview
        val previousAnalysis = analysis
        val previousFront = usingFrontCamera
        analysis = null
        preview = null
        if (previousPreview != null && previousAnalysis != null) {
            provider.unbind(previousPreview, previousAnalysis)
        }
        try {
            provider.bindToLifecycle(lifecycleOwner, cameraSelector, newPreview, newAnalysis)
            val bound = newAnalysis.resolutionInfo?.resolution
            check(bound == targetResolution) { "CameraX bound $bound, expected $targetResolution" }
            usingFrontCamera = useFrontCamera
            preview = newPreview
            analysis = newAnalysis
            previousAnalysis?.clearAnalyzer()
        } catch (failure: Throwable) {
            newAnalysis.clearAnalyzer()
            provider.unbind(newPreview, newAnalysis)
            if (previousPreview != null && previousAnalysis != null) {
                runCatching {
                    provider.bindToLifecycle(lifecycleOwner, selector(previousFront), previousPreview, previousAnalysis)
                    preview = previousPreview
                    analysis = previousAnalysis
                }.onFailure {
                    previousAnalysis.clearAnalyzer()
                    failure.addSuppressed(it)
                }
            }
            throw failure
        }
    }

    internal fun hasBinding(): Boolean = analysis != null

    private fun selector(front: Boolean) =
        if (front) CameraSelector.DEFAULT_FRONT_CAMERA else CameraSelector.DEFAULT_BACK_CAMERA

    @androidx.annotation.OptIn(ExperimentalCamera2Interop::class)
    private fun cameraId(front: Boolean): String? {
        val provider = cameraProvider
        if (provider != null) {
            val info = selector(front).filter(provider.availableCameraInfos).firstOrNull() ?: return null
            return Camera2CameraInfo.from(info).cameraId
        }
        val facing = if (front) CameraCharacteristics.LENS_FACING_FRONT else CameraCharacteristics.LENS_FACING_BACK
        return manager.cameraIdList.firstOrNull {
            manager.getCameraCharacteristics(it).get(CameraCharacteristics.LENS_FACING) == facing
        }
    }

    fun discoverExactCaptureProfiles(useFrontCamera: Boolean = false): Set<Pair<StreamResolution, Int>> {
        val characteristics = manager.getCameraCharacteristics(cameraId(useFrontCamera) ?: return emptySet())
        val map = characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: return emptySet()
        val sizes = map.getOutputSizes(ImageFormat.YUV_420_888)?.toSet().orEmpty()
        val fixedRates =
            characteristics.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
                ?.filter { it.lower == it.upper }
                ?.map { it.lower }
                ?.toSet().orEmpty()
        return buildSet {
            for (resolution in StreamResolution.entries) {
                val size = Size(resolution.width, resolution.height)
                if (size !in sizes) continue
                val minimumDuration = map.getOutputMinFrameDuration(ImageFormat.YUV_420_888, size)
                for (fps in listOf(15, 30, 60)) {
                    if (supportsExactRate(fps, fixedRates, minimumDuration)) add(resolution to fps)
                }
            }
        }
    }

    fun stop() {
        generation++
        val oldAnalysis = analysis
        analysis = null
        oldAnalysis?.clearAnalyzer()
        cameraProvider?.unbind(*listOfNotNull(preview, oldAnalysis).toTypedArray())
        preview = null
        usingFrontCamera = false
    }

    fun release() {
        released = true
        stop()
        onStarted = null
        onStartFailed = null
        analysisExecutor.shutdown()
    }

    companion object {
        private const val TAG = "CameraController"
    }
}
