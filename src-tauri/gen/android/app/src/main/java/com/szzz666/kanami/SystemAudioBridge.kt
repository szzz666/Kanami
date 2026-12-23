package com.szzz666.kanami

/**
 * Rust 与 Kotlin 之间的样本通道。
 *
 * Rust 侧的 JNI 函数名严格依赖这里的包名、对象名与方法名：
 *   Java_com_szzz666_kanami_SystemAudioBridge_nativeOnSystemAudio
 * 改名会让整个系统声音采集静默失效（找不到 native 方法）。
 */
object SystemAudioBridge {
    /**
     * 把采集到的 PCM 交给 Rust。
     *
     * 样本是双声道交错的 float（-1.0..1.0），采样率 48kHz。
     * 由 SystemAudioCapture 的采集线程调用，频率约每 20-40ms 一次。
     */
    @JvmStatic
    external fun nativeOnSystemAudio(samples: FloatArray)

    /** 库是否已加载。加载失败时不应再调 native 方法。 */
    @Volatile
    var loaded: Boolean = false
        private set

    fun ensureLoaded() {
        if (loaded) return
        try {
            System.loadLibrary("kanami_lib")
            loaded = true
            android.util.Log.i("Kanami", "kanami_lib 已加载，系统声音桥可用")
        } catch (e: UnsatisfiedLinkError) {
            android.util.Log.w("Kanami", "加载 kanami_lib 失败，系统声音不可用", e)
        }
    }
}
