package com.szzz666.kanami

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import androidx.annotation.RequiresApi
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Android 系统声音采集。
 *
 * 用 AudioPlaybackCapture（API 29+）抓其它应用正在播放的声音。
 * 这是 Android 官方给「录屏/直播」场景的能力，也是本项目
 * 「把声音发到别的设备」这个需求在安卓上唯一的正路。
 *
 * # 三个必须满足的前提（缺一个就完全不工作）
 *
 * 1. **MediaProjection 授权**。每次进程启动都要重新申请，
 *    系统设计如此，无法记住。
 * 2. **mediaProjection 类型的前台服务**。Android 14 起强制，
 *    否则 getMediaProjection() 抛 SecurityException。
 * 3. **不能阻塞主线程**。onActivityResult 在主线程，
 *    服务的 onStartCommand 也排在主线程队列。在主线程 sleep 等它，
 *    两者互相等死——实测差 29ms 就超时，看起来像「服务起不来」。
 */
object SystemAudioCapture {

    private const val TAG = "KanamiSysAudio"
    private const val REQ_MEDIA_PROJECTION = 4002

    private var record: AudioRecord? = null
    private var thread: Thread? = null
    private val running = AtomicBoolean(false)
    private var projection: MediaProjection? = null

    /** 发起授权。必须由 Activity 调用（需要 result 回调）。 */
    fun requestPermission(activity: Activity): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return false
        return try {
            val mgr = activity.getSystemService(Context.MEDIA_PROJECTION_SERVICE)
                as? MediaProjectionManager ?: return false
            activity.startActivityForResult(
                mgr.createScreenCaptureIntent(),
                REQ_MEDIA_PROJECTION
            )
            true
        } catch (e: Exception) {
            android.util.Log.w(TAG, "申请系统声音授权失败", e)
            false
        }
    }

    fun permissionRequestCode(): Int = REQ_MEDIA_PROJECTION

    /**
     * 拿到授权结果后启动采集。
     *
     * 注意：这个函数**立刻返回**，真正的启动在后台线程完成。
     * 想确认是否真的开始采集，用 isRunning() 或看日志。
     */
    @RequiresApi(Build.VERSION_CODES.Q)
    fun startWithResult(context: Context, resultCode: Int, data: Intent?): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return false
        if (resultCode != Activity.RESULT_OK || data == null) {
            android.util.Log.i(TAG, "用户没有授权系统声音采集")
            return false
        }

        stop()
        SystemAudioBridge.ensureLoaded()

        val appContext = context.applicationContext
        val mgr = appContext.getSystemService(Context.MEDIA_PROJECTION_SERVICE)
            as? MediaProjectionManager ?: return false

        // 主线程只负责发起前台服务，等待放到后台线程
        CaptureService.start(appContext)

        Thread({
            if (!CaptureService.awaitReady(6000)) {
                android.util.Log.w(TAG, "采集前台服务未就绪，放弃启动")
                return@Thread
            }
            var proj: MediaProjection? = null
            // 服务就绪后再重试几次：系统状态传播有延迟
            val deadline = System.currentTimeMillis() + 3000
            while (proj == null && System.currentTimeMillis() < deadline) {
                proj = try {
                    mgr.getMediaProjection(resultCode, data)
                } catch (e: SecurityException) {
                    null
                }
                if (proj == null) {
                    try { Thread.sleep(50) } catch (_: InterruptedException) { return@Thread }
                }
            }
            if (proj == null) {
                android.util.Log.w(TAG, "获取 MediaProjection 失败")
                return@Thread
            }
            startAudioRecord(proj)
        }, "kanami-sysaudio-start").start()

        return true
    }

    /** 用拿到的 MediaProjection 建 AudioRecord 并开始读。 */
    @RequiresApi(Build.VERSION_CODES.Q)
    private fun startAudioRecord(proj: MediaProjection) {
        try {
            projection = proj

            // 采集参数：48kHz 立体声 16bit。
            //
            // AudioPlaybackCapture 的混音输出本身就是 48k，
            // 直接要 48k 少一次重采样，也避免音高偏移。
            val cfg = AudioPlaybackCaptureConfiguration.Builder(proj)
                .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                .addMatchingUsage(AudioAttributes.USAGE_GAME)
                .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                .build()

            val format = AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(48000)
                .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
                .build()

            val minBuf = AudioRecord.getMinBufferSize(
                48000,
                AudioFormat.CHANNEL_IN_STEREO,
                AudioFormat.ENCODING_PCM_16BIT
            )
            val bufSize = maxOf(minBuf * 2, 48000 / 5 * 4)

            val rec = AudioRecord.Builder()
                .setAudioFormat(format)
                .setBufferSizeInBytes(bufSize)
                .setAudioPlaybackCaptureConfig(cfg)
                .build()

            if (rec.state != AudioRecord.STATE_INITIALIZED) {
                android.util.Log.w(TAG, "AudioRecord 初始化失败")
                rec.release()
                return
            }

            record = rec
            running.set(true)
            rec.startRecording()

            thread = Thread({
                val shortBuf = ShortArray(2048)
                val floatBuf = FloatArray(shortBuf.size)
                var blocks = 0
                var maxPeak = 0.0f
                while (running.get()) {
                    val n = rec.read(shortBuf, 0, shortBuf.size)
                    if (n > 0) {
                        var peak = 0.0f
                        for (i in 0 until n) {
                            val v = shortBuf[i] / 32768.0f
                            floatBuf[i] = v
                            val a = if (v < 0) -v else v
                            if (a > peak) peak = a
                        }
                        // 每 100 块（约 4 秒）打一次电平。
                        // 这是判断「采集真的在工作」的唯一可靠依据：
                        // 光有 AudioRecord 对象、状态是 RECORDING，
                        // 不代表有声音进来——可能授权范围没覆盖到音源。
                        blocks++
                        maxPeak = if (peak > maxPeak) peak else maxPeak
                        if (blocks % 100 == 0) {
                            android.util.Log.i(TAG, "采集电平峰值 " + maxPeak + "（最近 100 块）")
                            maxPeak = 0.0f
                        }
                        deliver(floatBuf.copyOf(n))
                    } else if (n < 0) {
                        android.util.Log.w(TAG, "AudioRecord.read 返回 " + n + "，停止采集")
                        break
                    }
                }
                android.util.Log.i(TAG, "系统声音采集线程退出")
            }, "kanami-sysaudio").apply { start() }

            android.util.Log.i(TAG, "系统声音采集已启动（48kHz 立体声）")
        } catch (e: Exception) {
            android.util.Log.w(TAG, "启动系统声音采集失败", e)
            stop(null)
        }
    }

    /** 送样本给 Rust 侧。双声道交错 float，48kHz。 */
    private fun deliver(samples: FloatArray) {
        if (!SystemAudioBridge.loaded) return
        try {
            SystemAudioBridge.nativeOnSystemAudio(samples)
        } catch (e: Throwable) {
            android.util.Log.w(TAG, "送样本给 Rust 失败", e)
        }
    }

    /** 停止采集并释放资源。 */
    fun stop(context: Context? = null) {
        running.set(false)
        try {
            record?.let {
                try { it.stop() } catch (_: Exception) {}
                it.release()
            }
        } catch (e: Exception) {
            android.util.Log.w(TAG, "释放 AudioRecord 失败", e)
        }
        record = null
        thread?.join(500)
        thread = null
        try {
            projection?.stop()
        } catch (_: Exception) {}
        projection = null
        context?.let { CaptureService.stop(it) }
    }

    fun isRunning(): Boolean = running.get()

    fun isSupported(context: Context): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return false
        return context.getSystemService(Context.MEDIA_PROJECTION_SERVICE) != null
    }
}
