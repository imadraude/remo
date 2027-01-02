package dev.remo.companion

import android.app.Notification
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification

/**
 * Пересилає неконфіденційні сповіщення Android на Windows Toast через активне з'єднання Remo.
 */
class NotificationForwarderService : NotificationListenerService() {
    override fun onNotificationPosted(sbn: StatusBarNotification?) {
        if (!forwardingEnabled) return
        val item = sbn ?: return
        if (item.packageName == packageName) return
        val notif = item.notification ?: return
        // Не спамимо прогрес-барами/медіаплеєрами/зведеннями та не витікаємо приватні/2FA сповіщення.
        if ((notif.flags and Notification.FLAG_ONGOING_EVENT) != 0) return
        if ((notif.flags and Notification.FLAG_GROUP_SUMMARY) != 0) return
        if (notif.visibility == Notification.VISIBILITY_SECRET ||
            notif.visibility == Notification.VISIBILITY_PRIVATE
        ) {
            return
        }
        val extras = notif.extras ?: return
        val title = extras.getCharSequence(Notification.EXTRA_TITLE)?.toString().orEmpty()
        val bigText = extras.getCharSequence(Notification.EXTRA_BIG_TEXT)?.toString()
        val text = bigText ?: extras.getCharSequence(Notification.EXTRA_TEXT)?.toString().orEmpty()
        if (title.isBlank() && text.isBlank()) return
        onNotificationHook?.invoke(item.packageName, title, text)
    }

    companion object {
        @Volatile
        var forwardingEnabled: Boolean = false

        @Volatile
        var onNotificationHook: ((pkg: String, title: String, text: String) -> Unit)? = null
    }
}
