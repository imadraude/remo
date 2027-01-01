package dev.remo.input

import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import dev.remo.core.GamepadBtn
import dev.remo.core.NativeBridge

/**
 * Конвертує події фізичних Bluetooth/USB геймпадів та апаратних клавіатур
 * у низькорівневі UDP-команди для Windows (ViGEmBus / SendInput scancodes).
 */
object GamepadAndKeyMapper {
    private var buttonsMask: Int = 0
    private var lt: Int = 0
    private var rt: Int = 0
    private var lx: Short = 0
    private var ly: Short = 0
    private var rx: Short = 0
    private var ry: Short = 0

    fun isGamepadEvent(source: Int): Boolean {
        return (source and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
            (source and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
    }

    fun handleKeyEvent(event: KeyEvent): Boolean {
        val down = event.action == KeyEvent.ACTION_DOWN
        if (event.action != KeyEvent.ACTION_DOWN && event.action != KeyEvent.ACTION_UP) return false

        if (isGamepadEvent(event.source)) {
            val bit = when (event.keyCode) {
                KeyEvent.KEYCODE_BUTTON_A -> GamepadBtn.A
                KeyEvent.KEYCODE_BUTTON_B -> GamepadBtn.B
                KeyEvent.KEYCODE_BUTTON_X -> GamepadBtn.X
                KeyEvent.KEYCODE_BUTTON_Y -> GamepadBtn.Y
                KeyEvent.KEYCODE_BUTTON_L1 -> GamepadBtn.LEFT_SHOULDER
                KeyEvent.KEYCODE_BUTTON_R1 -> GamepadBtn.RIGHT_SHOULDER
                KeyEvent.KEYCODE_BUTTON_THUMBL -> GamepadBtn.LEFT_THUMB
                KeyEvent.KEYCODE_BUTTON_THUMBR -> GamepadBtn.RIGHT_THUMB
                KeyEvent.KEYCODE_BUTTON_START -> GamepadBtn.START
                KeyEvent.KEYCODE_BUTTON_SELECT -> GamepadBtn.BACK
                KeyEvent.KEYCODE_DPAD_UP -> GamepadBtn.DPAD_UP
                KeyEvent.KEYCODE_DPAD_DOWN -> GamepadBtn.DPAD_DOWN
                KeyEvent.KEYCODE_DPAD_LEFT -> GamepadBtn.DPAD_LEFT
                KeyEvent.KEYCODE_DPAD_RIGHT -> GamepadBtn.DPAD_RIGHT
                else -> 0
            }
            if (bit != 0) {
                buttonsMask = if (down) buttonsMask or bit else buttonsMask and bit.inv()
                flushGamepad()
                return true
            }
        }

        val scan = androidKeyToSet1ScanCode(event.keyCode) ?: return false
        NativeBridge.nativeSendKey(scan.first, scan.second, down)
        return true
    }

    fun handleMotionEvent(event: MotionEvent): Boolean {
        if (!isGamepadEvent(event.source)) return false
        lx = axisToShort(event.getAxisValue(MotionEvent.AXIS_X))
        // Windows XInput Y-вісь інвертована відносно Android.
        ly = axisToShort(-event.getAxisValue(MotionEvent.AXIS_Y))
        rx = axisToShort(event.getAxisValue(MotionEvent.AXIS_Z))
        ry = axisToShort(-event.getAxisValue(MotionEvent.AXIS_RZ))
        lt = (event.getAxisValue(MotionEvent.AXIS_LTRIGGER).coerceIn(0f, 1f) * 255f).toInt()
        rt = (event.getAxisValue(MotionEvent.AXIS_RTRIGGER).coerceIn(0f, 1f) * 255f).toInt()

        val hatX = event.getAxisValue(MotionEvent.AXIS_HAT_X)
        val hatY = event.getAxisValue(MotionEvent.AXIS_HAT_Y)
        buttonsMask = buttonsMask and (GamepadBtn.DPAD_LEFT or GamepadBtn.DPAD_RIGHT or GamepadBtn.DPAD_UP or GamepadBtn.DPAD_DOWN).inv()
        if (hatX < -0.5f) buttonsMask = buttonsMask or GamepadBtn.DPAD_LEFT
        if (hatX > 0.5f) buttonsMask = buttonsMask or GamepadBtn.DPAD_RIGHT
        if (hatY < -0.5f) buttonsMask = buttonsMask or GamepadBtn.DPAD_UP
        if (hatY > 0.5f) buttonsMask = buttonsMask or GamepadBtn.DPAD_DOWN

        flushGamepad()
        return true
    }

    fun setVirtualButton(bit: Int, down: Boolean) {
        buttonsMask = if (down) buttonsMask or bit else buttonsMask and bit.inv()
        flushGamepad()
    }

    fun setVirtualLeftStick(x: Float, y: Float) {
        lx = axisToShort(x)
        ly = axisToShort(-y)
        flushGamepad()
    }

    fun setVirtualRightStick(x: Float, y: Float) {
        rx = axisToShort(x)
        ry = axisToShort(-y)
        flushGamepad()
    }

    fun setVirtualTrigger(isLeft: Boolean, value01: Float) {
        val v = (value01.coerceIn(0f, 1f) * 255f).toInt()
        if (isLeft) lt = v else rt = v
        flushGamepad()
    }

    fun reset() {
        buttonsMask = 0; lt = 0; rt = 0; lx = 0; ly = 0; rx = 0; ry = 0
        flushGamepad()
    }

    private fun flushGamepad() {
        NativeBridge.nativeSendGamepad(0, buttonsMask, lt, rt, lx, ly, rx, ry)
    }

    private fun axisToShort(value: Float): Short {
        val dead = if (kotlin.math.abs(value) < 0.08f) 0f else value.coerceIn(-1f, 1f)
        return (dead * 32767f).toInt().toShort()
    }

    /** Базова таблиця Android KeyCode → PS/2 Set 1 (scancode, extended) для ігор. */
    private fun androidKeyToSet1ScanCode(keyCode: Int): Pair<Int, Boolean>? = when (keyCode) {
        KeyEvent.KEYCODE_ESCAPE -> 0x01 to false
        KeyEvent.KEYCODE_1 -> 0x02 to false
        KeyEvent.KEYCODE_2 -> 0x03 to false
        KeyEvent.KEYCODE_3 -> 0x04 to false
        KeyEvent.KEYCODE_4 -> 0x05 to false
        KeyEvent.KEYCODE_5 -> 0x06 to false
        KeyEvent.KEYCODE_6 -> 0x07 to false
        KeyEvent.KEYCODE_7 -> 0x08 to false
        KeyEvent.KEYCODE_8 -> 0x09 to false
        KeyEvent.KEYCODE_9 -> 0x0A to false
        KeyEvent.KEYCODE_0 -> 0x0B to false
        KeyEvent.KEYCODE_TAB -> 0x0F to false
        KeyEvent.KEYCODE_Q -> 0x10 to false
        KeyEvent.KEYCODE_W -> 0x11 to false
        KeyEvent.KEYCODE_E -> 0x12 to false
        KeyEvent.KEYCODE_R -> 0x13 to false
        KeyEvent.KEYCODE_T -> 0x14 to false
        KeyEvent.KEYCODE_Y -> 0x15 to false
        KeyEvent.KEYCODE_U -> 0x16 to false
        KeyEvent.KEYCODE_I -> 0x17 to false
        KeyEvent.KEYCODE_O -> 0x18 to false
        KeyEvent.KEYCODE_P -> 0x19 to false
        KeyEvent.KEYCODE_ENTER -> 0x1C to false
        KeyEvent.KEYCODE_CTRL_LEFT -> 0x1D to false
        KeyEvent.KEYCODE_A -> 0x1E to false
        KeyEvent.KEYCODE_S -> 0x1F to false
        KeyEvent.KEYCODE_D -> 0x20 to false
        KeyEvent.KEYCODE_F -> 0x21 to false
        KeyEvent.KEYCODE_G -> 0x22 to false
        KeyEvent.KEYCODE_H -> 0x23 to false
        KeyEvent.KEYCODE_J -> 0x24 to false
        KeyEvent.KEYCODE_K -> 0x25 to false
        KeyEvent.KEYCODE_L -> 0x26 to false
        KeyEvent.KEYCODE_SHIFT_LEFT -> 0x2A to false
        KeyEvent.KEYCODE_Z -> 0x2C to false
        KeyEvent.KEYCODE_X -> 0x2D to false
        KeyEvent.KEYCODE_C -> 0x2E to false
        KeyEvent.KEYCODE_V -> 0x2F to false
        KeyEvent.KEYCODE_B -> 0x30 to false
        KeyEvent.KEYCODE_N -> 0x31 to false
        KeyEvent.KEYCODE_M -> 0x32 to false
        KeyEvent.KEYCODE_ALT_LEFT -> 0x38 to false
        KeyEvent.KEYCODE_SPACE -> 0x39 to false
        KeyEvent.KEYCODE_DEL -> 0x0E to false
        KeyEvent.KEYCODE_DPAD_UP -> 0x48 to true
        KeyEvent.KEYCODE_DPAD_DOWN -> 0x50 to true
        KeyEvent.KEYCODE_DPAD_LEFT -> 0x4B to true
        KeyEvent.KEYCODE_DPAD_RIGHT -> 0x4D to true
        else -> null
    }
}
