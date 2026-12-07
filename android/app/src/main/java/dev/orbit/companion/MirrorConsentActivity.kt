package dev.orbit.companion

import android.app.Activity
import android.content.Intent
import android.media.projection.MediaProjectionManager
import android.os.Bundle
import android.util.Log
import android.widget.Toast

/**
 * Shows the system's screen-capture consent dialog, then hands the grant to
 * [OrbitMirrorService].
 *
 * This activity exists only because the grant cannot be obtained any other way. `MediaProjection`
 * requires a fresh, system-drawn confirmation **per session**; there is no permission to declare
 * and no way to remember a previous answer. That is deliberate on Android's part and this project
 * has no business working around it — screen capture that could start without the owner noticing
 * is precisely the thing the dialog prevents.
 *
 * No theme, no layout, no visible UI of its own: it launches the dialog in `onCreate` and finishes
 * as soon as there is an answer, so the only thing the user sees is Android's own prompt.
 */
class MirrorConsentActivity : Activity() {

    companion object {
        private const val TAG = "OrbitConsent"
        private const val REQ = 4001
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val mgr = getSystemService(MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        try {
            startActivityForResult(mgr.createScreenCaptureIntent(), REQ)
        } catch (e: Exception) {
            Log.e(TAG, "no screen-capture intent available: ${e.message}")
            Toast.makeText(this, "Screen capture is unavailable on this device",
                Toast.LENGTH_LONG).show()
            finish()
        }
    }

    @Deprecated("startActivityForResult is the only API that returns a projection grant")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != REQ) {
            finish()
            return
        }
        if (resultCode != RESULT_OK || data == null) {
            // Declining is a normal answer, not a failure. Say so plainly and stop.
            Log.i(TAG, "screen capture declined")
            Toast.makeText(this, "Mirroring cancelled", Toast.LENGTH_SHORT).show()
            finish()
            return
        }
        // The grant must reach a foreground service with the mediaProjection type *before* it is
        // used, so it is passed along rather than consumed here.
        startForegroundService(
            Intent(this, OrbitMirrorService::class.java)
                .putExtra(OrbitMirrorService.EXTRA_RESULT_CODE, resultCode)
                .putExtra(OrbitMirrorService.EXTRA_RESULT_DATA, data)
        )
        finish()
    }
}
