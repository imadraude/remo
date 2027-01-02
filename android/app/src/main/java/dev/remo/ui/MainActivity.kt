package dev.remo.ui

import android.Manifest
import android.content.ActivityNotFoundException
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.provider.OpenableColumns
import android.provider.Settings
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowForward
import androidx.compose.material.icons.automirrored.filled.VolumeMute
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import dev.remo.companion.DiscoveredHost
import dev.remo.companion.NotificationForwarderService
import dev.remo.companion.RemoDiscovery
import dev.remo.companion.RemoService
import dev.remo.core.GamepadBtn
import dev.remo.core.MouseBtn
import dev.remo.core.NativeBridge
import dev.remo.core.NativeCallback
import dev.remo.input.GamepadAndKeyMapper
import dev.remo.media.AudioOutput
import dev.remo.media.LowLatencyDecoder
import java.io.File
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

private val DarkBg = Color(0xFF0F172A)
private val CardBg = Color(0xFF1E293B)
private val AccentCyan = Color(0xFF38BDF8)
private val AccentEmerald = Color(0xFF34D399)
private const val MAX_CLIPBOARD_BYTES = 128 * 1024
private const val MAX_FILE_TRANSFER_BYTES = 16L * 1024L * 1024L * 1024L
private const val MIN_UPLOAD_FREE_MARGIN_BYTES = 32L * 1024L * 1024L
private const val UPLOAD_SPACE_CHECK_INTERVAL_BYTES = 16L * 1024L * 1024L
private const val PREFS_NAME = "remo_prefs"
private const val PREF_NOTIFY_FORWARDING = "notify_forwarding"

enum class ScreenTab { CONNECT, STREAM, COMPANION, SETTINGS }

private data class PendingShare(val text: String?, val streamUri: Uri?, val label: String)

class MainActivity : ComponentActivity(), NativeCallback {
    private val decoder = LowLatencyDecoder()
    private val audio = AudioOutput()
    private lateinit var discovery: RemoDiscovery
    private var surfaceView: SurfaceView? = null
    private var vibrator: Vibrator? = null
    private val uploadSlots = ConcurrentHashMap<String, File>()

    private val hostsState = mutableStateOf<List<DiscoveredHost>>(emptyList())
    private val connectedHost = mutableStateOf<String?>(null)
    private val hostCodecs = mutableStateOf("h264")
    private val isPaired = mutableStateOf(false)
    private val pairingPin = mutableStateOf<String?>(null)
    private val isStreaming = mutableStateOf(false)
    private val statsText = mutableStateOf("RTT: -- мс | FEC: 0 | Drop: 0 | Dec: 0")
    private val statusMsg = mutableStateOf("Пошук ПК у локальній мережі...")
    private val streamErrorBanner = mutableStateOf<String?>(null)
    private val activeTab = mutableStateOf(ScreenTab.CONNECT)
    private val pendingShareConfirm = mutableStateOf<PendingShare?>(null)
    private val notifyForwardingState = mutableStateOf(false)

    // Зберігаємо налаштування стріму між перемиканням вкладок.
    private val manualIpState = mutableStateOf("")
    private val fpsState = mutableIntStateOf(60)
    private val bitrateState = mutableIntStateOf(25)
    private val selectedCodecState = mutableStateOf("auto")
    private val resolutionPresetState = mutableStateOf("1080p")
    private val showGamepadState = mutableStateOf(false)
    private val volumeState = mutableFloatStateOf(50f)
    private val lastSentVolumeState = mutableIntStateOf(50)

    private var lastCodec: String = "hevc"
    private var lastWidth: Int = 1920
    private var lastHeight: Int = 1080
    private var lastFps: Int = 60
    private var touchAccumX: Float = 0f
    private var touchAccumY: Float = 0f
    private var capturedAccumX: Float = 0f
    private var capturedAccumY: Float = 0f

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        vibrator = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            (getSystemService(Context.VIBRATOR_MANAGER_SERVICE) as? VibratorManager)?.defaultVibrator
        } else {
            @Suppress("DEPRECATION")
            getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
        }

        val initRes = NativeBridge.nativeInit(filesDir.absolutePath, Build.MODEL ?: "Android")
        if (initRes.startsWith("ERR:")) {
            statusMsg.value = "Помилка ініціалізації: ${initRes.removePrefix("ERR:")}"
        }

        val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val savedNotify = prefs.getBoolean(PREF_NOTIFY_FORWARDING, false)
        notifyForwardingState.value = savedNotify
        NotificationForwarderService.forwardingEnabled = savedNotify

        decoder.onKeyframeNeeded = { NativeBridge.nativeForceIdr() }
        decoder.onDecoderError = { msg ->
            runOnUiThread {
                val formatted = "Декодер: $msg"
                statusMsg.value = formatted
                streamErrorBanner.value = formatted
            }
        }
        RemoService.onDisconnectRequested = {
            onDisconnected("відключено зі сповіщення")
        }

        discovery = RemoDiscovery(this) { list ->
            runOnUiThread { hostsState.value = list }
        }
        discovery.start()

        NotificationForwarderService.onNotificationHook = { pkg, title, text ->
            if (connectedHost.value != null && isPaired.value) {
                val appLabel = try {
                    val ai = packageManager.getApplicationInfo(pkg, 0)
                    packageManager.getApplicationLabel(ai).toString()
                } catch (_: Throwable) {
                    pkg
                }
                NativeBridge.nativeSendNotification(appLabel, title, text)
            }
        }

        handleShareIntent(intent)

        setContent {
            MaterialTheme(
                colorScheme = darkColorScheme(
                    background = DarkBg,
                    surface = CardBg,
                    primary = AccentCyan,
                    secondary = AccentEmerald
                )
            ) {
                Surface(modifier = Modifier.fillMaxSize(), color = DarkBg) {
                    RemoRoot()
                }
            }
        }
    }

    override fun onStart() {
        super.onStart()
        discovery.start()
    }

    override fun onPause() {
        if (isStreaming.value) {
            GamepadAndKeyMapper.reset()
        }
        super.onPause()
    }

    override fun onStop() {
        if (isStreaming.value) {
            GamepadAndKeyMapper.reset()
        }
        discovery.stop()
        super.onStop()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus && isStreaming.value) {
            GamepadAndKeyMapper.reset()
        }
    }

    override fun onPointerCaptureChanged(hasCapture: Boolean) {
        super.onPointerCaptureChanged(hasCapture)
        if (!hasCapture && isStreaming.value) {
            GamepadAndKeyMapper.reset()
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleShareIntent(intent)
    }

    private fun handleShareIntent(intent: Intent?) {
        if (intent?.action != Intent.ACTION_SEND) return
        val text = intent.getStringExtra(Intent.EXTRA_TEXT)?.takeIf { it.isNotBlank() }
        @Suppress("DEPRECATION")
        val uri = intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM)
        if (text == null && uri == null) return
        val label = when {
            uri != null && text != null -> "текст і файл «${resolveDisplayName(uri)}»"
            uri != null -> "файл «${resolveDisplayName(uri)}»"
            else -> "текст (${text!!.length} симв.)"
        }
        // Завжди вимагаємо явного підтвердження користувача (захист від прихованого ACTION_SEND).
        pendingShareConfirm.value = PendingShare(text, uri, label)
    }

    private fun executePendingShare(share: PendingShare) {
        if (connectedHost.value == null || !isPaired.value) {
            statusMsg.value = "Спочатку підключіться та спаруйтеся з ПК"
            return
        }
        if (!share.text.isNullOrBlank()) {
            if (share.text.toByteArray(Charsets.UTF_8).size > MAX_CLIPBOARD_BYTES) {
                statusMsg.value = "Буфер обміну завеликий (макс. 128 КіБ)"
            } else {
                NativeBridge.nativeSendClipboard(share.text)
                statusMsg.value = "Текст надіслано на ПК"
            }
        }
        if (share.streamUri != null) {
            uploadContentUri(share.streamUri)
        }
    }

    private fun truncateUtf8Prefix(s: String, maxBytes: Int): String {
        val sb = StringBuilder()
        var used = 0
        var i = 0
        while (i < s.length) {
            val cp = s.codePointAt(i)
            val charBytes = when {
                cp <= 0x7F -> 1
                cp <= 0x7FF -> 2
                cp <= 0xFFFF -> 3
                else -> 4
            }
            if (used + charBytes > maxBytes) break
            sb.appendCodePoint(cp)
            used += charBytes
            i += Character.charCount(cp)
        }
        return sb.toString()
    }

    private fun truncateFileNameUtf8(name: String, maxBytes: Int): String {
        if (name.toByteArray(Charsets.UTF_8).size <= maxBytes) return name
        val dot = name.lastIndexOf('.')
        if (dot > 0) {
            val ext = name.substring(dot)
            val extBytes = ext.toByteArray(Charsets.UTF_8).size
            if (extBytes in 2..32 && extBytes < maxBytes) {
                val prefix = truncateUtf8Prefix(name.substring(0, dot), maxBytes - extBytes)
                    .trimEnd { it == '.' || it.isWhitespace() }
                if (prefix.isNotEmpty()) return prefix + ext
            }
        }
        return truncateUtf8Prefix(name, maxBytes)
    }

    private fun resolveDisplayName(uri: Uri): String {
        val raw = try {
            contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                val idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (idx >= 0 && c.moveToFirst()) c.getString(idx) else null
            }
        } catch (_: Throwable) {
            null
        } ?: uri.lastPathSegment?.substringAfterLast('/')
            ?: "share_${System.currentTimeMillis()}.bin"
        val cleaned = raw
            .replace(Regex("[\\\\/:*?\"<>|\\u0000]"), "_")
            .trim { it == '.' || it.isWhitespace() }
        val truncated = truncateFileNameUtf8(cleaned, 180)
            .trim { it == '.' || it.isWhitespace() }
        return truncated.ifEmpty { "share_${System.currentTimeMillis()}.bin" }
    }

    private fun queryContentSize(uri: Uri): Long? = try {
        contentResolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)?.use { c ->
            val idx = c.getColumnIndex(OpenableColumns.SIZE)
            if (idx >= 0 && c.moveToFirst() && !c.isNull(idx)) c.getLong(idx) else null
        }
    } catch (_: Throwable) {
        null
    }

    private fun cleanupOldUploads(uploadsRoot: File) {
        val cutoff = System.currentTimeMillis() - 60L * 60L * 1000L
        uploadsRoot.listFiles()?.forEach { entry ->
            if (entry.lastModified() < cutoff) {
                entry.deleteRecursively()
            }
        }
    }

    private fun uploadContentUri(uri: Uri) {
        if (connectedHost.value == null || !isPaired.value) {
            statusMsg.value = "Спочатку підключіться та спаруйтеся з ПК"
            return
        }
        statusMsg.value = "Підготовка файлу..."
        Thread {
            val uploadsRoot = File(cacheDir, "uploads").apply { mkdirs() }
            cleanupOldUploads(uploadsRoot)
            val slotDir = File(uploadsRoot, UUID.randomUUID().toString()).apply { mkdirs() }
            val tid = UUID.randomUUID().toString()
            try {
                val displayName = resolveDisplayName(uri)
                val reportedSize = queryContentSize(uri)
                if (reportedSize != null && reportedSize > MAX_FILE_TRANSFER_BYTES) {
                    throw IllegalStateException("Файл перевищує ліміт 16 ГіБ")
                }
                val usable = uploadsRoot.usableSpace
                if (reportedSize != null && reportedSize > 0L && reportedSize + MIN_UPLOAD_FREE_MARGIN_BYTES > usable) {
                    throw IllegalStateException("Недостатньо вільного місця в кеші пристрою")
                }
                val temp = File(slotDir, displayName)
                val input = contentResolver.openInputStream(uri)
                    ?: throw IllegalStateException("Не вдалося відкрити файл")
                input.use { stream ->
                    temp.outputStream().use { out ->
                        val buf = ByteArray(64 * 1024)
                        var total = 0L
                        var nextSpaceCheck = UPLOAD_SPACE_CHECK_INTERVAL_BYTES
                        while (true) {
                            val n = stream.read(buf)
                            if (n <= 0) break
                            total += n.toLong()
                            if (total > MAX_FILE_TRANSFER_BYTES) {
                                throw IllegalStateException("Файл перевищує ліміт 16 ГіБ")
                            }
                            if (total >= nextSpaceCheck) {
                                nextSpaceCheck = total + UPLOAD_SPACE_CHECK_INTERVAL_BYTES
                                if (uploadsRoot.usableSpace < MIN_UPLOAD_FREE_MARGIN_BYTES) {
                                    throw IllegalStateException("Недостатньо вільного місця в кеші пристрою")
                                }
                            }
                            out.write(buf, 0, n)
                        }
                    }
                }
                val mime = contentResolver.getType(uri) ?: "application/octet-stream"
                uploadSlots[tid] = slotDir
                val ok = NativeBridge.nativeSendFile(temp.absolutePath, tid, mime)
                if (!ok) {
                    uploadSlots.remove(tid)?.deleteRecursively()
                }
                runOnUiThread {
                    statusMsg.value = if (ok) "Файл «$displayName» відправляється на ПК" else "Спочатку підключіться до ПК"
                }
            } catch (e: Throwable) {
                uploadSlots.remove(tid)
                slotDir.deleteRecursively()
                runOnUiThread {
                    statusMsg.value = "Помилка файлу: ${e.message}"
                }
            }
        }.start()
    }

    private fun parseHostAndPort(raw: String, defaultPort: Int = 48900): Pair<String, Int>? {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return null
        if (trimmed.startsWith("[")) {
            val endBracket = trimmed.indexOf(']')
            if (endBracket <= 1) return null
            val host = trimmed.substring(1, endBracket)
            val rest = trimmed.substring(endBracket + 1)
            if (rest.isEmpty()) return host to defaultPort
            if (!rest.startsWith(":")) return null
            val port = rest.substring(1).toIntOrNull() ?: return null
            return if (port in 1..65535) host to port else null
        }
        val colonIdx = trimmed.lastIndexOf(':')
        if (colonIdx > 0 && trimmed.indexOf(':') == colonIdx) {
            val host = trimmed.substring(0, colonIdx)
            val port = trimmed.substring(colonIdx + 1).toIntOrNull() ?: return null
            return if (port in 1..65535) host to port else null
        }
        return trimmed to defaultPort
    }

    private fun connectTo(ip: String, port: Int) {
        val localDecoders = LowLatencyDecoder.probeHardwareDecoders().joinToString(",")
        statusMsg.value = "Підключення до $ip:$port..."
        NativeBridge.nativeConnect(ip, port, localDecoders, this)
    }

    private fun startRemoService() {
        try {
            ContextCompat.startForegroundService(this, Intent(this, RemoService::class.java))
        } catch (_: Throwable) {
        }
    }

    private fun stopRemoService() {
        try {
            stopService(Intent(this, RemoService::class.java))
        } catch (_: Throwable) {
        }
    }

    private fun setKeepScreenOn(enabled: Boolean) {
        if (enabled) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    private fun startStream(codecToken: String, width: Int, height: Int, fps: Int, bitrateMbps: Int) {
        val hostList = hostCodecs.value.split(",").map { it.trim().lowercase() }.filter { it.isNotEmpty() }
        val localList = LowLatencyDecoder.probeHardwareDecoders()
        val chosen = if (codecToken != "auto" && codecToken in hostList && codecToken in localList) {
            codecToken
        } else {
            listOf("av1", "hevc", "h264").firstOrNull { it in hostList && it in localList }
                ?: if (codecToken != "auto") codecToken else "h264"
        }
        NativeBridge.nativeStartStream(0, width, height, fps, bitrateMbps * 1000, chosen, true, 15)
        activeTab.value = ScreenTab.STREAM
    }

    // --- NativeCallback від Rust-ядра ---
    override fun onConnected(hostName: String, codecsCsv: String, paired: Boolean) {
        runOnUiThread {
            connectedHost.value = hostName
            hostCodecs.value = codecsCsv
            isPaired.value = paired
            startRemoService()
            statusMsg.value = if (paired) "Підключено до $hostName ($codecsCsv)" else "Потрібне спарювання з $hostName"
        }
    }

    override fun onPairingPin(sasPin: String) {
        runOnUiThread { pairingPin.value = sasPin }
    }

    override fun onPaired(success: Boolean, reason: String) {
        runOnUiThread {
            pairingPin.value = null
            isPaired.value = success
            statusMsg.value = if (success) "Спарювання підтверджено" else "Відхилено: $reason"
        }
    }

    override fun onStreamReady(codec: String, width: Int, height: Int, fps: Int) {
        runOnUiThread {
            lastCodec = codec
            lastWidth = width
            lastHeight = height
            lastFps = fps
            isStreaming.value = true
            streamErrorBanner.value = null
            setKeepScreenOn(true)
            audio.start()
            val sv = surfaceView
            if (sv != null && sv.holder.surface.isValid) {
                if (decoder.start(sv.holder.surface, codec, width, height, fps)) {
                    NativeBridge.nativeForceIdr()
                }
            }
            statusMsg.value = "Стрім: $codec ${width}x${height}@${fps}"
        }
    }

    override fun onVideoFrame(data: ByteArray, keyframe: Boolean) {
        decoder.submitFrame(data, keyframe)
    }

    override fun onAudioPcm(samples: ShortArray) {
        audio.writePcm(samples)
    }

    override fun onRumble(slot: Int, largeMotor: Int, smallMotor: Int) {
        val v = vibrator ?: return
        val amp = maxOf(largeMotor, smallMotor).coerceIn(0, 255)
        try {
            if (amp <= 10) {
                v.cancel()
            } else {
                v.vibrate(VibrationEffect.createOneShot(60, amp))
            }
        } catch (_: Throwable) {
        }
    }

    override fun onStats(rttMs: Int, fecRecovered: Int, dropped: Int) {
        runOnUiThread {
            statsText.value = "RTT: ${rttMs} мс | FEC: $fecRecovered | Drop: $dropped | Dec: ${decoder.decodedFrames}"
        }
    }

    override fun onClipboard(text: String) {
        runOnUiThread {
            if (text.toByteArray(Charsets.UTF_8).size > MAX_CLIPBOARD_BYTES) {
                statusMsg.value = "Буфер обміну від ПК завеликий (>128 КБ)"
                return@runOnUiThread
            }
            try {
                val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                cm.setPrimaryClip(android.content.ClipData.newPlainText("Remo", text))
                statusMsg.value = "Буфер обміну оновлено з ПК"
            } catch (e: Throwable) {
                statusMsg.value = "Не вдалося оновити буфер: ${e.message}"
            }
        }
    }

    override fun onFileDone(transferId: String, ok: Boolean, message: String) {
        uploadSlots.remove(transferId)?.deleteRecursively()
        runOnUiThread {
            statusMsg.value = if (ok) "Файл успішно передано на ПК" else "Помилка передачі файлу: $message"
        }
    }

    override fun onError(message: String) {
        runOnUiThread {
            val formatted = "Помилка: $message"
            statusMsg.value = formatted
            if (isStreaming.value) {
                streamErrorBanner.value = formatted
            }
        }
    }

    override fun onDisconnected(reason: String) {
        runOnUiThread {
            if (isStreaming.value) {
                GamepadAndKeyMapper.reset()
            }
            isStreaming.value = false
            streamErrorBanner.value = null
            setKeepScreenOn(false)
            connectedHost.value = null
            isPaired.value = false
            pairingPin.value = null
            uploadSlots.values.forEach { it.deleteRecursively() }
            uploadSlots.clear()
            decoder.stop()
            audio.stop()
            stopRemoService()
            statusMsg.value = "Відключено: $reason"
        }
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (isStreaming.value && GamepadAndKeyMapper.handleKeyEvent(event)) {
            return true
        }
        return super.dispatchKeyEvent(event)
    }

    override fun dispatchGenericMotionEvent(event: MotionEvent): Boolean {
        if (isStreaming.value) {
            if (GamepadAndKeyMapper.handleMotionEvent(event)) return true
            if ((event.source and InputDevice.SOURCE_MOUSE) == InputDevice.SOURCE_MOUSE) {
                if (event.actionMasked == MotionEvent.ACTION_SCROLL) {
                    val dx = (event.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120f).toInt()
                    val dy = (event.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120f).toInt()
                    if (dx != 0 || dy != 0) {
                        NativeBridge.nativeSendMouseWheel(dx, dy)
                        return true
                    }
                }
            }
        }
        return super.dispatchGenericMotionEvent(event)
    }

    override fun onDestroy() {
        NotificationForwarderService.onNotificationHook = null
        RemoService.onDisconnectRequested = null
        decoder.onKeyframeNeeded = null
        decoder.onDecoderError = null
        discovery.stop()
        decoder.stop()
        audio.stop()
        setKeepScreenOn(false)
        uploadSlots.values.forEach { it.deleteRecursively() }
        uploadSlots.clear()
        NativeBridge.nativeDisconnect()
        stopRemoService()
        super.onDestroy()
    }

    @Composable
    private fun RemoRoot() {
        val tab by activeTab
        val pin by pairingPin
        val pendingShare by pendingShareConfirm
        val status by statusMsg

        if (pin != null) {
            AlertDialog(
                onDismissRequest = {},
                title = { Text("Підтвердження спарювання") },
                text = {
                    Column {
                        Text("Звірте цей 6-значний PIN-код на екрані Windows ПК:")
                        Spacer(Modifier.height(12.dp))
                        Text(
                            text = pin.orEmpty(),
                            fontSize = 32.sp,
                            fontWeight = FontWeight.Bold,
                            color = AccentCyan
                        )
                    }
                },
                confirmButton = {
                    TextButton(onClick = {
                        NativeBridge.nativeConfirmPairing(true)
                        pairingPin.value = null
                        statusMsg.value = "Очікування підтвердження на ПК..."
                    }) { Text("Прийняти") }
                },
                dismissButton = {
                    TextButton(onClick = {
                        NativeBridge.nativeConfirmPairing(false)
                        pairingPin.value = null
                        statusMsg.value = "Спарювання відхилено"
                    }) { Text("Відхилити", color = Color(0xFFF87171)) }
                }
            )
        }

        if (pendingShare != null) {
            val item = pendingShare!!
            AlertDialog(
                onDismissRequest = { pendingShareConfirm.value = null },
                title = { Text("Надіслати на ПК?") },
                text = {
                    val host = connectedHost.value
                    if (host != null && isPaired.value) {
                        Text("Надіслати ${item.label} на «$host»?")
                    } else {
                        Text("Отримано ${item.label}. Спочатку підключіться до ПК, щоб надіслати.")
                    }
                },
                confirmButton = {
                    TextButton(onClick = {
                        pendingShareConfirm.value = null
                        executePendingShare(item)
                    }) { Text("Надіслати") }
                },
                dismissButton = {
                    TextButton(onClick = { pendingShareConfirm.value = null }) { Text("Скасувати") }
                }
            )
        }

        Scaffold(
            containerColor = DarkBg,
            bottomBar = {
                if (tab != ScreenTab.STREAM) {
                    NavigationBar(containerColor = CardBg) {
                        NavigationBarItem(
                            selected = tab == ScreenTab.CONNECT,
                            onClick = { activeTab.value = ScreenTab.CONNECT },
                            icon = { Icon(Icons.Default.Computer, null) },
                            label = { Text("ПК") }
                        )
                        NavigationBarItem(
                            selected = tab == ScreenTab.STREAM,
                            onClick = { activeTab.value = ScreenTab.STREAM },
                            icon = { Icon(Icons.Default.SportsEsports, null) },
                            label = { Text("Екран") }
                        )
                        NavigationBarItem(
                            selected = tab == ScreenTab.COMPANION,
                            onClick = { activeTab.value = ScreenTab.COMPANION },
                            icon = { Icon(Icons.Default.Tune, null) },
                            label = { Text("Пульт") }
                        )
                        NavigationBarItem(
                            selected = tab == ScreenTab.SETTINGS,
                            onClick = { activeTab.value = ScreenTab.SETTINGS },
                            icon = { Icon(Icons.Default.Settings, null) },
                            label = { Text("Опції") }
                        )
                    }
                }
            }
        ) { padding ->
            Column(Modifier.padding(padding).fillMaxSize()) {
                if (tab != ScreenTab.STREAM) {
                    Text(
                        status,
                        color = Color(0xFF94A3B8),
                        fontSize = 12.sp,
                        modifier = Modifier.fillMaxWidth().background(CardBg).padding(horizontal = 16.dp, vertical = 6.dp)
                    )
                }
                Box(Modifier.weight(1f).fillMaxWidth()) {
                    when (tab) {
                        ScreenTab.CONNECT -> ConnectScreen()
                        ScreenTab.STREAM -> StreamScreen()
                        ScreenTab.COMPANION -> CompanionScreen()
                        ScreenTab.SETTINGS -> SettingsScreen()
                    }
                }
            }
        }
    }

    @OptIn(ExperimentalLayoutApi::class)
    @Composable
    private fun ConnectScreen() {
        val hosts by hostsState
        val connected by connectedHost
        val paired by isPaired
        var manualIp by manualIpState
        var fps by fpsState
        var bitrate by bitrateState
        var selectedCodec by selectedCodecState
        var resolutionPreset by resolutionPresetState

        LazyColumn(
            modifier = Modifier.fillMaxSize().padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            item {
                Text("Remo", fontSize = 26.sp, fontWeight = FontWeight.Bold, color = AccentCyan)
            }

            if (connected != null) {
                item {
                    Card(colors = CardDefaults.cardColors(containerColor = CardBg)) {
                        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            Text(
                                if (paired) "Підключено: $connected" else "Очікування спарювання: $connected",
                                fontWeight = FontWeight.SemiBold,
                                color = if (paired) AccentEmerald else AccentCyan
                            )
                            if (paired) {
                                FlowRow(
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    verticalArrangement = Arrangement.spacedBy(4.dp)
                                ) {
                                    FilterChip(selected = fps == 60, onClick = { fps = 60 }, label = { Text("60 FPS") })
                                    FilterChip(selected = fps == 120, onClick = { fps = 120 }, label = { Text("120 FPS") })
                                    FilterChip(selected = bitrate == 25, onClick = { bitrate = 25 }, label = { Text("25 Mbps") })
                                    FilterChip(selected = bitrate == 45, onClick = { bitrate = 45 }, label = { Text("45 Mbps") })
                                }
                                FlowRow(
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                    verticalArrangement = Arrangement.spacedBy(4.dp)
                                ) {
                                    listOf("auto" to "Auto", "av1" to "AV1", "hevc" to "HEVC", "h264" to "H.264").forEach { (tok, label) ->
                                        FilterChip(
                                            selected = selectedCodec == tok,
                                            onClick = { selectedCodec = tok },
                                            label = { Text(label, fontSize = 11.sp) }
                                        )
                                    }
                                }
                                FlowRow(
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                    verticalArrangement = Arrangement.spacedBy(4.dp)
                                ) {
                                    listOf("native" to "Native", "1080p" to "1080p", "720p" to "720p").forEach { (res, label) ->
                                        FilterChip(
                                            selected = resolutionPreset == res,
                                            onClick = { resolutionPreset = res },
                                            label = { Text(label, fontSize = 11.sp) }
                                        )
                                    }
                                }
                                Button(
                                    onClick = {
                                        val (w, h) = when (resolutionPreset) {
                                            "native" -> 0 to 0
                                            "720p" -> 1280 to 720
                                            else -> 1920 to 1080
                                        }
                                        startStream(selectedCodec, w, h, fps, bitrate)
                                    },
                                    modifier = Modifier.fillMaxWidth()
                                ) {
                                    Icon(Icons.Default.PlayArrow, null)
                                    Spacer(Modifier.width(6.dp))
                                    Text("Запустити екран / гру")
                                }
                            }
                            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                OutlinedButton(
                                    onClick = {
                                        NativeBridge.nativeDisconnect()
                                        onDisconnected("відключено користувачем")
                                    },
                                    modifier = Modifier.weight(1f)
                                ) { Text("Відключитись") }
                                OutlinedButton(
                                    onClick = { NativeBridge.nativeForgetCurrentHost() },
                                    modifier = Modifier.weight(1f)
                                ) { Text("Забути ПК") }
                            }
                        }
                    }
                }
            }

            item {
                OutlinedTextField(
                    value = manualIp,
                    onValueChange = { manualIp = it },
                    label = { Text("IP-адреса ПК (вручну, напр. 192.168.1.10:48900)") },
                    modifier = Modifier.fillMaxWidth(),
                    trailingIcon = {
                        IconButton(onClick = {
                            val parsed = parseHostAndPort(manualIp)
                            if (parsed != null) {
                                connectTo(parsed.first, parsed.second)
                            } else {
                                statusMsg.value = "Некоректна адреса або порт (1..65535)"
                            }
                        }) {
                            Icon(Icons.AutoMirrored.Filled.ArrowForward, null, tint = AccentCyan)
                        }
                    }
                )
            }

            item {
                Text("Знайдені комп’ютери (mDNS)", fontWeight = FontWeight.Medium, fontSize = 15.sp)
            }
            items(hosts) { h ->
                Card(
                    modifier = Modifier.fillMaxWidth().clickable { connectTo(h.hostIp, h.controlPort) },
                    colors = CardDefaults.cardColors(containerColor = CardBg)
                ) {
                    Row(Modifier.padding(14.dp), verticalAlignment = Alignment.CenterVertically) {
                        Icon(Icons.Default.DesktopWindows, null, tint = AccentCyan)
                        Spacer(Modifier.width(12.dp))
                        Column {
                            Text(h.displayName, fontWeight = FontWeight.SemiBold)
                            Text("${h.hostIp}:${h.controlPort} • ${h.codecs}", fontSize = 12.sp, color = Color(0xFF94A3B8))
                        }
                    }
                }
            }
        }
    }

    @Composable
    private fun StreamScreen() {
        var showGamepad by showGamepadState
        val stats by statsText
        val streaming by isStreaming
        val status by statusMsg
        val streamError by streamErrorBanner

        if (!streaming) {
            Box(Modifier.fillMaxSize().background(DarkBg), contentAlignment = Alignment.Center) {
                Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text("Стрім не запущено", color = Color(0xFF94A3B8))
                    Text(status, color = Color(0xFF64748B), fontSize = 12.sp)
                    Button(onClick = { activeTab.value = ScreenTab.CONNECT }) {
                        Text("Повернутися до вибору ПК")
                    }
                }
            }
            return
        }

        Box(Modifier.fillMaxSize().background(Color.Black)) {
            AndroidView(
                modifier = Modifier.fillMaxSize().pointerInput(Unit) {
                    detectDragGestures { change, dragAmount ->
                        change.consume()
                        touchAccumX += dragAmount.x * 2f
                        touchAccumY += dragAmount.y * 2f
                        val dx = touchAccumX.toInt()
                        val dy = touchAccumY.toInt()
                        if (dx != 0 || dy != 0) {
                            touchAccumX -= dx
                            touchAccumY -= dy
                            NativeBridge.nativeSendMouseRelative(dx, dy)
                        }
                    }
                },
                factory = { ctx ->
                    SurfaceView(ctx).also { sv ->
                        surfaceView = sv
                        sv.isFocusable = true
                        sv.isFocusableInTouchMode = true
                        sv.requestFocus()
                        sv.holder.addCallback(object : SurfaceHolder.Callback {
                            override fun surfaceCreated(holder: SurfaceHolder) {
                                if (isStreaming.value) {
                                    if (decoder.start(holder.surface, lastCodec, lastWidth, lastHeight, lastFps)) {
                                        // Запитуємо свіжий IDR, щоб не чекати наступного GOP.
                                        NativeBridge.nativeForceIdr()
                                    }
                                }
                            }
                            override fun surfaceChanged(h: SurfaceHolder, f: Int, w: Int, ht: Int) {}
                            override fun surfaceDestroyed(holder: SurfaceHolder) {
                                decoder.stop()
                                if (surfaceView === sv) {
                                    surfaceView = null
                                }
                            }
                        })
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                            sv.setOnCapturedPointerListener { _, ev ->
                                when (ev.actionMasked) {
                                    MotionEvent.ACTION_MOVE -> {
                                        capturedAccumX += ev.x
                                        capturedAccumY += ev.y
                                        val dx = capturedAccumX.toInt()
                                        val dy = capturedAccumY.toInt()
                                        if (dx != 0 || dy != 0) {
                                            capturedAccumX -= dx
                                            capturedAccumY -= dy
                                            NativeBridge.nativeSendMouseRelative(dx, dy)
                                        }
                                        true
                                    }
                                    MotionEvent.ACTION_BUTTON_PRESS,
                                    MotionEvent.ACTION_BUTTON_RELEASE -> {
                                        val down = ev.actionMasked == MotionEvent.ACTION_BUTTON_PRESS
                                        val btn = when (ev.actionButton) {
                                            MotionEvent.BUTTON_PRIMARY -> MouseBtn.LEFT
                                            MotionEvent.BUTTON_SECONDARY -> MouseBtn.RIGHT
                                            MotionEvent.BUTTON_TERTIARY -> MouseBtn.MIDDLE
                                            MotionEvent.BUTTON_BACK -> MouseBtn.X1
                                            MotionEvent.BUTTON_FORWARD -> MouseBtn.X2
                                            else -> 0
                                        }
                                        if (btn != 0) {
                                            GamepadAndKeyMapper.sendMouseButton(btn, down)
                                            true
                                        } else false
                                    }
                                    MotionEvent.ACTION_SCROLL -> {
                                        val dx = (ev.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120f).toInt()
                                        val dy = (ev.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120f).toInt()
                                        if (dx != 0 || dy != 0) {
                                            NativeBridge.nativeSendMouseWheel(dx, dy)
                                            true
                                        } else false
                                    }
                                    else -> false
                                }
                            }
                        }
                    }
                }
            )

            Row(
                Modifier.align(Alignment.TopCenter).fillMaxWidth().padding(8.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Surface(color = Color(0x990F172A), shape = RoundedCornerShape(8.dp)) {
                    Text(stats, modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp), fontSize = 11.sp, color = AccentEmerald)
                }
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    IconButton(onClick = { showGamepad = !showGamepad }) {
                        Icon(Icons.Default.SportsEsports, null, tint = if (showGamepad) AccentCyan else Color.White)
                    }
                    IconButton(onClick = {
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                            surfaceView?.requestFocus()
                            surfaceView?.requestPointerCapture()
                        }
                    }) {
                        Icon(Icons.Default.Mouse, null, tint = Color.White)
                    }
                    IconButton(onClick = {
                        GamepadAndKeyMapper.reset()
                        NativeBridge.nativeStopStream()
                        isStreaming.value = false
                        streamErrorBanner.value = null
                        setKeepScreenOn(false)
                        decoder.stop()
                        audio.stop()
                        activeTab.value = ScreenTab.CONNECT
                    }) {
                        Icon(Icons.Default.Close, null, tint = Color(0xFFF87171))
                    }
                }
            }

            if (streamError != null) {
                Surface(
                    color = Color(0xDD7F1D1D),
                    shape = RoundedCornerShape(8.dp),
                    modifier = Modifier
                        .align(Alignment.TopCenter)
                        .fillMaxWidth()
                        .padding(top = 56.dp, start = 8.dp, end = 8.dp)
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween
                    ) {
                        Text(
                            text = streamError.orEmpty(),
                            color = Color.White,
                            fontSize = 11.sp,
                            modifier = Modifier.weight(1f)
                        )
                        IconButton(
                            onClick = { streamErrorBanner.value = null },
                            modifier = Modifier.size(28.dp)
                        ) {
                            Icon(Icons.Default.Close, null, tint = Color.White, modifier = Modifier.size(16.dp))
                        }
                    }
                }
            }

            if (showGamepad) {
                OnScreenGamepadOverlay(Modifier.align(Alignment.BottomCenter).fillMaxWidth().padding(12.dp))
            } else {
                Row(Modifier.align(Alignment.BottomEnd).padding(16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    HoldMouseButton("LMB", MouseBtn.LEFT)
                    HoldMouseButton("RMB", MouseBtn.RIGHT)
                }
            }
        }
    }

    @Composable
    private fun HoldMouseButton(label: String, button: Int) {
        var pressed by remember { mutableStateOf(false) }
        DisposableEffect(button) {
            onDispose {
                if (pressed) {
                    GamepadAndKeyMapper.sendMouseButton(button, false)
                }
            }
        }
        Surface(
            color = if (pressed) AccentCyan else Color(0xAA1E293B),
            shape = RoundedCornerShape(10.dp),
            modifier = Modifier.pointerInput(button) {
                awaitPointerEventScope {
                    while (true) {
                        val ev = awaitPointerEvent()
                        ev.changes.forEach { it.consume() }
                        val down = ev.changes.any { it.pressed }
                        if (down != pressed) {
                            pressed = down
                            GamepadAndKeyMapper.sendMouseButton(button, down)
                        }
                    }
                }
            }
        ) {
            Text(
                label,
                color = Color.White,
                fontWeight = FontWeight.Bold,
                modifier = Modifier.padding(horizontal = 16.dp, vertical = 10.dp)
            )
        }
    }

    @Composable
    private fun OnScreenGamepadOverlay(modifier: Modifier) {
        Column(modifier, verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    TriggerPill("LT", isLeft = true)
                    PadPill("LB", GamepadBtn.LEFT_SHOULDER)
                }
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    PadPill("BACK", GamepadBtn.BACK)
                    PadPill("START", GamepadBtn.START)
                }
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    PadPill("RB", GamepadBtn.RIGHT_SHOULDER)
                    TriggerPill("RT", isLeft = false)
                }
            }
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.Bottom) {
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
                    AnalogStick(onMove = { x, y -> GamepadAndKeyMapper.setVirtualLeftStick(x, y) })
                    Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        PadBtn("▲", GamepadBtn.DPAD_UP)
                        Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                            PadBtn("◀", GamepadBtn.DPAD_LEFT)
                            PadBtn("▶", GamepadBtn.DPAD_RIGHT)
                        }
                        PadBtn("▼", GamepadBtn.DPAD_DOWN)
                    }
                }
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
                    AnalogStick(onMove = { x, y -> GamepadAndKeyMapper.setVirtualRightStick(x, y) })
                    Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        PadBtn("Y", GamepadBtn.Y)
                        Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                            PadBtn("X", GamepadBtn.X)
                            PadBtn("B", GamepadBtn.B)
                        }
                        PadBtn("A", GamepadBtn.A)
                    }
                }
            }
        }
    }

    @Composable
    private fun AnalogStick(onMove: (Float, Float) -> Unit) {
        var knobX by remember { mutableFloatStateOf(0f) }
        var knobY by remember { mutableFloatStateOf(0f) }
        val density = LocalDensity.current
        val maxRadiusPx = remember(density) { with(density) { 30.dp.toPx() } }

        DisposableEffect(Unit) {
            onDispose { onMove(0f, 0f) }
        }

        Box(
            modifier = Modifier
                .size(104.dp)
                .clip(CircleShape)
                .background(Color(0x441E293B))
                .pointerInput(Unit) {
                    detectDragGestures(
                        onDragEnd = {
                            knobX = 0f; knobY = 0f
                            onMove(0f, 0f)
                        },
                        onDragCancel = {
                            knobX = 0f; knobY = 0f
                            onMove(0f, 0f)
                        }
                    ) { change, dragAmount ->
                        change.consume()
                        val nx = knobX + dragAmount.x
                        val ny = knobY + dragAmount.y
                        val dist = kotlin.math.hypot(nx, ny)
                        val clamped = if (dist > maxRadiusPx) maxRadiusPx / dist else 1f
                        knobX = nx * clamped
                        knobY = ny * clamped
                        onMove(knobX / maxRadiusPx, knobY / maxRadiusPx)
                    }
                },
            contentAlignment = Alignment.Center
        ) {
            Box(
                modifier = Modifier
                    .offset { androidx.compose.ui.unit.IntOffset(knobX.toInt(), knobY.toInt()) }
                    .size(44.dp)
                    .clip(CircleShape)
                    .background(Color(0xAA38BDF8))
            )
        }
    }

    @Composable
    private fun PadPill(label: String, bit: Int) {
        var isDown by remember(bit) { mutableStateOf(false) }
        DisposableEffect(bit) {
            onDispose { GamepadAndKeyMapper.setVirtualButton(bit, false) }
        }
        Box(
            modifier = Modifier
                .clip(RoundedCornerShape(10.dp))
                .background(if (isDown) AccentCyan else Color(0x661E293B))
                .pointerInput(bit) {
                    awaitPointerEventScope {
                        while (true) {
                            val ev = awaitPointerEvent()
                            ev.changes.forEach { it.consume() }
                            val down = ev.changes.any { it.pressed }
                            if (down != isDown) {
                                isDown = down
                                GamepadAndKeyMapper.setVirtualButton(bit, down)
                            }
                        }
                    }
                }
                .padding(horizontal = 12.dp, vertical = 7.dp),
            contentAlignment = Alignment.Center
        ) {
            Text(label, fontSize = 11.sp, fontWeight = FontWeight.Bold, color = Color.White)
        }
    }

    @Composable
    private fun TriggerPill(label: String, isLeft: Boolean) {
        var isDown by remember(isLeft) { mutableStateOf(false) }
        DisposableEffect(isLeft) {
            onDispose { GamepadAndKeyMapper.setVirtualTrigger(isLeft, 0f) }
        }
        Box(
            modifier = Modifier
                .clip(RoundedCornerShape(10.dp))
                .background(if (isDown) AccentEmerald else Color(0x6638BDF8))
                .pointerInput(isLeft) {
                    awaitPointerEventScope {
                        while (true) {
                            val ev = awaitPointerEvent()
                            ev.changes.forEach { it.consume() }
                            val down = ev.changes.any { it.pressed }
                            if (down != isDown) {
                                isDown = down
                                GamepadAndKeyMapper.setVirtualTrigger(isLeft, if (down) 1f else 0f)
                            }
                        }
                    }
                }
                .padding(horizontal = 12.dp, vertical = 7.dp),
            contentAlignment = Alignment.Center
        ) {
            Text(label, fontSize = 11.sp, fontWeight = FontWeight.Bold, color = Color.White)
        }
    }

    @Composable
    private fun PadBtn(label: String, bit: Int) {
        var isDown by remember(bit) { mutableStateOf(false) }
        DisposableEffect(bit) {
            onDispose { GamepadAndKeyMapper.setVirtualButton(bit, false) }
        }
        Box(
            modifier = Modifier
                .size(44.dp)
                .clip(CircleShape)
                .background(if (isDown) AccentCyan else Color(0x661E293B))
                .pointerInput(bit) {
                    awaitPointerEventScope {
                        while (true) {
                            val ev = awaitPointerEvent()
                            ev.changes.forEach { it.consume() }
                            val down = ev.changes.any { it.pressed }
                            if (down != isDown) {
                                isDown = down
                                GamepadAndKeyMapper.setVirtualButton(bit, down)
                            }
                        }
                    }
                },
            contentAlignment = Alignment.Center
        ) {
            Text(label, fontWeight = FontWeight.Bold, color = Color.White, fontSize = 13.sp)
        }
    }

    @Composable
    private fun CompanionScreen() {
        val ctx = LocalContext.current
        val connected by connectedHost
        val paired by isPaired
        val ready = connected != null && paired
        var volume by volumeState
        var lastSentVolume by lastSentVolumeState
        val filePicker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            if (uri != null) uploadContentUri(uri)
        }

        Column(
            Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            Text("Пульт ПК", fontSize = 22.sp, fontWeight = FontWeight.Bold)
            if (!ready) {
                Text("Підключіться та спаруйтеся з ПК, щоб керувати пультом.", color = Color(0xFF94A3B8), fontSize = 13.sp)
            }
            Card(colors = CardDefaults.cardColors(containerColor = CardBg)) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text("Медіа та гучність", fontWeight = FontWeight.SemiBold)
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceEvenly) {
                        IconButton(enabled = ready, onClick = { NativeBridge.nativeSendMediaCommand(2, 0) }) { Icon(Icons.Default.SkipPrevious, null) }
                        IconButton(enabled = ready, onClick = { NativeBridge.nativeSendMediaCommand(0, 0) }) { Icon(Icons.Default.PlayArrow, null) }
                        IconButton(enabled = ready, onClick = { NativeBridge.nativeSendMediaCommand(1, 0) }) { Icon(Icons.Default.SkipNext, null) }
                        IconButton(enabled = ready, onClick = { NativeBridge.nativeSendMediaCommand(6, 0) }) { Icon(Icons.AutoMirrored.Filled.VolumeMute, null) }
                    }
                    Slider(
                        enabled = ready,
                        value = volume,
                        onValueChange = {
                            volume = it
                            val pct = it.toInt()
                            if (pct != lastSentVolume) {
                                lastSentVolume = pct
                                NativeBridge.nativeSendMediaCommand(7, pct)
                            }
                        },
                        valueRange = 0f..100f
                    )
                }
            }

            Button(
                enabled = ready,
                onClick = {
                    val cm = ctx.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                    val text = cm.primaryClip?.getItemAt(0)?.coerceToText(ctx)?.toString().orEmpty()
                    if (text.isNotBlank()) {
                        if (text.toByteArray(Charsets.UTF_8).size > MAX_CLIPBOARD_BYTES) {
                            statusMsg.value = "Буфер обміну завеликий (макс. 128 КіБ)"
                        } else {
                            NativeBridge.nativeSendClipboard(text)
                            statusMsg.value = "Буфер надіслано на ПК"
                        }
                    }
                },
                modifier = Modifier.fillMaxWidth()
            ) {
                Icon(Icons.Default.ContentPaste, null)
                Spacer(Modifier.width(8.dp))
                Text("Надіслати буфер обміну на ПК")
            }

            Button(
                enabled = ready,
                onClick = { filePicker.launch(arrayOf("*/*")) },
                modifier = Modifier.fillMaxWidth()
            ) {
                Icon(Icons.Default.UploadFile, null)
                Spacer(Modifier.width(8.dp))
                Text("Надіслати файл на ПК")
            }

            Card(colors = CardDefaults.cardColors(containerColor = CardBg)) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text("Живлення (якщо увімкнено на ПК)", fontWeight = FontWeight.SemiBold)
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        OutlinedButton(enabled = ready, onClick = { NativeBridge.nativeSendPowerCommand(0) }, modifier = Modifier.weight(1f)) {
                            Text("Lock")
                        }
                        OutlinedButton(enabled = ready, onClick = { NativeBridge.nativeSendPowerCommand(1) }, modifier = Modifier.weight(1f)) {
                            Text("Екран вимк.")
                        }
                        OutlinedButton(enabled = ready, onClick = { NativeBridge.nativeSendPowerCommand(2) }, modifier = Modifier.weight(1f)) {
                            Text("Сон")
                        }
                    }
                }
            }
        }
    }

    @Composable
    private fun SettingsScreen() {
        val ctx = LocalContext.current
        val decoders = remember { LowLatencyDecoder.probeHardwareDecoders().joinToString(" → ") }
        val notifPerm = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {}
        val notifyEnabled by notifyForwardingState

        Column(
            Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            Text("Налаштування та дозволи", fontSize = 22.sp, fontWeight = FontWeight.Bold)
            Card(colors = CardDefaults.cardColors(containerColor = CardBg)) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text("Апаратні декодери пристрою", fontWeight = FontWeight.SemiBold)
                    Text(decoders.uppercase(), color = AccentCyan, fontSize = 13.sp)
                    Text("Пріоритет ефективності: AV1 → HEVC → H.264", fontSize = 12.sp, color = Color(0xFF94A3B8))
                }
            }

            Card(colors = CardDefaults.cardColors(containerColor = CardBg)) {
                Row(
                    Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text("Пересилати сповіщення на ПК", fontSize = 14.sp)
                    Switch(
                        checked = notifyEnabled,
                        onCheckedChange = { enabled ->
                            notifyForwardingState.value = enabled
                            NotificationForwarderService.forwardingEnabled = enabled
                            ctx.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                                .edit()
                                .putBoolean(PREF_NOTIFY_FORWARDING, enabled)
                                .apply()
                        }
                    )
                }
            }

            OutlinedButton(
                onClick = {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                        ContextCompat.checkSelfPermission(ctx, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
                    ) {
                        notifPerm.launch(Manifest.permission.POST_NOTIFICATIONS)
                    }
                },
                modifier = Modifier.fillMaxWidth()
            ) { Text("Дозвіл на сповіщення (Foreground Service)") }

            OutlinedButton(
                onClick = {
                    try {
                        startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
                    } catch (_: ActivityNotFoundException) {
                        statusMsg.value = "Налаштування сповіщень недоступні на цьому пристрої"
                    }
                },
                modifier = Modifier.fillMaxWidth()
            ) { Text("Доступ до сповіщень Android") }

            OutlinedButton(
                onClick = {
                    try {
                        val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
                        if (!pm.isIgnoringBatteryOptimizations(packageName)) {
                            startActivity(
                                Intent(
                                    Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                                    Uri.parse("package:$packageName")
                                )
                            )
                        }
                    } catch (_: ActivityNotFoundException) {
                        statusMsg.value = "Налаштування батареї недоступні на цьому пристрої"
                    }
                },
                modifier = Modifier.fillMaxWidth()
            ) { Text("Вимкнути оптимізацію батареї для фону") }
        }
    }
}
