package dev.remo.core

interface NativeCallback {
    fun onConnected(hostName: String, codecsCsv: String, paired: Boolean)
    fun onPairingPin(sasPin: String)
    fun onPaired(success: Boolean, reason: String)
    fun onStreamReady(codec: String, width: Int, height: Int, fps: Int)
    fun onVideoFrame(data: ByteArray, keyframe: Boolean)
    fun onAudioPcm(samples: ShortArray)
    fun onRumble(slot: Int, largeMotor: Int, smallMotor: Int)
    fun onStats(rttMs: Int, fecRecovered: Int, dropped: Int)
    fun onClipboard(text: String)
    fun onFileDone(transferId: String, ok: Boolean, message: String)
    fun onError(message: String)
    fun onDisconnected(reason: String)
}

object NativeBridge {
    init {
        System.loadLibrary("remo_client_core")
    }

    external fun nativeInit(dataDir: String, deviceName: String): String
    external fun nativeConnect(
        hostIp: String,
        ctlPort: Int,
        decodersCsv: String,
        callback: NativeCallback
    )
    external fun nativeConfirmPairing(accepted: Boolean)
    external fun nativeForceIdr()
    external fun nativeForgetCurrentHost()
    external fun nativeStartStream(
        displayIndex: Int,
        width: Int,
        height: Int,
        fps: Int,
        bitrateKbps: Int,
        codecToken: String,
        audioEnabled: Boolean,
        fecPercent: Int
    )
    external fun nativeStopStream()
    external fun nativeDisconnect()

    external fun nativeSendMouseRelative(dx: Int, dy: Int)
    external fun nativeSendMouseAbsolute(xNorm: Int, yNorm: Int)
    external fun nativeSendMouseButton(button: Int, down: Boolean)
    external fun nativeSendMouseWheel(dx: Int, dy: Int)
    external fun nativeSendKey(scanCode: Int, extended: Boolean, down: Boolean)
    external fun nativeSendGamepad(
        slot: Int,
        buttons: Int,
        lt: Int,
        rt: Int,
        lx: Short,
        ly: Short,
        rx: Short,
        ry: Short
    )

    external fun nativeSendClipboard(text: String)
    external fun nativeSendMediaCommand(cmdId: Int, volumePct: Int)
    external fun nativeSendPowerCommand(cmdId: Int)
    external fun nativeSendNotification(appName: String, title: String, body: String)
    external fun nativeSendFile(filePath: String, transferId: String, mimeType: String): Boolean
}

object MouseBtn {
    const val LEFT = 1 shl 0
    const val RIGHT = 1 shl 1
    const val MIDDLE = 1 shl 2
    const val X1 = 1 shl 3
    const val X2 = 1 shl 4
}

object GamepadBtn {
    const val DPAD_UP = 0x0001
    const val DPAD_DOWN = 0x0002
    const val DPAD_LEFT = 0x0004
    const val DPAD_RIGHT = 0x0008
    const val START = 0x0010
    const val BACK = 0x0020
    const val LEFT_THUMB = 0x0040
    const val RIGHT_THUMB = 0x0080
    const val LEFT_SHOULDER = 0x0100
    const val RIGHT_SHOULDER = 0x0200
    const val GUIDE = 0x0400
    const val A = 0x1000
    const val B = 0x2000
    const val X = 0x4000
    const val Y = 0x8000
}
