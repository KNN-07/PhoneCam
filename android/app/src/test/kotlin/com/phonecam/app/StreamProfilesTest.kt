package com.phonecam.app

import java.nio.ByteBuffer
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class StreamProfilesTest {
    @Test
    fun previewDoesNotSelectAnImplicitDesktop() {
        assertTrue(StreamConfig().endpointHost.isBlank())
    }

    @Test
    fun bitrateTableCoversEveryCodecResolutionAndRate() {
        assertEquals(
            4_000_000,
            StreamManager.defaultBitrate(VideoCodec.H264, StreamResolution.HD_720P, 30),
        )
        assertEquals(
            50_000_000,
            StreamManager.defaultBitrate(VideoCodec.H264, StreamResolution.UHD_2160P, 60),
        )
        assertEquals(
            750_000,
            StreamManager.defaultBitrate(VideoCodec.HEVC, StreamResolution.SD_480P, 15),
        )
        assertEquals(
            32_000_000,
            StreamManager.defaultBitrate(VideoCodec.HEVC, StreamResolution.UHD_2160P, 60),
        )

        for (codec in VideoCodec.entries) {
            for (resolution in StreamResolution.entries) {
                val rates = listOf(15, 30, 60).map {
                    StreamManager.defaultBitrate(codec, resolution, it)
                }
                assertTrue("bitrate must increase with frame rate", rates.zipWithNext().all { it.first < it.second })
            }
        }
    }

    @Test
    fun capabilityIntersectionKeepsOnlyExactEncoderTuples() {
        val capture =
            setOf(
                StreamResolution.HD_720P to 30,
                StreamResolution.UHD_2160P to 60,
            )
        val profiles =
            StreamManager.intersectProfiles(capture) { profile, _ ->
                profile.codec == VideoCodec.H264 || profile.width == 1280
            }

        assertTrue(StreamProfile(VideoCodec.H264, 1280, 720, 30) in profiles)
        assertTrue(StreamProfile(VideoCodec.HEVC, 1280, 720, 30) in profiles)
        assertTrue(StreamProfile(VideoCodec.H264, 3840, 2160, 60) in profiles)
        assertFalse(StreamProfile(VideoCodec.HEVC, 3840, 2160, 60) in profiles)
        assertEquals(3, profiles.size)
    }

    @Test
    fun transactionCandidatesPreferRequestedThenSameTupleH264Fallback() {
        val requested = StreamProfile(VideoCodec.HEVC, 3840, 2160, 60)
        val fallback = requested.copy(codec = VideoCodec.H264)
        assertEquals(
            listOf(requested, fallback),
            StreamManager.configurationCandidates(requested, listOf(requested, fallback)),
        )
        assertEquals(
            listOf(requested),
            StreamManager.configurationCandidates(requested, listOf(requested)),
        )
        assertEquals(
            listOf(fallback),
            StreamManager.configurationCandidates(fallback, listOf(requested, fallback)),
        )
    }

    @Test
    fun cameraRatesRequireFixedExposureRangeAndAllowNanosecondRounding() {
        val rates = setOf(30, 60)
        assertTrue(supportsExactRate(30, rates, 33_333_334L))
        assertTrue(supportsExactRate(60, rates, 16_666_667L))
        assertFalse(supportsExactRate(60, rates, 33_333_333L))
        assertFalse(supportsExactRate(15, rates, 0L))
        assertFalse(supportsExactRate(30, emptySet(), 0L))
    }

    @Test
    fun unavailableRequestsCannotSilentlySelectAnotherCodec() {
        val requested = StreamProfile(VideoCodec.HEVC, 1280, 720, 30)
        val fallback = requested.copy(codec = VideoCodec.H264)
        assertTrue(StreamManager.configurationCandidates(requested, listOf(fallback)).isEmpty())
        assertEquals(
            listOf(requested),
            StreamManager.configurationCandidates(requested, listOf(requested, fallback.copy(fps = 60))),
        )
    }

    @Test
    fun flexibleYuvRespectsPlaneOffsetsPaddingAndSharedChroma() {
        val chroma = ByteBuffer.allocate(10)
        val u = ByteBuffer.wrap(byteArrayOf(0, 1, 8, 2, 8, 8, 3, 8, 4)).apply { position(1) }
        val v = ByteBuffer.wrap(byteArrayOf(5, 6, 7, 8))
        copyYuvPlane(u, 5, 2, chroma, 6, 2, 2, 2)
        chroma.position(1)
        copyYuvPlane(v, 2, 1, chroma, 6, 2, 2, 2)
        assertArrayEquals(byteArrayOf(1, 5, 2, 6, 0, 0, 3, 7, 4, 8), chroma.array())
        assertEquals(1, u.position())
        assertEquals(1, chroma.position())
        val luma = ByteBuffer.allocate(5)
        copyYuvPlane(ByteBuffer.wrap(byteArrayOf(1, 2, 0, 0, 3, 4)), 4, 1, luma, 3, 1, 2, 2)
        assertArrayEquals(byteArrayOf(1, 2, 0, 3, 4), luma.array())
    }
}
