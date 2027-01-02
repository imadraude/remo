package dev.remo.media

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.util.Log

/**
 * Низьколатентне відтворення 48 кГц stereo PCM через AudioTrack із fallback без low-latency режиму.
 */
class AudioOutput(private val sampleRate: Int = 48_000) {
    private val lock = Any()
    @Volatile
    private var track: AudioTrack? = null

    private fun buildTrack(lowLatency: Boolean): AudioTrack {
        val channelMask = AudioFormat.CHANNEL_OUT_STEREO
        val encoding = AudioFormat.ENCODING_PCM_16BIT
        val minBuf = AudioTrack.getMinBufferSize(sampleRate, channelMask, encoding)
        val bufferSize = minBuf.coerceAtLeast(3840) // ~20 мс стерео 48 кГц
        val perfMode = if (lowLatency) {
            AudioTrack.PERFORMANCE_MODE_LOW_LATENCY
        } else {
            AudioTrack.PERFORMANCE_MODE_NONE
        }
        return AudioTrack.Builder()
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_GAME)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build()
            )
            .setAudioFormat(
                AudioFormat.Builder()
                    .setEncoding(encoding)
                    .setSampleRate(sampleRate)
                    .setChannelMask(channelMask)
                    .build()
            )
            .setBufferSizeInBytes(bufferSize)
            .setTransferMode(AudioTrack.MODE_STREAM)
            .setPerformanceMode(perfMode)
            .build()
    }

    fun start() {
        synchronized(lock) {
            stopLocked()
            val created = try {
                buildTrack(lowLatency = true).apply { play() }
            } catch (e: Throwable) {
                Log.w("RemoAudio", "Low-latency AudioTrack failed, falling back", e)
                try {
                    buildTrack(lowLatency = false).apply { play() }
                } catch (e2: Throwable) {
                    Log.e("RemoAudio", "AudioTrack init failed", e2)
                    null
                }
            }
            track = created
        }
    }

    fun writePcm(samples: ShortArray) {
        synchronized(lock) {
            val t = track ?: return
            try {
                t.write(samples, 0, samples.size, AudioTrack.WRITE_NON_BLOCKING)
            } catch (_: Throwable) {
            }
        }
    }

    fun stop() {
        synchronized(lock) {
            stopLocked()
        }
    }

    private fun stopLocked() {
        val t = track
        track = null
        try {
            t?.stop()
        } catch (_: Throwable) {
        }
        try {
            t?.release()
        } catch (_: Throwable) {
        }
    }
}
