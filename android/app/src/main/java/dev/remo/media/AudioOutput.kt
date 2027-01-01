package dev.remo.media

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack

/**
 * Низьколатентне відтворення 48 кГц stereo PCM через AudioTrack PERFORMANCE_MODE_LOW_LATENCY.
 */
class AudioOutput(private val sampleRate: Int = 48_000) {
    private var track: AudioTrack? = null

    @Synchronized
    fun start() {
        stop()
        val channelMask = AudioFormat.CHANNEL_OUT_STEREO
        val encoding = AudioFormat.ENCODING_PCM_16BIT
        val minBuf = AudioTrack.getMinBufferSize(sampleRate, channelMask, encoding)
        val bufferSize = (minBuf).coerceAtLeast(3840) // ~20 мс стерео 48 кГц

        track = AudioTrack.Builder()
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
            .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            .build()
            .apply { play() }
    }

    fun writePcm(samples: ShortArray) {
        try {
            track?.write(samples, 0, samples.size, AudioTrack.WRITE_NON_BLOCKING)
        } catch (_: Throwable) {
        }
    }

    @Synchronized
    fun stop() {
        try {
            track?.stop()
        } catch (_: Throwable) {
        }
        try {
            track?.release()
        } catch (_: Throwable) {
        }
        track = null
    }
}
