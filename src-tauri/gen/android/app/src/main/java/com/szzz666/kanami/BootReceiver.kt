package com.szzz666.kanami

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.PowerManager

/**
 * 开机自启与后台保活。
 *
 * 两件事：
 *
 * 1. **开机后重建保活服务**。用户把手机当无线音箱用，
 *    重启手机后不该还要手动打开应用。收到 BOOT_COMPLETED
 *    就拉起前台服务，让音频链路能立刻恢复。
 *
 * 2. **申请电池优化白名单**。厂商 ROM（尤其小米/华为/OPPO）
 *    会在息屏几分钟后冻结后台音频线程，表现是「听着听着突然没声」。
 *    加入白名单是唯一可靠的解法；应用自己能做的只有弹一次申请。
 */
class BootReceiver : BroadcastReceiver() {

    override fun onReceive(context: Context, intent: Intent?) {
        when (intent?.action) {
            Intent.ACTION_BOOT_COMPLETED,
            "android.intent.action.QUICKBOOT_POWERON",
            Intent.ACTION_MY_PACKAGE_REPLACED -> {
                android.util.Log.i("Kanami", "收到 ${intent.action}，准备恢复后台服务")
                KanamiKeepAlive.restoreAfterBoot(context)
            }
        }
    }
}

/**
 * 后台保活的统一入口。
 *
 * 抽出来是因为开机广播、应用启动、用户手动开启都需要同一套逻辑。
 */
object KanamiKeepAlive {

    private const val TAG = "Kanami"

    /** 用户是否开启了「开机自启 + 后台保活」。 */
    @Volatile
    var enabled: Boolean = false
        private set

    /**
     * 开机后恢复。
     *
     * 没有连接任何音源时也只把前台服务挂起来是浪费电的，
     * 所以这里只在「上次退出时有活跃连接」的情况下才恢复。
     * 那个状态由 Rust 侧写进 SharedPreferences。
     */
    fun restoreAfterBoot(context: Context) {
        val prefs = context.getSharedPreferences("kanami", Context.MODE_PRIVATE)
        val hadSession = prefs.getBoolean("had_active_session", false)
        if (!hadSession) {
            android.util.Log.i(TAG, "上次没有活跃会话，开机后不恢复服务")
            return
        }
        android.util.Log.i(TAG, "恢复后台保活服务")
        try {
            MainActivity.startPlaybackService(context, "Kanami 后台保活")
        } catch (e: Exception) {
            android.util.Log.w(TAG, "开机恢复服务失败", e)
        }
    }

    /** 记录是否有活跃会话（Rust 侧连接/断开时调用）。 */
    @JvmStatic
    fun setHadActiveSession(context: Context, active: Boolean) {
        context.getSharedPreferences("kanami", Context.MODE_PRIVATE)
            .edit()
            .putBoolean("had_active_session", active)
            .apply()
    }

    /** 当前是否已在电池优化白名单里。 */
    @JvmStatic
    fun isIgnoringBatteryOptimizations(context: Context): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) return true
        val pm = context.getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return true
        return pm.isIgnoringBatteryOptimizations(context.packageName)
    }

    /**
     * 请求把应用加入电池优化白名单。
     *
     * 必须由 Activity 调用（要弹系统对话框）。
     * 返回 false 表示已经在了或系统版本不支持。
     */
    @JvmStatic
    fun requestIgnoreBatteryOptimizations(activity: android.app.Activity): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) return false
        if (isIgnoringBatteryOptimizations(activity)) {
            android.util.Log.i(TAG, "已在电池优化白名单里")
            return false
        }
        return try {
            val intent = Intent(android.provider.Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS).apply {
                data = android.net.Uri.parse("package:${activity.packageName}")
            }
            activity.startActivity(intent)
            true
        } catch (e: Exception) {
            // 部分 ROM 不认这个 action，退回到设置页
            try {
                activity.startActivity(
                    Intent(android.provider.Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
                )
                true
            } catch (e2: Exception) {
                android.util.Log.w(TAG, "无法打开电池优化设置", e2)
                false
            }
        }
    }

    /** 开启/关闭保活。 */
    @JvmStatic
    fun setEnabled(enabled: Boolean) {
        this.enabled = enabled
        android.util.Log.i(TAG, "后台保活已" + if (enabled) "开启" else "关闭")
    }

    @JvmStatic
    fun isEnabled(): Boolean = enabled
}
