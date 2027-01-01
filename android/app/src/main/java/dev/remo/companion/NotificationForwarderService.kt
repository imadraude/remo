package dev.remo.companion

import android.app.Notification
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification

/**
 * Пересилає сповіщення Android на Windows Toast через активне з'єднання Remo.
 */
class NotificationForwarderService : NotificationListenerService() {
    override fun onNotificationPosted(sbn: StatusBarNotification?) {
        val item = sbn ?: return
        if (item.packageName == packageName) return
        val extras = item.notification.extras ?: return
        val title = extras.getCharSequence(Notification.EXTRA_TITLE)?.toString().orEmpty()
        val text = extras.getCharSequence(Notification.EXTRA_TEXT)?.toString().orEmpty()
        if (title.isBlank() && text.isBlank()) return
        // Активна сесія (MainActivity / Core) може підписатися на callback нижче.
        onNotificationHook?.invoke(item.packageName, title, text)
    }

    companion object {
        @Volatile
        var onNotificationHook: ((pkg: String, title: String, text: String) -> Unit)? = null
    }
}
