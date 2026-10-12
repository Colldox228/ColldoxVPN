# WireGuard tunnel library uses JNI callbacks.
-keep class com.wireguard.android.backend.** { *; }
-keep class com.wireguard.crypto.** { *; }
-keep class com.wireguard.config.** { *; }
# AVP native bridge (JNI): native method names and the callback that native
# code calls by name ("protectSocket", signature (I)Z).
-keep class org.aethervpn.app.vpn.NativeAvp { *; }
-keep interface org.aethervpn.app.vpn.NativeAvp$Callbacks { *; }
-keepclassmembers class * implements org.aethervpn.app.vpn.NativeAvp$Callbacks {
    boolean protectSocket(int);
}
# kotlinx.serialization (generated serializers are looked up reflectively).
-keepattributes *Annotation*, InnerClasses
-keepclassmembers class org.aethervpn.** { *** Companion; }
-keepclasseswithmembers class org.aethervpn.** { kotlinx.serialization.KSerializer serializer(...); }
