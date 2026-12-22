# Receivers are also referenced by platform and SDK dispatch.
-keep class dev.omachine.roamie.notifications.**Service { *; }
-keep class dev.omachine.roamie.notifications.**Receiver { *; }
-keep class com.vivo.push.** { *; }
-keep class com.vivo.vms.** { *; }
-keep class com.heytap.msp.push.** { *; }
-keep class com.heytap.mcssdk.** { *; }
-keep class com.xiaomi.mipush.sdk.** { *; }
-keep class com.xiaomi.push.** { *; }
