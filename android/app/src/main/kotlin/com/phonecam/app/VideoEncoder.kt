package com.phonecam.app

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.util.Log
import androidx.camera.core.ImageProxy
import java.nio.ByteBuffer

internal fun copyYuvPlane(
    source: ByteBuffer,
    sourceRowStride: Int,
    sourcePixelStride: Int,
    destination: ByteBuffer,
    destinationRowStride: Int,
    destinationPixelStride: Int,
    width: Int,
    height: Int,
) {
    val input = source.duplicate()
    val output = destination.duplicate()
    val inputStart = input.position()
    val outputStart = output.position()
    for (row in 0 until height) {
        val src = inputStart + row * sourceRowStride
        val dst = outputStart + row * destinationRowStride
        if (sourcePixelStride == 1 && destinationPixelStride == 1) {
            input.limit(src + width)
            input.position(src)
            output.position(dst)
            output.put(input)
        } else {
            for (column in 0 until width) {
                output.put(dst + column * destinationPixelStride, input.get(src + column * sourcePixelStride))
            }
        }
    }
}

class VideoEncoder(
    private val codec: VideoCodec = VideoCodec.H264,
    private val width: Int = 1280,
    private val height: Int = 720,
    private val bitRate: Int = 4_000_000,
    private val frameRate: Int = 30,
    private val iFrameIntervalSec: Int = 2,
    private val onNalUnitReady: (nalUnit: ByteArray, ptsUs: Long, isKeyframe: Boolean) -> Unit,
) {
    private var mediaCodec: MediaCodec? = null
    private val bufferInfo = MediaCodec.BufferInfo()
    private var codecConfig: ByteArray? = null

    @Synchronized
    fun start() {
        if (mediaCodec != null) return
        val profile = StreamProfile(codec, width, height, frameRate)
        val mime = mimeType(codec)
        var failure: Exception? = null
        for (info in encoders().filter { supports(it, profile, bitRate) }) {
            var instance: MediaCodec? = null
            try {
                val capabilities = info.getCapabilitiesForType(mime)
                val format = MediaFormat.createVideoFormat(mime, width, height).apply {
                    setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible)
                    setInteger(MediaFormat.KEY_BIT_RATE, bitRate)
                    setInteger(MediaFormat.KEY_FRAME_RATE, frameRate)
                    setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, iFrameIntervalSec)
                    val cbr = MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR
                    if (capabilities.encoderCapabilities.isBitrateModeSupported(cbr)) {
                        setInteger(MediaFormat.KEY_BITRATE_MODE, cbr)
                    }
                    setInteger(MediaFormat.KEY_PROFILE, checkNotNull(codecProfile(codec, capabilities)))
                    if (Build.VERSION.SDK_INT >= 29) setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                }
                instance = MediaCodec.createByCodecName(info.name)
                instance.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                instance.start()
                mediaCodec = instance
                return
            } catch (error: Exception) {
                failure = error
                runCatching { instance?.release() }
                Log.w(TAG, "Failed to start ${info.name} for $profile", error)
            }
        }
        throw IllegalStateException("No encoder could start $profile at ${bitRate}bps", failure)
    }

    @Synchronized
    fun encode(imageProxy: ImageProxy) {
        val codec = mediaCodec ?: return
        if (imageProxy.width != width || imageProxy.height != height) return
        drainOutput(codec)
        val index = codec.dequeueInputBuffer(0)
        if (index < 0) return
        val ptsUs = imageProxy.imageInfo.timestamp / 1_000
        try {
            // Flexible YUV may be planar, interleaved, or padded. The codec owns
            // these planes until the index is queued, including on copy failure.
            val target = checkNotNull(codec.getInputImage(index)) { "Missing flexible YUV input image" }
            val planes = target.planes
            val source = imageProxy.planes
            for (plane in 0..2) {
                val divisor = if (plane == 0) 1 else 2
                val input = source[plane]
                val output = planes[plane]
                copyYuvPlane(
                    input.buffer, input.rowStride, input.pixelStride,
                    output.buffer, output.rowStride, output.pixelStride,
                    width / divisor, height / divisor,
                )
            }
        } catch (failure: Throwable) {
            runCatching { codec.queueInputBuffer(index, 0, 0, ptsUs, 0) }
            throw failure
        }
        codec.queueInputBuffer(index, 0, width * height * 3 / 2, ptsUs, 0)
        drainOutput(codec)
    }

    @Synchronized
    fun stop() {
        val instance = mediaCodec ?: return
        mediaCodec = null
        codecConfig = null
        runCatching { instance.stop() }.onFailure { Log.w(TAG, "Encoder stop failed", it) }
        runCatching { instance.release() }.onFailure { Log.w(TAG, "Encoder release failed", it) }
    }

    @Synchronized
    fun requestKeyFrame() {
        val instance = mediaCodec ?: return
        runCatching {
            instance.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) })
        }.onFailure { Log.w(TAG, "Failed to request keyframe", it) }
    }

    private fun drainOutput(instance: MediaCodec) {
        while (true) {
            val index = instance.dequeueOutputBuffer(bufferInfo, 0)
            when {
                index >= 0 -> {
                    try {
                        if (bufferInfo.size == 0) continue
                        val buffer = checkNotNull(instance.getOutputBuffer(index))
                        buffer.position(bufferInfo.offset)
                        buffer.limit(bufferInfo.offset + bufferInfo.size)
                        val payload = readAnnexB(buffer)
                        if (bufferInfo.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) {
                            if (EncodedNalUnit.hasParameterSets(payload, codec)) codecConfig = payload
                            continue
                        }
                        val keyframe = bufferInfo.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0
                        val frame = EncodedNalUnit.prefixParameterSets(codecConfig, payload, keyframe, codec)
                        onNalUnitReady(frame, bufferInfo.presentationTimeUs, keyframe)
                    } finally {
                        instance.releaseOutputBuffer(index, false)
                    }
                }
                index == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                    val format = instance.outputFormat
                    val config = listOfNotNull(format.getByteBuffer("csd-0"), format.getByteBuffer("csd-1"))
                        .fold(ByteArray(0)) { result, buffer -> result + readAnnexB(buffer.duplicate()) }
                    if (EncodedNalUnit.hasParameterSets(config, codec)) codecConfig = config
                }
                else -> return
            }
        }
    }

    private fun readAnnexB(buffer: ByteBuffer): ByteArray {
        val bytes = ByteArray(buffer.remaining())
        buffer.get(bytes)
        return EncodedNalUnit.toAnnexB(bytes, codec)
    }

    companion object {
        private const val TAG = "VideoEncoder"

        internal fun encoders(): List<MediaCodecInfo> =
            MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
                .filter { it.isEncoder }
                .sortedByDescending { if (Build.VERSION.SDK_INT >= 29) it.isHardwareAccelerated else true }

        internal fun supports(info: MediaCodecInfo, profile: StreamProfile, bitrate: Int): Boolean =
            runCatching {
                val mime = mimeType(profile.codec)
                if (mime !in info.supportedTypes) return false
                val capabilities = info.getCapabilitiesForType(mime)
                val video = capabilities.videoCapabilities ?: return false
                codecProfile(profile.codec, capabilities) != null &&
                    MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible in capabilities.colorFormats &&
                    video.areSizeAndRateSupported(profile.width, profile.height, profile.fps.toDouble()) &&
                    bitrate in video.bitrateRange
            }.getOrDefault(false)

        private fun codecProfile(codec: VideoCodec, caps: MediaCodecInfo.CodecCapabilities): Int? {
            val accepted = when (codec) {
                VideoCodec.HEVC -> listOf(MediaCodecInfo.CodecProfileLevel.HEVCProfileMain)
                VideoCodec.H264 -> listOf(
                    MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline,
                    MediaCodecInfo.CodecProfileLevel.AVCProfileHigh,
                )
            }
            return accepted.firstOrNull { wanted -> caps.profileLevels.any { it.profile == wanted } }
        }

        private fun mimeType(codec: VideoCodec): String =
            when (codec) {
                VideoCodec.H264 -> MediaFormat.MIMETYPE_VIDEO_AVC
                VideoCodec.HEVC -> MediaFormat.MIMETYPE_VIDEO_HEVC
            }
    }
}
