package dev.remo.media

import android.media.MediaCodec
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.view.Surface
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Низьколатентний апаратний декодер H.264 / HEVC / AV1 із виводом прямо у SurfaceView
 * (zero-copy через Hardware Composer).
 */
class LowLatencyDecoder {
    private var codec: MediaCodec? = null
    private val configured = AtomicBoolean(false)
    private var mimeType: String = MediaFormat.MIMETYPE_VIDEO_AVC
    private var ptsUs: Long = 0L

    companion object {
        /** Перевіряє доступні апаратні декодери у порядку пріоритету ефективності. */
        fun probeHardwareDecoders(): List<String> {
            val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
            val result = mutableListOf<String>()
            val targets = listOf(
                "av1" to MediaFormat.MIMETYPE_VIDEO_AV1,
                "hevc" to MediaFormat.MIMETYPE_VIDEO_HEVC,
                "h264" to MediaFormat.MIMETYPE_VIDEO_AVC
            )
            for ((token, mime) in targets) {
                val hasHw = list.codecInfos.any { info ->
                    !info.isEncoder &&
                        info.isHardwareAccelerated &&
                        info.supportedTypes.any { it.equals(mime, ignoreCase = true) }
                }
                if (hasHw) result.add(token)
            }
            if (result.isEmpty()) result.add("h264")
            return result
        }

        fun mimeForToken(token: String): String = when (token.lowercase()) {
            "av1" -> MediaFormat.MIMETYPE_VIDEO_AV1
            "hevc", "h265" -> MediaFormat.MIMETYPE_VIDEO_HEVC
            else -> MediaFormat.MIMETYPE_VIDEO_AVC
        }
    }

    @Synchronized
    fun start(surface: Surface, codecToken: String, width: Int, height: Int, fps: Int) {
        stop()
        mimeType = mimeForToken(codecToken)
        val format = MediaFormat.createVideoFormat(mimeType, width.coerceAtLeast(320), height.coerceAtLeast(240)).apply {
            setInteger(MediaFormat.KEY_FRAME_RATE, fps.coerceIn(30, 144))
            setInteger(MediaFormat.KEY_PRIORITY, 0) // Realtime
            setInteger(MediaFormat.KEY_OPERATING_RATE, fps.coerceIn(30, 144))
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            // Vendor low-latency hints для Qualcomm Snapdragon / MediaTek / Exynos.
            setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
            setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
            setInteger("low-latency", 1)
        }

        val mc = MediaCodec.createDecoderByType(mimeType)
        mc.configure(format, surface, null, 0)
        mc.start()
        codec = mc
        configured.set(true)
        ptsUs = 0L
    }

    fun submitFrame(data: ByteArray, keyframe: Boolean) {
        if (!configured.get()) return
        val mc = codec ?: return
        try {
            val inIdx = mc.dequeueInputBuffer(4_000)
            if (inIdx >= 0) {
                val buf = mc.getInputBuffer(inIdx) ?: return
                buf.clear()
                if (buf.capacity() < data.size) return
                buf.put(data)
                val flags = if (keyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                mc.queueInputBuffer(inIdx, 0, data.size, ptsUs, flags)
                ptsUs += 8_333L // монотонний крок (~120 Гц)
            }
            drainOutput(mc)
        } catch (_: Throwable) {
            // Захист від рідкісних гонок при повороті екрана / зміні Surface.
        }
    }

    private fun drainOutput(mc: MediaCodec) {
        val info = MediaCodec.BufferInfo()
        while (true) {
            val outIdx = mc.dequeueOutputBuffer(info, 0)
            when {
                outIdx >= 0 -> mc.releaseOutputBuffer(outIdx, true)
                else -> break
            }
        }
    }

    @Synchronized
    fun stop() {
        configured.set(false)
        try {
            codec?.stop()
        } catch (_: Throwable) {
        }
        try {
            codec?.release()
        } catch (_: Throwable) {
        }
        codec = null
    }
}
