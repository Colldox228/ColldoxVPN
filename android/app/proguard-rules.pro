# WireGuard tunnel library uses JNI callbacks.
-keep class com.wireguard.android.backend.** { *; }
-keep class com.wireguard.crypto.** { *; }
-keep class com.wireguard.config.** { *; }
# NQX native bridge (JNI): native method names and the callback that native
# code calls by name ("protectSocket", signature (I)Z).
-keep class com.nyqorix.app.vpn.NativeNqx { *; }
-keep interface com.nyqorix.app.vpn.NativeNqx$Callbacks { *; }
-keepclassmembers class * implements com.nyqorix.app.vpn.NativeNqx$Callbacks {
    boolean protectSocket(int);
}
# kotlinx.serialization (generated serializers are looked up reflectively).
-keepattributes *Annotation*, InnerClasses
-keepclassmembers class com.nyqorix.** { *** Companion; }
-keepclasseswithmembers class com.nyqorix.** { kotlinx.serialization.KSerializer serializer(...); }
