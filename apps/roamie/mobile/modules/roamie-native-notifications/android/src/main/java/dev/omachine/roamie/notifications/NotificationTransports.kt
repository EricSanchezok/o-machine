// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.notifications

import android.content.Context
import android.os.Build
import org.unifiedpush.android.connector.UnifiedPush

/** One platform process owns each SDK. The bridge owns consent and OMS pairing. */
internal interface PlatformTransport {
    val id: String
    fun restore(context: Context) = Unit
    fun register(context: Context): Boolean
    fun unregister(context: Context)
}

object NotificationTransports {
    const val UNIFIED = "unified_push"
    val trustedOrigins: List<String>
        get() = if (BuildConfig.DEBUG && signedRelayOrigins.isEmpty()) {
            listOf("http://127.0.0.1:49373", "http://127.0.0.1:49375")
        } else signedRelayOrigins

    /** Called from Application startup for previously authorized transports only. */
    fun restore(context: Context, providers: Set<String>) {
        installedTransports.filter { it.id in providers }.forEach { transport ->
            runCatching { transport.restore(context) }
        }
    }

    /** Listing configured candidates must not initialize any SDK. */
    fun automatic(context: Context): List<String> {
        val googleAvailable = runCatching {
            context.packageManager.getApplicationInfo("com.google.android.gms", 0).enabled
        }.getOrDefault(false)
        return candidateProviders(
            Build.MANUFACTURER, Build.BRAND, googleAvailable, installedTransports.map { it.id },
        )
    }

    fun distributors(context: Context): List<String> =
        UnifiedPush.getDistributors(context).filter { it != context.packageName }

    /** Local display labels only. Package IDs remain the consent and routing keys. */
    fun distributorNames(context: Context, distributors: List<String>): Map<String, String> {
        val packages = context.packageManager
        return distributors.mapNotNull { id ->
            val label = runCatching {
                packages.getApplicationInfo(id, 0).loadLabel(packages).toString().trim()
            }.getOrNull() ?: return@mapNotNull null
            if (label == id || label.length !in 1..80 ||
                label.any { it.isISOControl() || it.category == CharCategory.FORMAT ||
                    it.category == CharCategory.LINE_SEPARATOR || it.category == CharCategory.PARAGRAPH_SEPARATOR }
            ) return@mapNotNull null
            id to label
        }.toMap()
    }

    /** Call only after the user has selected a transport and granted notifications. */
    fun register(context: Context, provider: String, instance: String, distributor: String?): Boolean {
        if (provider == UNIFIED) {
            if (distributor == null || distributor !in distributors(context)) return false
            val current = UnifiedPush.getSavedDistributor(context)
            if (current != null && current != distributor) return false
            if (current == null) UnifiedPush.saveDistributor(context, distributor)
            UnifiedPush.register(context, instance, "Roamie")
            return true
        }
        if (provider !in automatic(context)) return false
        return installedTransports.singleOrNull { it.id == provider }?.register(context) == true
    }

    fun unregister(context: Context, provider: String, instance: String) {
        if (provider == UNIFIED) UnifiedPush.unregister(context, instance)
        else installedTransports.singleOrNull { it.id == provider }?.unregister(context)
    }
}

internal fun candidateProviders(
    manufacturer: String,
    brand: String,
    googleAvailable: Boolean,
    configured: List<String>,
): List<String> {
    val names = setOf(manufacturer.lowercase(), brand.lowercase())
    val vendor = when {
        "honor" in names -> "honor"
        "huawei" in names -> "huawei"
        names.any { it in setOf("xiaomi", "redmi", "poco") } -> "xiaomi"
        names.any { it in setOf("oppo", "realme", "oneplus") } -> "oppo"
        names.any { it in setOf("vivo", "iqoo") } -> "vivo"
        else -> null
    }
    return listOfNotNull(vendor, "fcm".takeIf { googleAvailable }).filter { it in configured }
}
