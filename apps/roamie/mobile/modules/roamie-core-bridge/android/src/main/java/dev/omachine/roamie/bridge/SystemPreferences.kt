// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context
import android.content.res.Configuration
import java.util.Locale

internal val Context.devicePreferences get() = getSharedPreferences("roamie.preferences", Context.MODE_PRIVATE)

internal fun Context.useSimplifiedChinese(): Boolean = when (devicePreferences.getString("language", "system")) {
    "zh-Hans" -> true
    "en" -> false
    else -> Locale.getDefault().language == "zh" && Locale.getDefault().script != "Hant"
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
