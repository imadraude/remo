package dev.remo.companion

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Intent
import android.os.IBinder

/**
 * Foreground Service, що утримує з'єднання Remo активним для аудіо/сповіщень/передачі файлів у фоні.
 */
class RemoService : Service() {
    companion object {
        private const val CHANNEL_ID = "remo_connection"
        private const val NOTIFICATION_ID = 101
    }

    override fun onCreate() {
        super.onCreate()
        val mgr = getSystemService(NotificationManager::class.java)
        val channel = NotificationChannel(
            CHANNEL_ID,
            "Remo активне з'єднання",
            NotificationManager.IMPORTANCE_LOW
        )
        mgr.createNotificationChannel(channel)
        val notif = Notification.Builder(this, CHANNEL_ID)
            .setContentTitle("Remo")
            .setContentText("Підключено до ПК у локальній мережі")
            .setSmallIcon(android.R.drawable.stat_sys_data_bluetooth)
            .setOngoing(true)
            .build()
        startForeground(NOTIFICATION_ID, notif)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int = START_STICKY

    override fun onBind(intent: Intent?): IBinder? = null
}
