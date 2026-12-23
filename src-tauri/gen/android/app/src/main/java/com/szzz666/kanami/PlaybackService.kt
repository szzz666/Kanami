package com.szzz666.kanami

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.IBinder

/**
 * 前台服务：让 Kanami 在锁屏或切到后台之后继续出声。
 *
 * 为什么必须有它：Android 在应用失去前台状态后会限流甚至冻结音频线程，
 * 一个「当无线音箱用」的应用如果锁屏就断，等于没法用。
 *
 * 注意 Android 14 起必须声明 foregroundServiceType，
 * 且通知权限（POST_NOTIFICATIONS）被拒绝时服务起不来——
 * 这两条都在 Manifest 里处理了。
 */
class PlaybackService : Service() {

    companion object {
        const val CHANNEL_ID = "kanami_playback"
        const val NOTIFICATION_ID = 1001
        const val ACTION_START = "com.szzz666.kanami.START_PLAYBACK"
        const val EXTRA_TITLE = "title"
        const val ACTION_STOP = "com.szzz666.kanami.STOP_PLAYBACK"

        /** 由 Rust 侧查询当前是否在跑，用来驱动 UI 状态。 */
        @Volatile
        var isRunning: Boolean = false
            private set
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
                return START_NOT_STICKY
            }
            else -> {
                val title = intent?.getStringExtra(EXTRA_TITLE) ?: "Kanami 正在接收音频"
                startForeground(NOTIFICATION_ID, buildNotification(title))
                isRunning = true
            }
        }
        // 被杀后自动重启：串流断掉用户会明显感知，宁可重连
        return START_STICKY
    }

    override fun onDestroy() {
        isRunning = false
        super.onDestroy()
    }

    private fun createChannel() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val manager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        if (manager.getNotificationChannel(CHANNEL_ID) != null) return

        val channel = NotificationChannel(
            CHANNEL_ID,
            "音频串流",
            NotificationManager.IMPORTANCE_LOW
        ).apply {
            description = "接收局域网音频时保持后台运行"
            setShowBadge(false)
            enableVibration(false)
            setSound(null, null)
        }
        manager.createNotificationChannel(channel)
    }

    private fun buildNotification(title: String): Notification {
        val openApp = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val stop = PendingIntent.getService(
            this,
            1,
            Intent(this, PlaybackService::class.java).apply { action = ACTION_STOP },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }

        return builder
            .setContentTitle(title)
            .setContentText("锁屏后仍会继续播放")
            .setSmallIcon(android.R.drawable.ic_media_play)
            .setContentIntent(openApp)
            .addAction(
                Notification.Action.Builder(
                    null,
                    "停止",
                    stop
                ).build()
            )
            .setOngoing(true)
            .build()
    }
}