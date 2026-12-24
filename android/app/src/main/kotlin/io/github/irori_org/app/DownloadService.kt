package io.github.irori_org.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.webkit.CookieManager
import android.widget.Toast
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import java.util.concurrent.Executors

/**
 * Downloads the home's files, one after the other. A service, because Android stops the work of an
 * app that is out of sight, and a backup is large enough for the person to look elsewhere.
 */
class DownloadService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private val worker = Executors.newSingleThreadExecutor()
    private lateinit var notices: NotificationManager

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        notices = getSystemService(NotificationManager::class.java)
        notices.createNotificationChannel(
            NotificationChannel(
                CHANNEL,
                getString(R.string.downloads_channel),
                NotificationManager.IMPORTANCE_LOW,
            ),
        )
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val url = intent?.getStringExtra(URL).orEmpty()
        val name = intent?.getStringExtra(NAME).orEmpty()
        val mime = intent?.getStringExtra(MIME)
        // Android requires this for every start, whatever comes of it.
        startForeground(RUNNING, running(name), ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
        // Read here, so that the sign-in is not part of the intent.
        val home = Home.load(this)
        val from = home.placeOf(url)
        val pin = home.pin.takeIf { from == Place.INSIDE }
        val cookie = CookieManager.getInstance().getCookie(url)
        worker.execute {
            val saved = from != null && try {
                Downloads(applicationContext).fetch(url, name, mime, pin, cookie)
                true
            } catch (_: Exception) {
                false
            }
            main.post { finished(name, saved, startId) }
        }
        return START_NOT_STICKY
    }

    private fun finished(name: String, saved: Boolean, startId: Int) {
        val text = getString(if (saved) R.string.downloaded else R.string.download_failed_name, name)
        val icon =
            if (saved) android.R.drawable.stat_sys_download_done
            else android.R.drawable.stat_notify_error
        // Does nothing if the person did not allow notifications; the toast is for them.
        notices.notify(RUNNING + startId, notice(text, icon).setAutoCancel(true).build())
        Toast.makeText(applicationContext, text, Toast.LENGTH_LONG).show()
        // Stops only after the last one that was asked for.
        stopSelf(startId)
    }

    /** Android's limit for this kind of work, hours long. Not stopping then is a crash. */
    override fun onTimeout(startId: Int, fgsType: Int) = stopSelf()

    override fun onDestroy() {
        worker.shutdownNow()
        super.onDestroy()
    }

    private fun running(name: String): Notification =
        notice(getString(R.string.downloading, name), android.R.drawable.stat_sys_download)
            .setOngoing(true)
            .setProgress(0, 0, true)
            .build()

    private fun notice(text: String, icon: Int) = NotificationCompat.Builder(this, CHANNEL)
        .setSmallIcon(icon)
        .setContentTitle(text)
        .setContentIntent(
            PendingIntent.getActivity(
                this,
                0,
                packageManager.getLaunchIntentForPackage(packageName),
                PendingIntent.FLAG_IMMUTABLE,
            ),
        )

    companion object {
        private const val CHANNEL = "downloads"
        private const val RUNNING = 1
        private const val URL = "url"
        private const val NAME = "name"
        private const val MIME = "mime"

        fun start(context: Context, url: String, name: String, mime: String?) =
            ContextCompat.startForegroundService(
                context,
                Intent(context, DownloadService::class.java)
                    .putExtra(URL, url)
                    .putExtra(NAME, name)
                    .putExtra(MIME, mime),
            )
    }
}
