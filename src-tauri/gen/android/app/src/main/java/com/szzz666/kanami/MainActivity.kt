package com.szzz666.kanami

import android.content.Context
import android.content.Intent
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import androidx.activity.enableEdgeToEdge

class MainActivity : TauriActivity() {
  private var multicastLock: WifiManager.MulticastLock? = null

  private var permissionAsked = false

  private var notificationAsked = false

  /**
   * 系统声音采集授权结果的中转。
   *
   * Rust 侧发起采集时没法自己弹 MediaProjection 的授权框——
   * 那个框必须由 Activity 用 startActivityForResult 拉起。
   * 所以流程是：Rust 调 requestSystemAudio() → Activity 弹框
   * → 用户点允许 → onActivityResult 把结果交给 SystemAudioCapture。
   *
   * 采集回调也要在这里转交给 Rust：Kotlin 侧拿到 PCM 后
   * 通过 nativeOnSystemAudio 送回去。
   */
  companion object {
    /** 局域网权限的请求码。 */
    private const val REQ_LOCAL_NETWORK = 4001

    /** 麦克风权限的请求码。 */
    private const val REQ_RECORD_AUDIO = 4002

    /** 通知权限的请求码（Android 13+ 前台服务通知需要）。 */
    private const val REQ_NOTIFICATIONS = 4003

    /** 当前存活的 Activity，供 Rust 侧发起需要 UI 的操作。 */
    @Volatile
    private var current: MainActivity? = null

    /** 是否有待处理的授权请求（Rust 发起，Activity 执行）。 */
    @Volatile
    private var pendingSystemAudioRequest = false

    /**
     * 由 Rust 调用：请求系统声音采集授权。
     *
     * 真正的弹框在 Activity 里做，这里只是设置一个标志，
     * Activity 在 onResume 时看到标志就拉起来。
     */
    @JvmStatic
    fun requestSystemAudioCapture() {
      pendingSystemAudioRequest = true
      // 立刻在当前前台 Activity 上弹框。
      //
      // 只设标志等 onResume 是不行的：用户点「开始发送」时
      // 应用本来就在前台，不会再走 onResume，授权框永远不出现。
      current?.runOnUiThread {
        current?.let { it.maybeStartSystemAudioCapture() }
      }
    }

    /** 由 Rust 调用：停止系统声音采集。 */
    @JvmStatic
    fun stopSystemAudioCapture() {
      pendingSystemAudioRequest = false
      SystemAudioCapture.stop(current)
    }

    /** 由 Rust 调用：系统声音是否在采集。 */
    @JvmStatic
    fun isSystemAudioCapturing(): Boolean = SystemAudioCapture.isRunning()

    /** 由 Rust 调用：本机是否支持系统声音采集。 */
    @JvmStatic
    fun isSystemAudioSupported(context: Context): Boolean =
      SystemAudioCapture.isSupported(context)

    /**
     * 由 Rust 调用：记录「当前是否有活跃会话」。
     *
     * 开机自启靠这个标志决定要不要恢复服务。
     * 没有它的话 BootReceiver 读到的永远是 false，
     * 开机后什么都不会发生——功能看着写了，实际完全没接线。
     */
    @JvmStatic
    fun setActiveSession(context: Context, active: Boolean) {
      KanamiKeepAlive.setHadActiveSession(context, active)
    }

    /**
     * 启动前台服务。
     *
     * 不用 Kotlin 的默认参数：默认参数在字节码里只会生成带全部参数的方法，
     * 单参版本要靠 @JvmOverloads 合成，而在 companion object + @JvmStatic
     * 的组合下并不保证生成。JNI 按签名找不到就抛 NoSuchMethodError，
     * 而错误信息只显示「Java exception was thrown」，看不出是签名问题。
     * 写成两个显式重载，签名确定。
     */
    @JvmStatic
    fun startPlaybackService(context: Context) {
      startPlaybackService(context, "Kanami 正在接收音频")
    }

    @JvmStatic
    fun startPlaybackService(context: Context, title: String) {
      // 记下「有活跃会话」：开机自启靠它决定要不要恢复服务。
      KanamiKeepAlive.setHadActiveSession(context, true)
      val intent = Intent(context, PlaybackService::class.java).apply {
        action = PlaybackService.ACTION_START
        putExtra(PlaybackService.EXTRA_TITLE, title)
      }
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
        context.startForegroundService(intent)
      } else {
        context.startService(intent)
      }
    }

    @JvmStatic
    fun stopPlaybackService(context: Context) {
      // 会话结束，开机后不必再恢复
      KanamiKeepAlive.setHadActiveSession(context, false)
      val intent = Intent(context, PlaybackService::class.java).apply {
        action = PlaybackService.ACTION_STOP
      }
      context.startService(intent)
    }

    @JvmStatic
    fun isPlaybackServiceRunning(): Boolean = PlaybackService.isRunning

    /** 麦克风权限是否已授予。 */
    @JvmStatic
    fun hasMicrophonePermission(context: Context): Boolean =
      context.checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) ==
        android.content.pm.PackageManager.PERMISSION_GRANTED

    /**
     * 请求麦克风运行时权限。
     *
     * 必须在 UI 线程调用 requestPermissions；Rust 侧从命令线程调过来，
     * 所以这里切到当前 Activity 的 UI 线程。
     */
    @JvmStatic
    fun requestMicrophonePermission(context: Context) {
      current?.runOnUiThread {
        current?.requestPermissions(
          arrayOf(android.Manifest.permission.RECORD_AUDIO),
          REQ_RECORD_AUDIO,
        )
      }
    }
  }

  /** 在 onResume 里检查 Rust 是否请求了系统声音授权。 */
  private fun maybeStartSystemAudioCapture() {
    if (!pendingSystemAudioRequest) return
    pendingSystemAudioRequest = false
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
      android.util.Log.w("Kanami", "系统版本过低，不支持系统声音采集")
      return
    }
    val ok = SystemAudioCapture.requestPermission(this)
    if (!ok) {
      android.util.Log.w("Kanami", "无法发起系统声音授权")
    }
  }

  override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
    super.onActivityResult(requestCode, resultCode, data)
    if (requestCode == SystemAudioCapture.permissionRequestCode()) {
      if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
      val started = SystemAudioCapture.startWithResult(
        applicationContext,
        resultCode,
        data,
      )
      android.util.Log.i(
        "Kanami",
        if (started) "系统声音采集已启动" else "系统声音采集未启动（用户拒绝或设备不支持）"
      )
    }
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    current = this
    acquireMulticastLock()
    // 权限申请放到窗口 attach 之后再发：onCreate 阶段
    // requestPermissions 会因为 activity 还没 attach 而静默失败，
    // 表现就是「Manifest 里声明了，但运行时永远不弹窗、永远是 denied」。
    window.decorView.post {
      requestLocalNetworkPermission()
      requestNotificationPermission()
    }
  }

  override fun onResume() {
    super.onResume()
    // 用户可能在系统设置里改过权限，回到前台再确认一次
    if (!permissionAsked) {
      requestLocalNetworkPermission()
    }
    if (!notificationAsked) {
      requestNotificationPermission()
    }
    // Rust 请求了系统声音采集时，在这里弹出授权框
    maybeStartSystemAudioCapture()
  }

  /**
   * 申请局域网访问权限（Android 16 / API 36 起是运行时权限）。
   *
   * 这是本项目在 Android 上**最关键的一条权限**。不申请的话，
   * 系统会把应用的局域网流量整个拦掉：TCP 连不上对端、UDP 收不到包，
   * 而 `INTERNET` 权限明明是 granted，界面上看不出任何异常。
   *
   * 症状极具误导性——用 shell 跑 `nc` 能连通，应用自己却连不上，
   * 于是很容易误判成「厂商 ROM 拦截第三方应用」。实际是权限没申请。
   */
  private fun requestLocalNetworkPermission() {
    if (Build.VERSION.SDK_INT < 36) {
      // 低版本没有这个权限，局域网本来就能用
      return
    }
    val perm = "android.permission.ACCESS_LOCAL_NETWORK"
    try {
      val granted = checkSelfPermission(perm) ==
        android.content.pm.PackageManager.PERMISSION_GRANTED
      android.util.Log.i("Kanami", "局域网权限当前状态：granted=$granted")
      if (granted) {
        return
      }
      if (permissionAsked) {
        // 已经问过一次就不再骚扰用户。被拒绝后局域网不可用，
        // 界面上会有明确提示，用户可以自己去系统设置里打开。
        return
      }
      permissionAsked = true
      android.util.Log.i("Kanami", "申请局域网访问权限")
      requestPermissions(arrayOf(perm), REQ_LOCAL_NETWORK)
    } catch (e: Exception) {
      android.util.Log.w("Kanami", "局域网权限申请失败", e)
    }
  }

  /** 申请通知权限：Android 13+ 的前台服务通知需要它才能在通知栏显示。 */
  private fun requestNotificationPermission() {
    if (Build.VERSION.SDK_INT < 33) return
    val perm = "android.permission.POST_NOTIFICATIONS"
    try {
      if (checkSelfPermission(perm) ==
        android.content.pm.PackageManager.PERMISSION_GRANTED
      ) {
        return
      }
      if (notificationAsked) return
      notificationAsked = true
      requestPermissions(arrayOf(perm), REQ_NOTIFICATIONS)
    } catch (e: Exception) {
      android.util.Log.w("Kanami", "通知权限申请失败", e)
    }
  }

  override fun onRequestPermissionsResult(
    requestCode: Int,
    permissions: Array<out String>,
    grantResults: IntArray,
  ) {
    super.onRequestPermissionsResult(requestCode, permissions, grantResults)
    if (requestCode == REQ_LOCAL_NETWORK) {
      val ok = grantResults.isNotEmpty() &&
        grantResults[0] == android.content.pm.PackageManager.PERMISSION_GRANTED
      android.util.Log.i("Kanami", if (ok) "局域网访问权限已授予" else "局域网访问权限被拒绝")
    }
    if (requestCode == REQ_RECORD_AUDIO) {
      val ok = grantResults.isNotEmpty() &&
        grantResults[0] == android.content.pm.PackageManager.PERMISSION_GRANTED
      android.util.Log.i("Kanami", if (ok) "麦克风权限已授予" else "麦克风权限被拒绝")
    }
    if (requestCode == REQ_NOTIFICATIONS) {
      val ok = grantResults.isNotEmpty() &&
        grantResults[0] == android.content.pm.PackageManager.PERMISSION_GRANTED
      android.util.Log.i("Kanami", if (ok) "通知权限已授予" else "通知权限被拒绝")
    }
  }

  /**
   * 拿住 WiFi 组播锁。
   *
   * 这一条不加，**局域网自动发现在手机上必然失效**：Android 默认把
   * 收到的 UDP 广播与组播包在驱动层就丢掉，为的是省电。WiFi 芯片
   * 只有在应用持有 MulticastLock 时才会把它们交给用户态。
   *
   * 症状特别迷惑人：Mac 能看到手机（Mac 发广播，手机收不到但手机发得出去），
   * 手机看不到 Mac，而两边网络明明是通的、ping 得通、TCP 也连得上。
   */
  private fun acquireMulticastLock() {
    try {
      val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
        ?: return
      multicastLock = wifi.createMulticastLock("kanami-discovery").apply {
        setReferenceCounted(false)
        acquire()
      }
    } catch (e: Exception) {
      android.util.Log.w("Kanami", "组播锁获取失败，自动发现可能不可用", e)
    }
  }

  override fun onDestroy() {
    multicastLock?.let { if (it.isHeld) it.release() }
    multicastLock = null
    SystemAudioCapture.stop(this)
    if (current === this) current = null
    super.onDestroy()
  }

}
