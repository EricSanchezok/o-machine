// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context
import android.view.View
import android.view.WindowManager
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import com.journeyapps.barcodescanner.CaptureActivity
import com.journeyapps.barcodescanner.DecoratedBarcodeView

/** Keep the device orientation and leave the camera lifecycle and decoding to ZXing. */
class PairingScanner : CaptureActivity() {
    override fun attachBaseContext(base: Context) = super.attachBaseContext(base.localized())

    override fun initializeContent(): DecoratedBarcodeView {
        // A ticket may be in view until the last camera frame disappears.
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        setContentView(R.layout.roamie_pairing_scanner)
        ViewCompat.setOnApplyWindowInsetsListener(findViewById(R.id.scan_controls)) { view, insets ->
            val safe = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            view.setPadding(safe.left, safe.top, safe.right, safe.bottom)
            insets
        }
        findViewById<View>(R.id.scan_cancel).setOnClickListener { finish() }
        return findViewById<DecoratedBarcodeView>(R.id.scan_camera).apply {
            statusView?.visibility = View.GONE
            viewFinder.setLaserVisibility(false)
        }
    }
}
