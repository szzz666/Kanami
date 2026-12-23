package com.szzz666.kanami

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder

/**
 * 系统声音采集时的前台服务。
 *
 * 这个服务的存在**不是可选的**。Android 14 起，任何调用 MediaProjection
 * 的应用必须先启动一个 foregroundServiceType=mediaProjection 的前台服务，
 * 否则 getMediaProjection() 直接抛 SecurityException：
 *
 *   Media projections require a foreground service of type
 *   ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
 *
 * 系统这么设计是为了让「正在录屏/录音」这件事在通知栏上可见，
 * 避免应用在后台悄悄采集用户的声音。
 */
class CaptureService : Service() {

    companion object {
        const val CHANNEL_ID = "kanami_capture"
        const val NOTIFICATION_ID = 1002
        const val ACTION_START = "com.szzz666.kanami.START_CAPTURE"
        const val ACTION_STOP = "com.szzz666.kanami.STOP_CAPTURE"

        @Volatile
        var isRunning: Boolean = false
            private set

        /** 服务是否已经完成 startForeground。getMediaProjection 必须等它。 */
        @Volatile
        var ready: Boolean = false
            private set

        fun markReady() { ready = true }

        /** 等前台服务就绪，最多等 2 秒。 */
        fun awaitReady(timeoutMs: Long = 2000): Boolean {
            val end = System.currentTimeMillis() + timeoutMs
            while (System.currentTimeMillis() < end) {
                if (ready) return true
                try { Thread.sleep(20) } catch (_: InterruptedException) { return false }
            }
            return ready
        }

        fun start(context: Context) {
            val intent = Intent(context, CaptureService::class.java).apply {
                action = ACTION_START
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        fun stop(context: Context) {
            val intent = Intent(context, CaptureService::class.java).apply {
                action = ACTION_STOP
            }
            context.startService(intent)
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        createChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
                isRunning = false
                ready = false
                return START_NOT_STICKY
            }
            else -> {
                val noti = buildNotification()
                // API 34 起必须显式声明服务类型，否则 startForeground 会抛异常
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                    startForeground(
                        NOTIFICATION_ID,
                        noti,
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
                    )
                } else {
                    startForeground(NOTIFICATION_ID, noti)
                }
                isRunning = true
                markReady()
                android.util.Log.i("Kanami", "采集前台服务已启动")
            }
        }
        return START_STICKY
    }

    override fun onDestroy() {
        isRunning = false
        super.onDestroy()
    }

    private fun createChannel() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val mgr = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        if (mgr.getNotificationChannel(CHANNEL_ID) != null) return
        val ch = NotificationChannel(
            CHANNEL_ID,
            "系统声音采集",
            NotificationManager.IMPORTANCE_LOW
        ).apply {
            description = "发送系统声音时保持后台运行"
            setShowBadge(false)
            enableVibration(false)
            setSound(null, null)
        }
        mgr.createNotificationChannel(ch)
    }

    private fun buildNotification(): Notification {
        val openApp = android.app.PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            android.app.PendingIntent.FLAG_UPDATE_CURRENT or android.app.PendingIntent.FLAG_IMMUTABLE
        )
        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }
        return builder
            .setContentTitle("Kanami 正在发送系统声音")
            .setContentText("其它应用播放的声音会发送到局域网设备")
            .setSmallIcon(android.R.drawable.ic_btn_speak_now)
            .setContentIntent(openApp)
            .setOngoing(true)
            .build()
    }
}
