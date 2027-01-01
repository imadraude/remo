package dev.remo.ui

import android.Manifest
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
import android.provider.OpenableColumns
import android.provider.Settings
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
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
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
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

private val DarkBg = Color(0xFF0F172A)
private val CardBg = Color(0xFF1E293B)
private val AccentCyan = Color(0xFF38BDF8)
private val AccentEmerald = Color(0xFF34D399)

enum class ScreenTab { CONNECT, STREAM, COMPANION, SETTINGS }

class MainActivity : ComponentActivity(), NativeCallback {
    private val decoder = LowLatencyDecoder()
    private val audio = AudioOutput()
    private lateinit var discovery: RemoDiscovery
    private var surfaceView: SurfaceView? = null
    private var vibrator: Vibrator? = null

    private val hostsState = mutableStateOf<List<DiscoveredHost>>(emptyList())
    private val connectedHost = mutableStateOf<String?>(null)
    private val hostCodecs = mutableStateOf("h264")
    private val isPaired = mutableStateOf(false)
    private val pairingPin = mutableStateOf<String?>(null)
    private val isStreaming = mutableStateOf(false)
    private val statsText = mutableStateOf("RTT: -- мс | FEC: 0 | Drop: 0")
    private val statusMsg = mutableStateOf("Пошук ПК у локальній мережі...")
    private val activeTab = mutableStateOf(ScreenTab.CONNECT)
    private var lastCodec: String = "hevc"
    private var lastWidth: Int = 1920
    private var lastHeight: Int = 1080
    private var lastFps: Int = 60

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        @Suppress("DEPRECATION")
        vibrator = getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
        NativeBridge.nativeInit(filesDir.absolutePath, Build.MODEL ?: "Android")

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

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleShareIntent(intent)
    }

    private fun handleShareIntent(intent: Intent?) {
        if (intent?.action != Intent.ACTION_SEND) return
        val text = intent.getStringExtra(Intent.EXTRA_TEXT)
        if (!text.isNullOrBlank()) {
            NativeBridge.nativeSendClipboard(text)
            statusMsg.value = "Текст надіслано на ПК"
            return
        }
        @Suppress("DEPRECATION")
        val uri = intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM) ?: return
        uploadContentUri(uri)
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
            .trim()
            .trim('.')
            .take(160)
        return cleaned.ifEmpty { "share_${System.currentTimeMillis()}.bin" }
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
        try {
            val uploadsRoot = File(cacheDir, "uploads").apply { mkdirs() }
            cleanupOldUploads(uploadsRoot)
            val displayName = resolveDisplayName(uri)
            val slotDir = File(uploadsRoot, UUID.randomUUID().toString()).apply { mkdirs() }
            val temp = File(slotDir, displayName)
            contentResolver.openInputStream(uri)?.use { input ->
                temp.outputStream().use { out -> input.copyTo(out) }
            }
            val mime = contentResolver.getType(uri) ?: "application/octet-stream"
            val ok = NativeBridge.nativeSendFile(temp.absolutePath, UUID.randomUUID().toString(), mime)
            statusMsg.value = if (ok) "Файл «$displayName» відправлено на ПК" else "Спочатку підключіться до ПК"
        } catch (e: Throwable) {
            statusMsg.value = "Помилка файлу: ${e.message}"
        }
    }

    private fun connectTo(ip: String, port: Int) {
        val localDecoders = LowLatencyDecoder.probeHardwareDecoders().joinToString(",")
        statusMsg.value = "Підключення до $ip:$port..."
        NativeBridge.nativeConnect(ip, port, localDecoders, this)
        ContextCompat.startForegroundService(this, Intent(this, RemoService::class.java))
    }

    private fun startStream(codecToken: String, fps: Int, bitrateMbps: Int) {
        val preferred = hostCodecs.value
            .split(",")
            .firstOrNull { it in LowLatencyDecoder.probeHardwareDecoders() }
            ?: codecToken
        NativeBridge.nativeStartStream(0, 1920, 1080, fps, bitrateMbps * 1000, preferred, true, 15)
        activeTab.value = ScreenTab.STREAM
    }

    // --- NativeCallback від Rust-ядра ---
    override fun onConnected(hostName: String, codecsCsv: String, paired: Boolean) {
        runOnUiThread {
            connectedHost.value = hostName
            hostCodecs.value = codecsCsv
            isPaired.value = paired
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
            audio.start()
            val sv = surfaceView
            if (sv != null && sv.holder.surface.isValid) {
                decoder.start(sv.holder.surface, codec, width, height, fps)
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
        val amp = maxOf(largeMotor, smallMotor).coerceIn(0, 255)
        if (amp > 10) {
            vibrator?.vibrate(VibrationEffect.createOneShot(60, amp))
        }
    }

    override fun onStats(rttMs: Int, fecRecovered: Int, dropped: Int) {
        runOnUiThread {
            statsText.value = "RTT: ${rttMs} мс | FEC: $fecRecovered | Drop: $dropped"
        }
    }

    override fun onClipboard(text: String) {
        runOnUiThread {
            val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
            cm.setPrimaryClip(android.content.ClipData.newPlainText("Remo", text))
            statusMsg.value = "Буфер обміну оновлено з ПК"
        }
    }

    override fun onError(message: String) {
        runOnUiThread { statusMsg.value = "Помилка: $message" }
    }

    override fun onDisconnected(reason: String) {
        runOnUiThread {
            isStreaming.value = false
            connectedHost.value = null
            decoder.stop()
            audio.stop()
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
        if (isStreaming.value && GamepadAndKeyMapper.handleMotionEvent(event)) {
            return true
        }
        return super.dispatchGenericMotionEvent(event)
    }

    override fun onDestroy() {
        NotificationForwarderService.onNotificationHook = null
        discovery.stop()
        decoder.stop()
        audio.stop()
        NativeBridge.nativeDisconnect()
        super.onDestroy()
    }

    @Composable
    private fun RemoRoot() {
        val tab by activeTab
        val pin by pairingPin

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
                    TextButton(onClick = { pairingPin.value = null }) { Text("Закрити") }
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
            Box(Modifier.padding(padding).fillMaxSize()) {
                when (tab) {
                    ScreenTab.CONNECT -> ConnectScreen()
                    ScreenTab.STREAM -> StreamScreen()
                    ScreenTab.COMPANION -> CompanionScreen()
                    ScreenTab.SETTINGS -> SettingsScreen()
                }
            }
        }
    }

    @Composable
    private fun ConnectScreen() {
        val hosts by hostsState
        val status by statusMsg
        val connected by connectedHost
        val paired by isPaired
        var manualIp by remember { mutableStateOf("") }
        var fps by remember { mutableIntStateOf(60) }
        var bitrate by remember { mutableIntStateOf(25) }
        var selectedCodec by remember { mutableStateOf("auto") }

        Column(Modifier.fillMaxSize().padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("Remo", fontSize = 26.sp, fontWeight = FontWeight.Bold, color = AccentCyan)
            Text(status, color = Color(0xFF94A3B8), fontSize = 13.sp)

            if (connected != null && paired) {
                Card(colors = CardDefaults.cardColors(containerColor = CardBg)) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("Підключено: $connected", fontWeight = FontWeight.SemiBold, color = AccentEmerald)
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            FilterChip(selected = fps == 60, onClick = { fps = 60 }, label = { Text("60 FPS") })
                            FilterChip(selected = fps == 120, onClick = { fps = 120 }, label = { Text("120 FPS") })
                            FilterChip(selected = bitrate == 25, onClick = { bitrate = 25 }, label = { Text("25 Mbps") })
                            FilterChip(selected = bitrate == 45, onClick = { bitrate = 45 }, label = { Text("45 Mbps") })
                        }
                        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            listOf("auto" to "Auto", "av1" to "AV1", "hevc" to "HEVC", "h264" to "H.264").forEach { (tok, label) ->
                                FilterChip(
                                    selected = selectedCodec == tok,
                                    onClick = { selectedCodec = tok },
                                    label = { Text(label, fontSize = 11.sp) }
                                )
                            }
                        }
                        Button(
                            onClick = {
                                val pref = if (selectedCodec == "auto") "av1" else selectedCodec
                                startStream(pref, fps, bitrate)
                            },
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Icon(Icons.Default.PlayArrow, null)
                            Spacer(Modifier.width(6.dp))
                            Text("Запустити екран / гру")
                        }
                    }
                }
            }

            OutlinedTextField(
                value = manualIp,
                onValueChange = { manualIp = it },
                label = { Text("IP-адреса ПК (вручну)") },
                modifier = Modifier.fillMaxWidth(),
                trailingIcon = {
                    IconButton(onClick = {
                        if (manualIp.isNotBlank()) connectTo(manualIp.trim(), 48900)
                    }) {
                        Icon(Icons.AutoMirrored.Filled.ArrowForward, null, tint = AccentCyan)
                    }
                }
            )

            Text("Знайдені комп’ютери (mDNS)", fontWeight = FontWeight.Medium, fontSize = 15.sp)
            LazyColumn(verticalArrangement = Arrangement.spacedBy(8.dp)) {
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
    }

    @Composable
    private fun StreamScreen() {
        var showGamepad by remember { mutableStateOf(false) }
        val stats by statsText

        Box(Modifier.fillMaxSize().background(Color.Black)) {
            AndroidView(
                modifier = Modifier.fillMaxSize().pointerInput(Unit) {
                    detectDragGestures { change, dragAmount ->
                        change.consume()
                        NativeBridge.nativeSendMouseRelative(dragAmount.x.toInt() * 2, dragAmount.y.toInt() * 2)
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
                                    decoder.start(holder.surface, lastCodec, lastWidth, lastHeight, lastFps)
                                }
                            }
                            override fun surfaceChanged(h: SurfaceHolder, f: Int, w: Int, ht: Int) {}
                            override fun surfaceDestroyed(holder: SurfaceHolder) {
                                decoder.stop()
                            }
                        })
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                            sv.setOnCapturedPointerListener { _, ev ->
                                when (ev.actionMasked) {
                                    MotionEvent.ACTION_MOVE -> {
                                        NativeBridge.nativeSendMouseRelative(ev.x.toInt(), ev.y.toInt())
                                        true
                                    }
                                    MotionEvent.ACTION_BUTTON_PRESS,
                                    MotionEvent.ACTION_BUTTON_RELEASE -> {
                                        val down = ev.actionMasked == MotionEvent.ACTION_BUTTON_PRESS
                                        val btn = when (ev.actionButton) {
                                            MotionEvent.BUTTON_PRIMARY -> MouseBtn.LEFT
                                            MotionEvent.BUTTON_SECONDARY -> MouseBtn.RIGHT
                                            MotionEvent.BUTTON_TERTIARY -> MouseBtn.MIDDLE
                                            else -> 0
                                        }
                                        if (btn != 0) {
                                            NativeBridge.nativeSendMouseButton(btn, down)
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

            // Верхня панель статистики і швидких дій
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
                            surfaceView?.requestPointerCapture()
                        }
                    }) {
                        Icon(Icons.Default.Mouse, null, tint = Color.White)
                    }
                    IconButton(onClick = {
                        GamepadAndKeyMapper.reset()
                        NativeBridge.nativeStopStream()
                        isStreaming.value = false
                        decoder.stop()
                        audio.stop()
                        activeTab.value = ScreenTab.CONNECT
                    }) {
                        Icon(Icons.Default.Close, null, tint = Color(0xFFF87171))
                    }
                }
            }

            if (showGamepad) {
                OnScreenGamepadOverlay(Modifier.align(Alignment.BottomCenter).fillMaxWidth().padding(12.dp))
            } else {
                Row(Modifier.align(Alignment.BottomEnd).padding(16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(onClick = {
                        NativeBridge.nativeSendMouseButton(MouseBtn.LEFT, true)
                        NativeBridge.nativeSendMouseButton(MouseBtn.LEFT, false)
                    }) { Text("LMB") }
                    Button(onClick = {
                        NativeBridge.nativeSendMouseButton(MouseBtn.RIGHT, true)
                        NativeBridge.nativeSendMouseButton(MouseBtn.RIGHT, false)
                    }) { Text("RMB") }
                }
            }
        }
    }

    @Composable
    private fun OnScreenGamepadOverlay(modifier: Modifier) {
        Column(modifier, verticalArrangement = Arrangement.spacedBy(10.dp)) {
            // Бампери, тригери та Start/Back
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
            // Подвійні аналогові стіки + D-Pad + ABXY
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
        val maxRadiusPx = 65f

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
        Box(
            modifier = Modifier
                .clip(RoundedCornerShape(10.dp))
                .background(Color(0x661E293B))
                .pointerInput(bit) {
                    awaitPointerEventScope {
                        while (true) {
                            val ev = awaitPointerEvent()
                            GamepadAndKeyMapper.setVirtualButton(bit, ev.changes.any { it.pressed })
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
        Box(
            modifier = Modifier
                .clip(RoundedCornerShape(10.dp))
                .background(Color(0x6638BDF8))
                .pointerInput(isLeft) {
                    awaitPointerEventScope {
                        while (true) {
                            val ev = awaitPointerEvent()
                            val down = ev.changes.any { it.pressed }
                            GamepadAndKeyMapper.setVirtualTrigger(isLeft, if (down) 1f else 0f)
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
        Box(
            modifier = Modifier
                .size(44.dp)
                .clip(CircleShape)
                .background(Color(0x661E293B))
                .pointerInput(bit) {
                    awaitPointerEventScope {
                        while (true) {
                            val ev = awaitPointerEvent()
                            val down = ev.changes.any { it.pressed }
                            GamepadAndKeyMapper.setVirtualButton(bit, down)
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
        var volume by remember { mutableFloatStateOf(50f) }
        val filePicker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            if (uri != null) uploadContentUri(uri)
        }

        Column(Modifier.fillMaxSize().padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("Пульт ПК", fontSize = 22.sp, fontWeight = FontWeight.Bold)
            Card(colors = CardDefaults.cardColors(containerColor = CardBg)) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text("Медіа та гучність", fontWeight = FontWeight.SemiBold)
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceEvenly) {
                        IconButton(onClick = { NativeBridge.nativeSendMediaCommand(2, 0) }) { Icon(Icons.Default.SkipPrevious, null) }
                        IconButton(onClick = { NativeBridge.nativeSendMediaCommand(0, 0) }) { Icon(Icons.Default.PlayArrow, null) }
                        IconButton(onClick = { NativeBridge.nativeSendMediaCommand(1, 0) }) { Icon(Icons.Default.SkipNext, null) }
                        IconButton(onClick = { NativeBridge.nativeSendMediaCommand(6, 0) }) { Icon(Icons.AutoMirrored.Filled.VolumeMute, null) }
                    }
                    Slider(
                        value = volume,
                        onValueChange = {
                            volume = it
                            NativeBridge.nativeSendMediaCommand(7, it.toInt())
                        },
                        valueRange = 0f..100f
                    )
                }
            }

            Button(
                onClick = {
                    val cm = ctx.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                    val text = cm.primaryClip?.getItemAt(0)?.coerceToText(ctx)?.toString().orEmpty()
                    if (text.isNotBlank()) {
                        NativeBridge.nativeSendClipboard(text)
                        statusMsg.value = "Буфер надіслано на ПК"
                    }
                },
                modifier = Modifier.fillMaxWidth()
            ) {
                Icon(Icons.Default.ContentPaste, null)
                Spacer(Modifier.width(8.dp))
                Text("Надіслати буфер обміну на ПК")
            }

            Button(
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
                        OutlinedButton(onClick = { NativeBridge.nativeSendPowerCommand(0) }, modifier = Modifier.weight(1f)) {
                            Text("Lock")
                        }
                        OutlinedButton(onClick = { NativeBridge.nativeSendPowerCommand(1) }, modifier = Modifier.weight(1f)) {
                            Text("Екран вимк.")
                        }
                        OutlinedButton(onClick = { NativeBridge.nativeSendPowerCommand(2) }, modifier = Modifier.weight(1f)) {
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

        Column(Modifier.fillMaxSize().padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("Налаштування та дозволи", fontSize = 22.sp, fontWeight = FontWeight.Bold)
            Card(colors = CardDefaults.cardColors(containerColor = CardBg)) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text("Апаратні декодери пристрою", fontWeight = FontWeight.SemiBold)
                    Text(decoders.uppercase(), color = AccentCyan, fontSize = 13.sp)
                    Text("Пріоритет ефективності: AV1 → HEVC → H.264", fontSize = 12.sp, color = Color(0xFF94A3B8))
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
                    startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
                },
                modifier = Modifier.fillMaxWidth()
            ) { Text("Пересилати сповіщення на Windows") }

            OutlinedButton(
                onClick = {
                    val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
                    if (!pm.isIgnoringBatteryOptimizations(packageName)) {
                        startActivity(
                            Intent(
                                Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                                Uri.parse("package:$packageName")
                            )
                        )
                    }
                },
                modifier = Modifier.fillMaxWidth()
            ) { Text("Вимкнути оптимізацію батареї для фону") }
        }
    }
}
