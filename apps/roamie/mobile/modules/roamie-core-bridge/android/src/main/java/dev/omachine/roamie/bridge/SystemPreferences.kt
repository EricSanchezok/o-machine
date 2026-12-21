// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.UiModeManager
import android.content.Context
import android.content.res.Configuration
import android.os.Build
import java.util.Locale

internal val Context.devicePreferences get() = getSharedPreferences("roamie.preferences", Context.MODE_PRIVATE)

// Android draws the starting window before our process can read preferences.
// On Android 12+ the system remembers a per-package choice for the next launch.
internal fun Context.syncLaunchAppearance() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
    val mode = when (devicePreferences.getString("appearance", null)) {
        "dark" -> UiModeManager.MODE_NIGHT_YES
        "light" -> UiModeManager.MODE_NIGHT_NO
        "system" -> UiModeManager.MODE_NIGHT_AUTO // Clears the per-app override.
        else -> return
    }
    getSystemService(UiModeManager::class.java)?.setApplicationNightMode(mode)
}

internal fun Context.useSimplifiedChinese(): Boolean {
    val locales = resources.configuration.locales
    return prefersSimplifiedChinese(
        devicePreferences.getString("language", "system"),
        List(locales.size()) { locales[it].toLanguageTag() },
    )
}

// Match selectLanguage even for system surfaces launched before React.
internal fun prefersSimplifiedChinese(preference: String?, languages: List<String>): Boolean {
    if (preference == "zh-Hans") return true
    if (preference == "en") return false
    for (language in languages) {
        val parts = language.lowercase().replace('_', '-').split('-', limit = 3)
        if (parts.first() == "en") return false
        if (parts.first() == "zh" && parts.getOrNull(1) in setOf(null, "hans", "cn", "sg")) return true
    }
    return false
}

internal fun Context.localized(): Context = createConfigurationContext(
    Configuration(resources.configuration).apply {
        setLocale(if (useSimplifiedChinese()) Locale.forLanguageTag("zh-Hans") else Locale.ENGLISH)
    },
)

internal fun Context.darkAppearance(): Boolean = when (devicePreferences.getString("appearance", "system")) {
    "dark" -> true
    "light" -> false
    else -> resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
}
