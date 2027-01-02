package dev.remo.input

import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import dev.remo.core.GamepadBtn
import dev.remo.core.MouseBtn
import dev.remo.core.NativeBridge

private data class PadState(
    var buttonsMask: Int = 0,
    var hatDpadMask: Int = 0,
    var analogLt: Int = 0,
    var analogRt: Int = 0,
    var digitalLt: Boolean = false,
    var digitalRt: Boolean = false,
    var lt: Int = 0,
    var rt: Int = 0,
    var lx: Short = 0,
    var ly: Short = 0,
    var rx: Short = 0,
    var ry: Short = 0
) {
    fun recomputeTriggers() {
        lt = maxOf(analogLt, if (digitalLt) 255 else 0)
        rt = maxOf(analogRt, if (digitalRt) 255 else 0)
    }
}

/**
 * Конвертує події фізичних Bluetooth/USB геймпадів, екранного оверлею та клавіатур
 * у низькорівневі UDP-команди для Windows (ViGEmBus / SendInput scancodes).
 */
object GamepadAndKeyMapper {
    private val virtualPad = PadState()
    private var virtualPadActive = false
    private val physicalPads = linkedMapOf<Int, PadState>()
    private val deviceSlots = linkedMapOf<Int, Int>()
    private val pressedKeys = linkedSetOf<Pair<Int, Boolean>>()
    private var pressedMouseMask: Int = 0

    fun isGamepadEvent(source: Int): Boolean {
        return (source and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
            (source and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
    }

    private fun slotForDevice(deviceId: Int): Int {
        return deviceSlots.getOrPut(deviceId) {
            val used = deviceSlots.values.toSet()
            // Слот 0 резервуємо для екранного геймпада, фізичні отримують 1..3 (або 0 якщо порожньо).
            (1..3).firstOrNull { it !in used } ?: 0
        }
    }

    fun sendMouseButton(button: Int, down: Boolean) {
        pressedMouseMask = if (down) pressedMouseMask or button else pressedMouseMask and button.inv()
        NativeBridge.nativeSendMouseButton(button, down)
    }

    fun handleKeyEvent(event: KeyEvent): Boolean {
        val down = event.action == KeyEvent.ACTION_DOWN
        if (event.action != KeyEvent.ACTION_DOWN && event.action != KeyEvent.ACTION_UP) return false

        if (isGamepadEvent(event.source)) {
            val pad = physicalPads.getOrPut(event.deviceId) { PadState() }
            val slot = slotForDevice(event.deviceId)
            if (event.keyCode == KeyEvent.KEYCODE_BUTTON_L2) {
                if (down && event.repeatCount > 0) return true
                pad.digitalLt = down
                pad.recomputeTriggers()
                flushGamepad(slot, pad)
                return true
            }
            if (event.keyCode == KeyEvent.KEYCODE_BUTTON_R2) {
                if (down && event.repeatCount > 0) return true
                pad.digitalRt = down
                pad.recomputeTriggers()
                flushGamepad(slot, pad)
                return true
            }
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
                KeyEvent.KEYCODE_BUTTON_MODE -> GamepadBtn.GUIDE
                KeyEvent.KEYCODE_DPAD_UP -> GamepadBtn.DPAD_UP
                KeyEvent.KEYCODE_DPAD_DOWN -> GamepadBtn.DPAD_DOWN
                KeyEvent.KEYCODE_DPAD_LEFT -> GamepadBtn.DPAD_LEFT
                KeyEvent.KEYCODE_DPAD_RIGHT -> GamepadBtn.DPAD_RIGHT
                else -> 0
            }
            if (bit != 0) {
                if (down && event.repeatCount > 0) return true
                pad.buttonsMask = if (down) pad.buttonsMask or bit else pad.buttonsMask and bit.inv()
                flushGamepad(slot, pad)
                return true
            }
        }

        if (down && event.repeatCount > 0) return true
        val scan = androidKeyToSet1ScanCode(event.keyCode) ?: return false
        if (down) {
            pressedKeys.add(scan)
        } else {
            pressedKeys.remove(scan)
        }
        NativeBridge.nativeSendKey(scan.first, scan.second, down)
        return true
    }

    fun handleMotionEvent(event: MotionEvent): Boolean {
        if (!isGamepadEvent(event.source)) return false
        val device = event.device
        val pad = physicalPads.getOrPut(event.deviceId) { PadState() }
        val slot = slotForDevice(event.deviceId)

        val rawLx = event.getAxisValue(MotionEvent.AXIS_X)
        val rawLy = event.getAxisValue(MotionEvent.AXIS_Y)
        val (lx, ly) = applyRadialDeadzone(rawLx, -rawLy)
        pad.lx = lx
        pad.ly = ly

        val hasZ = device?.getMotionRange(MotionEvent.AXIS_Z, event.source) != null
        val hasRz = device?.getMotionRange(MotionEvent.AXIS_RZ, event.source) != null
        val rxAxis = if (hasZ && hasRz) MotionEvent.AXIS_Z else MotionEvent.AXIS_RX
        val ryAxis = if (hasZ && hasRz) MotionEvent.AXIS_RZ else MotionEvent.AXIS_RY
        val (rx, ry) = applyRadialDeadzone(
            event.getAxisValue(rxAxis),
            -event.getAxisValue(ryAxis)
        )
        pad.rx = rx
        pad.ry = ry

        val rawLt = maxOf(
            event.getAxisValue(MotionEvent.AXIS_LTRIGGER),
            event.getAxisValue(MotionEvent.AXIS_BRAKE)
        )
        val rawRt = maxOf(
            event.getAxisValue(MotionEvent.AXIS_RTRIGGER),
            event.getAxisValue(MotionEvent.AXIS_GAS)
        )
        pad.analogLt = (rawLt.coerceIn(0f, 1f) * 255f).toInt()
        pad.analogRt = (rawRt.coerceIn(0f, 1f) * 255f).toInt()
        pad.recomputeTriggers()

        val hatX = event.getAxisValue(MotionEvent.AXIS_HAT_X)
        val hatY = event.getAxisValue(MotionEvent.AXIS_HAT_Y)
        var newHat = 0
        if (hatX < -0.5f) newHat = newHat or GamepadBtn.DPAD_LEFT
        if (hatX > 0.5f) newHat = newHat or GamepadBtn.DPAD_RIGHT
        if (hatY < -0.5f) newHat = newHat or GamepadBtn.DPAD_UP
        if (hatY > 0.5f) newHat = newHat or GamepadBtn.DPAD_DOWN
        pad.hatDpadMask = newHat

        flushGamepad(slot, pad)
        return true
    }

    fun setVirtualButton(bit: Int, down: Boolean) {
        val next = if (down) virtualPad.buttonsMask or bit else virtualPad.buttonsMask and bit.inv()
        if (next == virtualPad.buttonsMask) return
        virtualPad.buttonsMask = next
        virtualPadActive = true
        flushGamepad(0, virtualPad)
    }

    fun setVirtualLeftStick(x: Float, y: Float) {
        val (lx, ly) = applyRadialDeadzone(x, -y)
        if (lx == virtualPad.lx && ly == virtualPad.ly) return
        virtualPad.lx = lx
        virtualPad.ly = ly
        virtualPadActive = true
        flushGamepad(0, virtualPad)
    }

    fun setVirtualRightStick(x: Float, y: Float) {
        val (rx, ry) = applyRadialDeadzone(x, -y)
        if (rx == virtualPad.rx && ry == virtualPad.ry) return
        virtualPad.rx = rx
        virtualPad.ry = ry
        virtualPadActive = true
        flushGamepad(0, virtualPad)
    }

    fun setVirtualTrigger(isLeft: Boolean, value01: Float) {
        val v = (value01.coerceIn(0f, 1f) * 255f).toInt()
        if (isLeft) {
            if (v == virtualPad.analogLt) return
            virtualPad.analogLt = v
        } else {
            if (v == virtualPad.analogRt) return
            virtualPad.analogRt = v
        }
        virtualPad.recomputeTriggers()
        virtualPadActive = true
        flushGamepad(0, virtualPad)
    }

    /** Гарантовано відпускає всі затиснуті клавіші, кнопки миші та лише активні геймпади. */
    fun reset() {
        for (scan in pressedKeys.toList()) {
            NativeBridge.nativeSendKey(scan.first, scan.second, false)
        }
        pressedKeys.clear()

        for (btn in listOf(MouseBtn.LEFT, MouseBtn.RIGHT, MouseBtn.MIDDLE, MouseBtn.X1, MouseBtn.X2)) {
            if ((pressedMouseMask and btn) != 0) {
                NativeBridge.nativeSendMouseButton(btn, false)
            }
        }
        pressedMouseMask = 0

        if (virtualPadActive) {
            virtualPad.buttonsMask = 0
            virtualPad.hatDpadMask = 0
            virtualPad.analogLt = 0; virtualPad.analogRt = 0
            virtualPad.digitalLt = false; virtualPad.digitalRt = false
            virtualPad.lt = 0; virtualPad.rt = 0
            virtualPad.lx = 0; virtualPad.ly = 0
            virtualPad.rx = 0; virtualPad.ry = 0
            flushGamepad(0, virtualPad)
            virtualPadActive = false
        }

        for ((devId, pad) in physicalPads) {
            val slot = deviceSlots[devId] ?: 0
            pad.buttonsMask = 0
            pad.hatDpadMask = 0
            pad.analogLt = 0; pad.analogRt = 0
            pad.digitalLt = false; pad.digitalRt = false
            pad.lt = 0; pad.rt = 0
            pad.lx = 0; pad.ly = 0
            pad.rx = 0; pad.ry = 0
            flushGamepad(slot, pad)
        }
        physicalPads.clear()
        deviceSlots.clear()
    }

    private fun flushGamepad(slot: Int, pad: PadState) {
        NativeBridge.nativeSendGamepad(
            slot,
            pad.buttonsMask or pad.hatDpadMask,
            pad.lt,
            pad.rt,
            pad.lx,
            pad.ly,
            pad.rx,
            pad.ry
        )
    }

    private fun applyRadialDeadzone(rawX: Float, rawY: Float): Pair<Short, Short> {
        val dz = 0.08f
        val x = rawX.coerceIn(-1f, 1f)
        val y = rawY.coerceIn(-1f, 1f)
        val mag = kotlin.math.hypot(x, y)
        if (mag < dz) return 0.toShort() to 0.toShort()
        val scaled = ((mag - dz) / (1f - dz)).coerceIn(0f, 1f) / mag
        val sx = (x * scaled * 32767f).toInt().coerceIn(-32767, 32767).toShort()
        val sy = (y * scaled * 32767f).toInt().coerceIn(-32767, 32767).toShort()
        return sx to sy
    }

    /** Таблиця Android KeyCode → PS/2 Set 1 (scancode, extended) для ігор і десктопа. */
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
        KeyEvent.KEYCODE_MINUS -> 0x0C to false
        KeyEvent.KEYCODE_EQUALS -> 0x0D to false
        KeyEvent.KEYCODE_DEL -> 0x0E to false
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
        KeyEvent.KEYCODE_LEFT_BRACKET -> 0x1A to false
        KeyEvent.KEYCODE_RIGHT_BRACKET -> 0x1B to false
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
        KeyEvent.KEYCODE_SEMICOLON -> 0x27 to false
        KeyEvent.KEYCODE_APOSTROPHE -> 0x28 to false
        KeyEvent.KEYCODE_GRAVE -> 0x29 to false
        KeyEvent.KEYCODE_SHIFT_LEFT -> 0x2A to false
        KeyEvent.KEYCODE_BACKSLASH -> 0x2B to false
        KeyEvent.KEYCODE_Z -> 0x2C to false
        KeyEvent.KEYCODE_X -> 0x2D to false
        KeyEvent.KEYCODE_C -> 0x2E to false
        KeyEvent.KEYCODE_V -> 0x2F to false
        KeyEvent.KEYCODE_B -> 0x30 to false
        KeyEvent.KEYCODE_N -> 0x31 to false
        KeyEvent.KEYCODE_M -> 0x32 to false
        KeyEvent.KEYCODE_COMMA -> 0x33 to false
        KeyEvent.KEYCODE_PERIOD -> 0x34 to false
        KeyEvent.KEYCODE_SLASH -> 0x35 to false
        KeyEvent.KEYCODE_SHIFT_RIGHT -> 0x36 to false
        KeyEvent.KEYCODE_ALT_LEFT -> 0x38 to false
        KeyEvent.KEYCODE_SPACE -> 0x39 to false
        KeyEvent.KEYCODE_CAPS_LOCK -> 0x3A to false
        KeyEvent.KEYCODE_F1 -> 0x3B to false
        KeyEvent.KEYCODE_F2 -> 0x3C to false
        KeyEvent.KEYCODE_F3 -> 0x3D to false
        KeyEvent.KEYCODE_F4 -> 0x3E to false
        KeyEvent.KEYCODE_F5 -> 0x3F to false
        KeyEvent.KEYCODE_F6 -> 0x40 to false
        KeyEvent.KEYCODE_F7 -> 0x41 to false
        KeyEvent.KEYCODE_F8 -> 0x42 to false
        KeyEvent.KEYCODE_F9 -> 0x43 to false
        KeyEvent.KEYCODE_F10 -> 0x44 to false
        KeyEvent.KEYCODE_F11 -> 0x57 to false
        KeyEvent.KEYCODE_F12 -> 0x58 to false
        KeyEvent.KEYCODE_CTRL_RIGHT -> 0x1D to true
        KeyEvent.KEYCODE_ALT_RIGHT -> 0x38 to true
        KeyEvent.KEYCODE_MOVE_HOME -> 0x47 to true
        KeyEvent.KEYCODE_DPAD_UP -> 0x48 to true
        KeyEvent.KEYCODE_PAGE_UP -> 0x49 to true
        KeyEvent.KEYCODE_DPAD_LEFT -> 0x4B to true
        KeyEvent.KEYCODE_DPAD_RIGHT -> 0x4D to true
        KeyEvent.KEYCODE_MOVE_END -> 0x4F to true
        KeyEvent.KEYCODE_DPAD_DOWN -> 0x50 to true
        KeyEvent.KEYCODE_PAGE_DOWN -> 0x51 to true
        KeyEvent.KEYCODE_INSERT -> 0x52 to true
        KeyEvent.KEYCODE_FORWARD_DEL -> 0x53 to true
        else -> null
    }
}
