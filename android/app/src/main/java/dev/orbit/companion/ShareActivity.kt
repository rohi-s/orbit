package dev.orbit.companion

import android.app.Activity
import android.content.ClipData
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.util.Log
import android.widget.Toast

/**
 * Share target: the way files reach the laptop from any app on the phone.
 *
 * There is no file picker here on purpose. A picker inside Orbit would only see what
 * Android's document providers expose, and the interesting sends are "share this photo
 * from the gallery", "share this PDF from the mail app" — flows that start in the other
 * app. Registering for `ACTION_SEND` puts Orbit in the sheet the user is already looking
 * at, which is both less code and the interaction people expect.
 *
 * ## The URI permission problem, and why the ClipData matters
 *
 * The `Uri` in a share intent is not ours. It belongs to the sending app's provider, and
 * we hold nothing but a temporary read grant that the system attached to *this activity*.
 * Passing the bare `Uri` in an extra to [OrbitService] would hand over a string the
 * service has no right to open, and `openInputStream` would throw `SecurityException` the
 * moment this activity finished.
 *
 * Putting the URIs in the intent's `ClipData` with `FLAG_GRANT_READ_URI_PERMISSION` is the
 * documented mechanism for passing a grant along: the system extends our grant to the
 * component being started. The service can then read the file for as long as it lives.
 *
 * What this does **not** survive is the service being killed mid-transfer (§3.4's normal
 * case). The grant dies with the process and no amount of persistence brings it back, so
 * [OrbitFileTransfer] catches that specific failure and reports "share it again" rather
 * than retrying a read that can never succeed. Copying every shared file into our own
 * cache first would fix it, at the price of a full extra read and write of every file —
 * which is exactly the cost the streaming design exists to avoid.
 */
class ShareActivity : Activity() {

    companion object { private const val TAG = "OrbitShare" }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        val uris = extractUris(intent)
        if (uris.isEmpty()) {
            // Shared *text* rather than a file. This filter accepts `*/*`, which includes `text/plain`, so
            // sharing a page from a browser landed here and said "nothing to send" — the share sheet
            // offered Orbit and then refused the commonest thing anyone would share with it.
            val text = intent?.getStringExtra(Intent.EXTRA_TEXT)
                ?: intent?.clipData?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text?.toString()
            if (!text.isNullOrBlank()) {
                forwardText(text, intent?.getStringExtra(Intent.EXTRA_SUBJECT))
                finish()
                return
            }
            Log.w(TAG, "share intent carried no readable URIs: action=${intent?.action}")
            toast("Orbit: nothing to send")
            finish()
            return
        }

        val forward = Intent(this, OrbitService::class.java).apply {
            action = OrbitService.ACTION_SEND_FILES
            // Both: the extra is what the service reads, the ClipData is what carries the
            // read grant. Neither alone is enough.
            putParcelableArrayListExtra(OrbitService.EXTRA_URIS, ArrayList(uris))
            clipData = ClipData.newRawUri("orbit-share", uris.first()).also { clip ->
                for (u in uris.drop(1)) clip.addItem(ClipData.Item(u))
            }
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }

        try {
            // startForegroundService, not startService: the process is very likely cold
            // here (the user was in another app), and a background start would be blocked
            // outright on API 26+.
            startForegroundService(forward)
            toast(if (uris.size == 1) "Sending to laptop" else "Sending ${uris.size} files")
        } catch (e: Exception) {
            Log.w(TAG, "could not hand the share to OrbitService: ${e.message}")
            toast("Orbit could not start: ${e.message}")
        }

        // Finish immediately. The transfer is the service's job, and an activity left on
        // screen would suggest the user has to wait for it.
        finish()
    }

    /**
     * Hand shared text to the service, which decides whether it is a link or clipboard text.
     *
     * The decision is made there rather than here so that it is made in one place — the notification
     * shortcut and any future entry point get the same behaviour without repeating the rule.
     */
    private fun forwardText(text: String, subject: String?) {
        val forward = Intent(this, OrbitService::class.java).apply {
            action = OrbitService.ACTION_SEND_TEXT
            putExtra(OrbitService.EXTRA_TEXT, text)
            if (!subject.isNullOrBlank()) putExtra(OrbitService.EXTRA_TITLE, subject)
        }
        try {
            startForegroundService(forward)
        } catch (e: Exception) {
            Log.w(TAG, "could not hand the text to OrbitService: ${e.message}")
            toast("Orbit could not start: ${e.message}")
        }
    }

    private fun extractUris(intent: Intent?): List<Uri> {
        val i = intent ?: return emptyList()
        val out = mutableListOf<Uri>()
        when (i.action) {
            Intent.ACTION_SEND ->
                @Suppress("DEPRECATION")
                (i.getParcelableExtra<Uri>(Intent.EXTRA_STREAM))?.let { out.add(it) }
            Intent.ACTION_SEND_MULTIPLE ->
                @Suppress("DEPRECATION")
                i.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM)
                    ?.filterNotNull()?.let { out.addAll(it) }
        }
        // Fall back to the ClipData. Some apps populate only that, and a share that
        // silently did nothing is the worst possible failure for this entry point.
        if (out.isEmpty()) {
            val clip = i.clipData
            if (clip != null) for (n in 0 until clip.itemCount) {
                clip.getItemAt(n)?.uri?.let { out.add(it) }
            }
        }
        return out.distinct()
    }

    private fun toast(text: String) =
        Toast.makeText(applicationContext, text, Toast.LENGTH_SHORT).show()
}
