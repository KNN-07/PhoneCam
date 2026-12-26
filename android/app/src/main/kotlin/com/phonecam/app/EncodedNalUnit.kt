package com.phonecam.app

internal object EncodedNalUnit {
    private val startCode = byteArrayOf(0, 0, 0, 1)

    fun toAnnexB(payload: ByteArray, codec: VideoCodec): ByteArray {
        if (payload.isEmpty()) {
            return payload
        }

        val converted = convertLengthPrefixed(payload, codec)
        if (converted != null) {
            return converted
        }

        // A 256–511 byte NAL length also starts with 00 00 01. Only a
        // complete length-prefixed sequence takes precedence over Annex B.
        if (hasStartCode(payload)) return payload
        if (isValidHeader(payload, 0, payload.size, codec)) {
            return startCode + payload
        }

        return payload
    }
    fun prefixParameterSets(
        codecConfig: ByteArray?,
        accessUnit: ByteArray,
        isKeyframe: Boolean,
        codec: VideoCodec = VideoCodec.H264,
    ): ByteArray {
        if (!isKeyframe || hasParameterSets(accessUnit, codec)) {
            return accessUnit
        }
        val config = codecConfig
        require(config != null && config.isNotEmpty()) {
            "Encoder emitted an IDR before codec parameter sets"
        }
        return ByteArray(config.size + accessUnit.size).also {
            config.copyInto(it)
            accessUnit.copyInto(it, config.size)
        }
    }

    fun hasParameterSets(payload: ByteArray, codec: VideoCodec): Boolean {
        var found = 0
        var zeros = 0
        for (index in payload.indices) {
            val value = payload[index].toInt() and 0xff
            if (value == 1 && zeros >= 2 && index + 1 < payload.size) {
                val header = payload[index + 1].toInt() and 0xff
                when (codec) {
                    VideoCodec.H264 -> when (header and 0x1f) {
                        in 1..5 -> return false
                        7 -> found = found or 1
                        8 -> found = found or 2
                    }
                    VideoCodec.HEVC -> when ((header shr 1) and 0x3f) {
                        in 0..31 -> return false
                        32 -> found = found or 4
                        33 -> found = found or 1
                        34 -> found = found or 2
                    }
                }
                if (found == (if (codec == VideoCodec.H264) 3 else 7)) return true
            }
            zeros = if (value == 0) zeros + 1 else 0
        }
        return false
    }

    private fun hasStartCode(payload: ByteArray): Boolean =
        payload.size >= 3 &&
            payload[0] == 0.toByte() &&
            payload[1] == 0.toByte() &&
            (payload[2] == 1.toByte() || (payload.size >= 4 && payload[2] == 0.toByte() && payload[3] == 1.toByte()))

    private fun convertLengthPrefixed(payload: ByteArray, codec: VideoCodec): ByteArray? {
        var offset = 0
        while (offset < payload.size) {
            if (payload.size - offset < 4) {
                return null
            }
            val length = readLength(payload, offset)
            offset += 4
            if (length <= 0 || length > payload.size - offset || !isValidHeader(payload, offset, length, codec)) {
                return null
            }
            offset += length
        }

        val output = ByteArray(payload.size)
        offset = 0
        var outputOffset = 0
        while (offset < payload.size) {
            val length = readLength(payload, offset)
            offset += 4
            startCode.copyInto(output, outputOffset)
            outputOffset += startCode.size
            payload.copyInto(output, outputOffset, offset, offset + length)
            outputOffset += length
            offset += length
        }
        return output
    }

    private fun readLength(payload: ByteArray, offset: Int): Int =
        ((payload[offset].toInt() and 0xff) shl 24) or
            ((payload[offset + 1].toInt() and 0xff) shl 16) or
            ((payload[offset + 2].toInt() and 0xff) shl 8) or
            (payload[offset + 3].toInt() and 0xff)

    private fun isValidHeader(
        payload: ByteArray,
        offset: Int,
        length: Int,
        codec: VideoCodec,
    ): Boolean {
        val unsigned = payload[offset].toInt() and 0xff
        return when (codec) {
            VideoCodec.H264 -> unsigned and 0x80 == 0 && (unsigned and 0x1f) in 1..23
            VideoCodec.HEVC -> length >= 2 && unsigned shr 1 in 0..47 &&
                payload[offset + 1].toInt() and 7 != 0
        }
    }
}
