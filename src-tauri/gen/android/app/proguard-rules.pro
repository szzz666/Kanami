# Kanami 的 ProGuard / R8 规则

# 这一条是**必须**的，不加整个前台服务就是坏的。
#
# Rust 侧通过 JNI 按名字调用 MainActivity 的静态方法：
#
#   env.call_static_method(
#       "com/szzz666/kanami/MainActivity",
#       "startPlaybackService",
#       "(Landroid/content/Context;Ljava/lang/String;)V", ...)
#
# R8 看不到这条调用链（JNI 是运行期字符串查找），于是认为这些方法
# 没人用，直接删掉或改名。实测：
#
#   java.lang.NoSuchMethodError: no static method
#   "Lcom/szzz666/kanami/MainActivity;.startPlaybackService(...)V"
#
# 而 dex 里对应的方法名已经被混淆成了 'K'。
#
# 症状是「连接音源成功但锁屏就没声」，很容易误判成前台服务写错了。
-keep class com.szzz666.kanami.MainActivity { *; }
-keep class com.szzz666.kanami.MainActivity$Companion { *; }
-keep class com.szzz666.kanami.PlaybackService { *; }
-keep class com.szzz666.kanami.PlaybackService$Companion { *; }

# JNI 入口本身也不能改名
-keepclasseswithmembernames class * {
    native <methods>;
}

# 保留注解（@JvmStatic 等会影响方法的实际签名）
-keepattributes *Annotation*, InnerClasses, Signature, EnclosingMethod
