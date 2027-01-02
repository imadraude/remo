package dev.remo.media

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer
import java.util.ArrayDeque
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

private class EncodedFrame(val data: ByteArray, val keyframe: Boolean)
private class ExtractedCsd(val csd0: ByteArray, val csd1: ByteArray?)

/**
 * Низьколатентний апаратний декодер H.264 / HEVC / AV1 із виділеним потоком декодування,
 * щоб `MediaCodec.dequeueInputBuffer` ніколи не блокував Tokio worker-потоки.
 */
class LowLatencyDecoder {
    private val lifecycleLock = Any()
    private val queueLock = java.lang.Object()
    private var codec: MediaCodec? = null
    private val configured = AtomicBoolean(false)
    private val awaitKeyframe = AtomicBoolean(true)
    private val lastIdrRequestMs = AtomicLong(0L)
    private var lifecycleGen: Long = 0L
    private var mimeType: String = MediaFormat.MIMETYPE_VIDEO_AVC
    private var currentSurface: Surface? = null
    private var currentWidth: Int = 1920
    private var currentHeight: Int = 1080
    private var currentFps: Int = 60
    private var currentMaxInputSize: Int = DEFAULT_MIN_INPUT_BYTES
    private var lastCsd0: ByteArray? = null
    private var lastCsd1: ByteArray? = null
    private var codecConfigPending: ByteArray? = null
    private var consecutiveInputMisses: Int = 0
    private var ptsUs: Long = 0L
    private var frameStepUs: Long = 16_666L
    private val pendingFrames = ArrayDeque<EncodedFrame>(MAX_QUEUED_FRAMES)
    private var workerThread: Thread? = null
    private var workerStopFlag: AtomicBoolean? = null

    @Volatile
    var decodedFrames: Long = 0L
        private set

    @Volatile
    var onKeyframeNeeded: (() -> Unit)? = null

    @Volatile
    var onDecoderError: ((String) -> Unit)? = null

    companion object {
        private const val TAG = "RemoDecoder"
        private const val MAX_QUEUED_FRAMES = 8
        private const val DEFAULT_MIN_INPUT_BYTES = 1024 * 1024
        private const val MAX_CONFIG_INPUT_BYTES = 8 * 1024 * 1024
        private const val KEYFRAME_INPUT_RETRIES = 5
        private const val PFRAME_INPUT_RETRIES = 2

        private fun isSecureCodec(info: MediaCodecInfo, mime: String): Boolean {
            if (info.name.contains(".secure", ignoreCase = true)) return true
            return try {
                val caps = info.getCapabilitiesForType(mime)
                caps.isFeatureRequired(MediaCodecInfo.CodecCapabilities.FEATURE_SecurePlayback)
            } catch (_: Throwable) {
                false
            }
        }

        private fun isUsableHardwareDecoder(info: MediaCodecInfo, mime: String): Boolean {
            if (info.isEncoder || !info.isHardwareAccelerated) return false
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && info.isSoftwareOnly) return false
            if (!info.supportedTypes.any { it.equals(mime, ignoreCase = true) }) return false
            return !isSecureCodec(info, mime)
        }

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
                    isUsableHardwareDecoder(info, mime)
                }
                if (hasHw) result.add(token)
            }
            if (result.isEmpty()) result.add("h264")
            return result
        }

        /**
         * Повертає впорядкований список не-secure апаратних декодерів:
         * спершу non-alias з підтримкою розміру/FPS, далі підтримка розміру, далі інші usable HW.
         */
        private fun findHardwareCodecCandidates(
            mime: String,
            width: Int,
            height: Int,
            fps: Int
        ): List<String> {
            val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
            val tier1 = mutableListOf<String>()
            val tier2 = mutableListOf<String>()
            val tier3 = mutableListOf<String>()
            val tier4 = mutableListOf<String>()
            for (info in list.codecInfos) {
                if (!isUsableHardwareDecoder(info, mime)) continue
                val isAlias = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && info.isAlias
                val vCaps = try {
                    info.getCapabilitiesForType(mime).videoCapabilities
                } catch (_: Throwable) {
                    null
                }
                val sizeAndRateOk = try {
                    vCaps?.areSizeAndRateSupported(width, height, fps.toDouble()) == true
                } catch (_: Throwable) {
                    false
                }
                val sizeOk = try {
                    vCaps?.isSizeSupported(width, height) == true
                } catch (_: Throwable) {
                    false
                }
                when {
                    !isAlias && sizeAndRateOk -> tier1.add(info.name)
                    !isAlias && sizeOk -> tier2.add(info.name)
                    !isAlias -> tier3.add(info.name)
                    else -> tier4.add(info.name)
                }
            }
            return tier1 + tier2 + tier3 + tier4
        }

        fun mimeForToken(token: String): String = when (token.lowercase()) {
            "av1" -> MediaFormat.MIMETYPE_VIDEO_AV1
            "hevc", "h265" -> MediaFormat.MIMETYPE_VIDEO_HEVC
            else -> MediaFormat.MIMETYPE_VIDEO_AVC
        }

        private fun safeMaxInputSize(width: Int, height: Int, requested: Int = 0): Int {
            val base = (width.toLong() * height.toLong()).coerceIn(
                DEFAULT_MIN_INPUT_BYTES.toLong(),
                MAX_CONFIG_INPUT_BYTES.toLong()
            )
            return maxOf(base, requested.toLong()).coerceAtMost(MAX_CONFIG_INPUT_BYTES.toLong()).toInt()
        }

        private fun findAnnexBNals(data: ByteArray): List<Pair<Int, Int>> {
            val nals = mutableListOf<Pair<Int, Int>>() // (payloadStart, nalEnd)
            val n = data.size
            var i = 0
            var currentStart = -1
            while (i + 2 < n) {
                val scLen = when {
                    i + 3 < n && data[i] == 0.toByte() && data[i + 1] == 0.toByte() &&
                        data[i + 2] == 0.toByte() && data[i + 3] == 1.toByte() -> 4
                    data[i] == 0.toByte() && data[i + 1] == 0.toByte() &&
                        data[i + 2] == 1.toByte() -> 3
                    else -> 0
                }
                if (scLen > 0) {
                    if (currentStart >= 0 && currentStart < i) {
                        nals.add(currentStart to i)
                    }
                    currentStart = i + scLen
                    i += scLen
                } else {
                    i++
                }
            }
            if (currentStart >= 0 && currentStart < n) {
                nals.add(currentStart to n)
            }
            return nals
        }

        private fun appendAnnexBNal(out: MutableList<Byte>, data: ByteArray, start: Int, end: Int) {
            out.add(0)
            out.add(0)
            out.add(0)
            out.add(1)
            for (idx in start until end) {
                out.add(data[idx])
            }
        }

        /**
         * Витягує CSD-0/CSD-1 із Annex-B keyframe (SPS/PPS для H.264, VPS+SPS+PPS для HEVC),
         * нормалізуючи start-code до `00 00 00 01`. Для AV1 повертає `null`.
         */
        private fun extractCsd(mime: String, data: ByteArray): ExtractedCsd? {
            if (mime == MediaFormat.MIMETYPE_VIDEO_AV1) return null
            val nals = findAnnexBNals(data)
            if (nals.isEmpty()) return null
            return when (mime) {
                MediaFormat.MIMETYPE_VIDEO_AVC -> {
                    val sps = mutableListOf<Byte>()
                    val pps = mutableListOf<Byte>()
                    for ((start, end) in nals) {
                        if (start >= end) continue
                        when (data[start].toInt() and 0x1F) {
                            7 -> appendAnnexBNal(sps, data, start, end)
                            8 -> appendAnnexBNal(pps, data, start, end)
                        }
                    }
                    if (sps.isNotEmpty() && pps.isNotEmpty()) {
                        ExtractedCsd(sps.toByteArray(), pps.toByteArray())
                    } else {
                        null
                    }
                }
                MediaFormat.MIMETYPE_VIDEO_HEVC -> {
                    val vps = mutableListOf<Byte>()
                    val sps = mutableListOf<Byte>()
                    val pps = mutableListOf<Byte>()
                    for ((start, end) in nals) {
                        if (start >= end) continue
                        when ((data[start].toInt() shr 1) and 0x3F) {
                            32 -> appendAnnexBNal(vps, data, start, end)
                            33 -> appendAnnexBNal(sps, data, start, end)
                            34 -> appendAnnexBNal(pps, data, start, end)
                        }
                    }
                    if (sps.isNotEmpty() && pps.isNotEmpty()) {
                        val combined = ByteArray(vps.size + sps.size + pps.size)
                        var off = 0
                        for (b in vps) combined[off++] = b
                        for (b in sps) combined[off++] = b
                        for (b in pps) combined[off++] = b
                        ExtractedCsd(combined, null)
                    } else {
                        null
                    }
                }
                else -> null
            }
        }
    }

    private fun buildFormat(
        mime: String,
        width: Int,
        height: Int,
        fps: Int,
        maxInputSize: Int,
        includeVendorHints: Boolean,
        includeLowLatency: Boolean,
        csd0: ByteArray?,
        csd1: ByteArray?
    ): MediaFormat {
        val safeW = width.coerceAtLeast(320)
        val safeH = height.coerceAtLeast(240)
        val safeFps = fps.coerceIn(30, 144)
        return MediaFormat.createVideoFormat(mime, safeW, safeH).apply {
            setInteger(MediaFormat.KEY_FRAME_RATE, safeFps)
            setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxInputSize)
            if (includeLowLatency && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            if (includeVendorHints) {
                setInteger(MediaFormat.KEY_PRIORITY, 0) // Realtime
                setInteger(MediaFormat.KEY_MAX_WIDTH, maxOf(safeW, 1920))
                setInteger(MediaFormat.KEY_MAX_HEIGHT, maxOf(safeH, 1080))
                setInteger(MediaFormat.KEY_OPERATING_RATE, safeFps)
                setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
                setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
                setInteger("low-latency", 1)
            }
            if (csd0 != null) {
                setByteBuffer("csd-0", ByteBuffer.wrap(csd0.copyOf()))
            }
            if (csd1 != null) {
                setByteBuffer("csd-1", ByteBuffer.wrap(csd1.copyOf()))
            }
        }
    }

    /**
     * Створює, конфігурує та запускає MediaCodec із повним fallback:
     * перебирає non-secure HW-кандидатів -> `createDecoderByType(mime)`,
     * і для кожного пробує vendor low-latency -> minimal+LOW_LATENCY -> minimal bare format.
     * `start()` виконується всередині try/catch, тому збій на vendor hints безпечно відкочується.
     */
    private fun createAndStartCodec(
        mime: String,
        surface: Surface,
        width: Int,
        height: Int,
        fps: Int,
        maxInputSize: Int,
        csd0: ByteArray?,
        csd1: ByteArray?,
        reportError: Boolean = true
    ): MediaCodec? {
        val safeW = width.coerceAtLeast(320)
        val safeH = height.coerceAtLeast(240)
        val safeFps = fps.coerceIn(30, 144)
        val candidates: List<String?> = findHardwareCodecCandidates(mime, safeW, safeH, safeFps) + null
        val profiles = listOf(
            true to true,
            false to true,
            false to false
        )
        var lastErr: Throwable? = null
        for (codecName in candidates) {
            for ((withVendor, withLowLatency) in profiles) {
                var mc: MediaCodec? = null
                try {
                    mc = if (codecName != null) {
                        MediaCodec.createByCodecName(codecName)
                    } else {
                        MediaCodec.createDecoderByType(mime)
                    }
                    val fmt = buildFormat(
                        mime,
                        safeW,
                        safeH,
                        safeFps,
                        maxInputSize,
                        includeVendorHints = withVendor,
                        includeLowLatency = withLowLatency,
                        csd0 = csd0,
                        csd1 = csd1
                    )
                    mc.configure(fmt, surface, null, 0)
                    mc.start()
                    Log.i(
                        TAG,
                        "Started decoder ${mc.name} for $mime ${safeW}x${safeH}@$safeFps " +
                            "(maxIn=$maxInputSize, vendor=$withVendor, lowLat=$withLowLatency, csd=${csd0 != null})"
                    )
                    return mc
                } catch (e: Throwable) {
                    lastErr = e
                    Log.w(
                        TAG,
                        "Decoder attempt failed (name=${codecName ?: "default:$mime"}, " +
                            "vendor=$withVendor, lowLat=$withLowLatency, csd=${csd0 != null}): ${e.message}"
                    )
                    try {
                        mc?.release()
                    } catch (_: Throwable) {
                    }
                }
            }
        }
        Log.e(TAG, "All decoder attempts failed for $mime", lastErr)
        if (reportError) {
            onDecoderError?.invoke("Не вдалося запустити декодер $mime: ${lastErr?.message}")
        }
        return null
    }

    private fun requestKeyframeThrottled() {
        val now = System.currentTimeMillis()
        val prev = lastIdrRequestMs.get()
        if (now - prev >= 150L && lastIdrRequestMs.compareAndSet(prev, now)) {
            onKeyframeNeeded?.invoke()
        }
    }

    private fun clearQueueAndWake() {
        synchronized(queueLock) {
            pendingFrames.clear()
            queueLock.notifyAll()
        }
    }

    fun start(surface: Surface, codecToken: String, width: Int, height: Int, fps: Int): Boolean {
        val myGen: Long
        val prevThread: Thread?
        synchronized(lifecycleLock) {
            lifecycleGen++
            myGen = lifecycleGen
            workerStopFlag?.set(false)
            workerStopFlag = null
            configured.set(false)
            prevThread = workerThread
            workerThread = null
        }
        clearQueueAndWake()
        prevThread?.interrupt()
        try {
            prevThread?.join(250)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }

        synchronized(lifecycleLock) {
            if (myGen != lifecycleGen) {
                return false
            }
            stopLocked()
            val safeW = width.coerceAtLeast(320)
            val safeH = height.coerceAtLeast(240)
            val safeFps = fps.coerceIn(30, 144)
            mimeType = mimeForToken(codecToken)
            currentSurface = surface
            currentWidth = safeW
            currentHeight = safeH
            currentFps = safeFps
            currentMaxInputSize = safeMaxInputSize(safeW, safeH)
            lastCsd0 = null
            lastCsd1 = null
            codecConfigPending = null
            consecutiveInputMisses = 0
            decodedFrames = 0L
            frameStepUs = 1_000_000L / safeFps.toLong()

            val created = createAndStartCodec(
                mime = mimeType,
                surface = surface,
                width = safeW,
                height = safeH,
                fps = safeFps,
                maxInputSize = currentMaxInputSize,
                csd0 = null,
                csd1 = null
            ) ?: return false

            val threadRunning = AtomicBoolean(true)
            codec = created
            ptsUs = 0L
            awaitKeyframe.set(true)
            clearQueueAndWake()
            configured.set(true)
            workerStopFlag = threadRunning
            workerThread = Thread({ decoderLoop(threadRunning, myGen) }, "RemoVideoDecoder").apply {
                isDaemon = true
                start()
            }
            return true
        }
    }

    /** Неблокуюче ставлення кадру в чергу з пріоритетом keyframe (P-кадри ніколи не витісняють IDR). */
    fun submitFrame(data: ByteArray, keyframe: Boolean) {
        if (!configured.get()) return
        if (!keyframe && awaitKeyframe.get()) return
        var requestIdr = false
        synchronized(queueLock) {
            if (keyframe) {
                pendingFrames.clear()
                pendingFrames.addLast(EncodedFrame(data, true))
                queueLock.notifyAll()
                return
            }
            if (pendingFrames.size >= MAX_QUEUED_FRAMES) {
                if (pendingFrames.peekFirst()?.keyframe == true) {
                    // Зберігаємо keyframe на голові черги; дропаємо вхідний P-кадр і просимо свіжий IDR.
                    requestIdr = true
                } else {
                    pendingFrames.pollFirst()
                    pendingFrames.addLast(EncodedFrame(data, false))
                    awaitKeyframe.set(true)
                    requestIdr = true
                    queueLock.notifyAll()
                }
            } else {
                pendingFrames.addLast(EncodedFrame(data, false))
                queueLock.notifyAll()
            }
        }
        if (requestIdr) {
            requestKeyframeThrottled()
        }
    }

    private fun decoderLoop(threadRunning: AtomicBoolean, myGen: Long) {
        while (threadRunning.get()) {
            val frame: EncodedFrame? = synchronized(queueLock) {
                if (pendingFrames.isEmpty() && threadRunning.get()) {
                    try {
                        queueLock.wait(50L)
                    } catch (_: InterruptedException) {
                        return
                    }
                }
                if (!threadRunning.get()) return
                pendingFrames.pollFirst()
            }
            if (frame == null) {
                // Навіть без нових кадрів (статичний робочий стіл) дренуємо готовий вихід декодера.
                drainOutputIfActive(myGen)
                continue
            }
            feedFrame(frame, threadRunning, myGen)
        }
    }

    private fun drainOutputIfActive(myGen: Long) {
        synchronized(lifecycleLock) {
            if (myGen != lifecycleGen) return
            val mc = codec ?: return
            try {
                drainOutput(mc)
            } catch (e: Throwable) {
                Log.w(TAG, "Idle drainOutput error: ${e.message}")
            }
        }
    }

    private fun reconfigureLocked(csd0: ByteArray?, csd1: ByteArray?, targetMaxInputSize: Int): Boolean {
        val surface = currentSurface
        if (surface == null || !surface.isValid) return false
        val oldCodec = codec
        // Спочатку пробуємо zero-gap створення поруч зі старим кодеком (для SoC з ≥2 HW-інстансами).
        val newCodec = createAndStartCodec(
            mime = mimeType,
            surface = surface,
            width = currentWidth,
            height = currentHeight,
            fps = currentFps,
            maxInputSize = targetMaxInputSize,
            csd0 = csd0,
            csd1 = csd1,
            reportError = oldCodec == null
        )
        if (newCodec != null) {
            codec = newCodec
            currentMaxInputSize = targetMaxInputSize
            try {
                oldCodec?.stop()
            } catch (_: Throwable) {
            }
            try {
                oldCodec?.release()
            } catch (_: Throwable) {
            }
            return true
        }
        if (oldCodec == null) {
            configured.set(false)
            return false
        }
        // Fallback для SoC з 1 HW-декодером: звільняємо старий інстанс і пробуємо створити новий.
        Log.w(TAG, "Reconfigure alongside active codec failed; releasing old decoder and retrying")
        codec = null
        try {
            oldCodec.stop()
        } catch (_: Throwable) {
        }
        try {
            oldCodec.release()
        } catch (_: Throwable) {
        }
        val retried = createAndStartCodec(
            mime = mimeType,
            surface = surface,
            width = currentWidth,
            height = currentHeight,
            fps = currentFps,
            maxInputSize = targetMaxInputSize,
            csd0 = csd0,
            csd1 = csd1,
            reportError = false
        )
        if (retried != null) {
            codec = retried
            currentMaxInputSize = targetMaxInputSize
            return true
        }
        // Якщо новий CSD/розмір не прийнявся, відновлюємо чистий декодер без CSD (подамо CODEC_CONFIG).
        val fallback = createAndStartCodec(
            mime = mimeType,
            surface = surface,
            width = currentWidth,
            height = currentHeight,
            fps = currentFps,
            maxInputSize = currentMaxInputSize,
            csd0 = null,
            csd1 = null,
            reportError = true
        )
        if (fallback != null) {
            codec = fallback
            awaitKeyframe.set(true)
        } else {
            configured.set(false)
        }
        return false
    }

    private fun requeueKeyframeAtHead(frame: EncodedFrame) {
        synchronized(queueLock) {
            if (pendingFrames.peekFirst()?.keyframe != true) {
                pendingFrames.addFirst(frame)
                queueLock.notifyAll()
            }
        }
    }

    private fun trySubmitCodecConfigLocked(mc: MediaCodec, csdBytes: ByteArray): Boolean {
        val cfgIdx = mc.dequeueInputBuffer(8_000)
        if (cfgIdx < 0) return false
        val cfgBuf = mc.getInputBuffer(cfgIdx)
        if (cfgBuf == null) {
            // Повертаємо індекс назад у MediaCodec, щоб не втратити вхідний буфер.
            try {
                mc.queueInputBuffer(cfgIdx, 0, 0, 0L, 0)
            } catch (_: Throwable) {
            }
            return false
        }
        if (cfgBuf.capacity() < csdBytes.size) {
            try {
                mc.flush()
            } catch (_: Throwable) {
            }
            return false
        }
        cfgBuf.clear()
        cfgBuf.put(csdBytes)
        mc.queueInputBuffer(cfgIdx, 0, csdBytes.size, ptsUs, MediaCodec.BUFFER_FLAG_CODEC_CONFIG)
        return true
    }

    private fun feedFrame(frame: EncodedFrame, threadRunning: AtomicBoolean, myGen: Long) {
        var shouldRequestIdr = false
        synchronized(lifecycleLock) {
            if (myGen != lifecycleGen || !threadRunning.get()) return
            var mc = codec ?: return
            if (awaitKeyframe.get() && !frame.keyframe) {
                return
            }
            try {
                // Оновлюємо CSD-0/CSD-1 та (за потреби) KEY_MAX_INPUT_SIZE на keyframe.
                if (frame.keyframe) {
                    val extracted = extractCsd(mimeType, frame.data)
                    val csdChanged = extracted != null && (
                        lastCsd0 == null ||
                            !extracted.csd0.contentEquals(lastCsd0) ||
                            !(extracted.csd1?.contentEquals(lastCsd1) ?: (lastCsd1 == null))
                        )
                    val neededMaxInput = if (frame.data.size > currentMaxInputSize && frame.data.size <= MAX_CONFIG_INPUT_BYTES) {
                        safeMaxInputSize(currentWidth, currentHeight, frame.data.size + frame.data.size / 4)
                    } else {
                        currentMaxInputSize
                    }
                    if (csdChanged || neededMaxInput > currentMaxInputSize) {
                        val nextCsd0 = extracted?.csd0 ?: lastCsd0
                        val nextCsd1 = extracted?.csd1 ?: lastCsd1
                        if (reconfigureLocked(nextCsd0, nextCsd1, neededMaxInput)) {
                            mc = codec ?: return
                            if (extracted != null) {
                                lastCsd0 = extracted.csd0
                                lastCsd1 = extracted.csd1
                                codecConfigPending = null
                            }
                        } else {
                            mc = codec ?: return
                            if (extracted != null) {
                                // Fallback: подаємо SPS/PPS як CODEC_CONFIG на відновлений/поточний декодер.
                                lastCsd0 = extracted.csd0
                                lastCsd1 = extracted.csd1
                                val csd1 = extracted.csd1
                                codecConfigPending = if (csd1 != null) {
                                    extracted.csd0 + csd1
                                } else {
                                    extracted.csd0
                                }
                            }
                        }
                    }
                }

                drainOutput(mc)

                codecConfigPending?.let { cfg ->
                    if (trySubmitCodecConfigLocked(mc, cfg)) {
                        codecConfigPending = null
                    }
                }

                val retries = if (frame.keyframe) KEYFRAME_INPUT_RETRIES else PFRAME_INPUT_RETRIES
                var inIdx = -1
                for (attempt in 0 until retries) {
                    if (myGen != lifecycleGen || !threadRunning.get()) return
                    inIdx = mc.dequeueInputBuffer(8_000)
                    if (inIdx >= 0) break
                    drainOutput(mc)
                }

                if (inIdx >= 0) {
                    val buf = mc.getInputBuffer(inIdx)
                    if (buf == null || buf.capacity() < frame.data.size) {
                        val cap = buf?.capacity() ?: 0
                        val msg = "Кадр завеликий для MediaCodec (${frame.data.size} > $cap)"
                        Log.w(TAG, msg)
                        val targetSize = safeMaxInputSize(
                            currentWidth,
                            currentHeight,
                            frame.data.size + frame.data.size / 4
                        )
                        if (frame.keyframe && frame.data.size <= MAX_CONFIG_INPUT_BYTES &&
                            targetSize > currentMaxInputSize
                        ) {
                            if (reconfigureLocked(lastCsd0, lastCsd1, targetSize)) {
                                requeueKeyframeAtHead(frame)
                                return
                            }
                            mc = codec ?: return
                        }
                        // Не відправляємо порожній 0-байтний буфер: повертаємо слот через flush().
                        try {
                            mc.flush()
                        } catch (_: Throwable) {
                        }
                        awaitKeyframe.set(true)
                        onDecoderError?.invoke(msg)
                        shouldRequestIdr = true
                    } else {
                        buf.clear()
                        buf.put(frame.data)
                        val flags = if (frame.keyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                        mc.queueInputBuffer(inIdx, 0, frame.data.size, ptsUs, flags)
                        ptsUs += frameStepUs
                        consecutiveInputMisses = 0
                        if (frame.keyframe) {
                            awaitKeyframe.set(false)
                        }
                    }
                } else if (frame.keyframe) {
                    // Тимчасова зайнятість входу не має губити keyframe і запускати IDR-спіраль.
                    consecutiveInputMisses++
                    requeueKeyframeAtHead(frame)
                    if (consecutiveInputMisses >= 4) {
                        shouldRequestIdr = true
                    }
                } else {
                    consecutiveInputMisses++
                    if (consecutiveInputMisses >= 3) {
                        awaitKeyframe.set(true)
                        shouldRequestIdr = true
                    }
                }
                drainOutput(mc)
            } catch (e: Throwable) {
                Log.w(TAG, "Decoder frame error", e)
                awaitKeyframe.set(true)
                onDecoderError?.invoke("Помилка декодування кадру: ${e.message}")
                shouldRequestIdr = true
            }
        }
        if (shouldRequestIdr) {
            requestKeyframeThrottled()
        }
    }

    private fun drainOutput(mc: MediaCodec) {
        val info = MediaCodec.BufferInfo()
        while (true) {
            val outIdx = mc.dequeueOutputBuffer(info, 0)
            when {
                outIdx >= 0 -> {
                    mc.releaseOutputBuffer(outIdx, true)
                    decodedFrames++
                }
                outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> continue
                else -> break
            }
        }
    }

    fun stop() {
        val threadToJoin: Thread?
        synchronized(lifecycleLock) {
            lifecycleGen++
            workerStopFlag?.set(false)
            workerStopFlag = null
            configured.set(false)
            threadToJoin = workerThread
            workerThread = null
        }
        clearQueueAndWake()
        threadToJoin?.interrupt()
        try {
            threadToJoin?.join(250)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        synchronized(lifecycleLock) {
            stopLocked()
        }
    }

    private fun stopLocked() {
        workerStopFlag?.set(false)
        workerStopFlag = null
        configured.set(false)
        clearQueueAndWake()
        val mc = codec
        codec = null
        currentSurface = null
        lastCsd0 = null
        lastCsd1 = null
        codecConfigPending = null
        try {
            mc?.stop()
        } catch (_: Throwable) {
        }
        try {
            mc?.release()
        } catch (_: Throwable) {
        }
    }
}
