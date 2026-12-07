package dev.orbit.companion

import android.app.Activity
import android.app.AlertDialog
import android.content.ContentValues
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.provider.MediaStore
import android.util.Log
import android.widget.Toast

/**
 * Photograph a document and send it to the laptop to be scanned.
 *
 * ## Why this asks the system camera instead of opening its own
 *
 * `ACTION_IMAGE_CAPTURE` hands the job to whatever camera app the user already uses, which means
 * **Orbit needs no CAMERA permission at all**. An in-app viewfinder would need the permission, a
 * preview surface, focus and exposure handling, and would still be worse than the camera app the
 * phone shipped with.
 *
 * It also matches what the project set out to do (§6): the phone is the camera and nothing else.
 * Cropping, perspective correction, contrast and OCR all happen on the laptop, which has the CPU
 * and the toolchain — this phone has 2.5 GiB of RAM and an aggressive low-memory killer.
 *
 * ## Where the photo goes
 *
 * Into `MediaStore` under Pictures/Orbit, so it survives this activity and is a normal photo the
 * user can find. That matters because the laptop keeps the original too: if the automatic crop gets
 * it wrong, having the picture is the only way to try again.
 *
 * ## Multiple pages
 *
 * A document is usually more than one page, so this is a *session*: a document id is generated once,
 * every page is tagged with it, and the laptop collects them into a draft it can still correct.
 *
 * Each page is sent the moment it is taken rather than all of them at the end. That matters on a slow
 * link — the upload of page one overlaps the photographing of page two, so a ten-page document does
 * not finish with a ten-page wait — and it means a session interrupted half way has still delivered
 * the pages already taken instead of losing all of them.
 *
 * The id is generated on the phone rather than asked of the laptop, because a capture session must
 * work with the laptop asleep or out of range. Pages queue and land later; nothing about capturing
 * requires the far side to be there.
 */
class ScanActivity : Activity() {

    companion object {
        private const val TAG = "OrbitScan"
        private const val REQ = 4101
        private const val KEY_DOC = "doc_id"
        private const val KEY_PAGES = "pages"
        private const val KEY_TARGET = "target"
        private const val KEY_AWAITING = "awaiting"
    }

    private var target: Uri? = null
    private var docId: String = ""
    private var pages: Int = 0

    /**
     * Whether a camera request is outstanding.
     *
     * Saved, because this activity is routinely destroyed while the camera is in front of it — this
     * phone runs with tens of megabytes free — and on being recreated it has to know the difference
     * between "start a capture" and "a capture is already in flight". Getting that wrong launches the
     * camera again and the page you just photographed is never sent.
     */
    private var awaitingCapture: Boolean = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // Restored rather than regenerated. The camera app is a separate process and can push this
        // activity out of memory, and a new id half way through would silently split one document into
        // two — the pages already sent would be stranded in a draft nothing ever finishes.
        docId = savedInstanceState?.getString(KEY_DOC)
            ?: "scan-${System.currentTimeMillis()}-${(1000..9999).random()}"
        pages = savedInstanceState?.getInt(KEY_PAGES) ?: 0
        target = savedInstanceState?.getString(KEY_TARGET)?.let(Uri::parse)
        awaitingCapture = savedInstanceState?.getBoolean(KEY_AWAITING) ?: false

        if (savedInstanceState == null) {
            capturePage()
            return
        }

        // Being recreated. `capturePage()` used to run here unconditionally, and that was the whole
        // bug: the camera app evicts this activity, Android rebuilds it, and it opened the camera a
        // second time instead of dealing with the photo that had just been taken. The symptom was the
        // camera reappearing and no scan ever arriving — with pairs of photos left in the gallery.
        if (!awaitingCapture) {
            // A capture already finished; the session is mid-decision. Ask again.
            askNextStep()
            return
        }

        // A capture was outstanding. `onActivityResult` may still be delivered, but it may not — if the
        // process was killed outright the result is gone, while the camera has usually already written
        // the file. So the bytes are the evidence, not the callback.
        val bytes = target?.let { sizeOf(it) } ?: 0L
        if (bytes > 0L) {
            Log.i(TAG, "recovered a capture of $bytes bytes after being recreated")
            deliverCapturedPage()
        } else {
            Log.i(TAG, "recreated with an empty capture; asking for the page again")
            cleanup()
            capturePage()
        }
    }

    /** Bytes actually written to a captured photo, or 0 if it cannot be read. */
    private fun sizeOf(uri: Uri): Long =
        runCatching {
            contentResolver.openFileDescriptor(uri, "r")?.use { it.statSize.coerceAtLeast(0L) } ?: 0L
        }.getOrDefault(0L)

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putString(KEY_DOC, docId)
        outState.putInt(KEY_PAGES, pages)
        // The URI the camera is writing into. Without it a recreated activity cannot tell which photo
        // the incoming result belongs to, treats it as a cancellation, and deletes the page.
        outState.putString(KEY_TARGET, target?.toString())
        outState.putBoolean(KEY_AWAITING, awaitingCapture)
    }

    /** Create a destination and ask the camera for one page. */
    private fun capturePage() {
        val values = ContentValues().apply {
            put(MediaStore.Images.Media.DISPLAY_NAME, "orbit-scan-${System.currentTimeMillis()}.jpg")
            put(MediaStore.Images.Media.MIME_TYPE, "image/jpeg")
            put(MediaStore.Images.Media.RELATIVE_PATH, "Pictures/Orbit")
        }
        target = try {
            contentResolver.insert(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, values)
        } catch (e: Exception) {
            Log.w(TAG, "could not create a destination for the photo: ${e.message}")
            null
        }
        if (target == null) {
            toast("Orbit: could not create a place for the photo")
            finishSession()
            return
        }

        val capture = Intent(MediaStore.ACTION_IMAGE_CAPTURE).apply {
            putExtra(MediaStore.EXTRA_OUTPUT, target)
            // The camera app writes into our URI, so it needs a grant for it.
            addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
        }
        try {
            awaitingCapture = true
            startActivityForResult(capture, REQ)
        } catch (e: Exception) {
            awaitingCapture = false
            // No camera app at all. Rare, but a phone with the camera disabled by policy exists.
            Log.w(TAG, "no camera app available: ${e.message}")
            toast("Orbit: no camera app available")
            cleanup()
            finishSession()
        }
    }

    @Deprecated("startActivityForResult is the API that returns a captured photo")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != REQ) {
            finish()
            return
        }
        // A result we were not waiting for is not a cancellation.
        //
        // The recovery path in onCreate can already have delivered this page — it reads the bytes the
        // camera wrote when the result itself was lost. If a late result then arrives, `target` is null
        // and the old code read that as "the user backed out", ending a session that was in fact fine.
        if (!awaitingCapture) {
            Log.d(TAG, "ignoring a result for a capture already dealt with")
            return
        }
        awaitingCapture = false
        val uri = target
        // A result carrying RESULT_CANCELED but a written file is a real capture. Some camera apps
        // report cancellation after the system has already reclaimed this activity, and throwing the
        // photo away because of the status code would lose a page the user definitely took.
        if (resultCode != RESULT_OK && uri != null && sizeOf(uri) > 0L) {
            Log.i(TAG, "result was $resultCode but the photo was written; keeping it")
            deliverCapturedPage()
            return
        }
        if (resultCode != RESULT_OK || uri == null) {
            // Backing out of the camera is a normal answer. Remove the empty row rather than
            // leaving a zero-byte photo in the user's gallery.
            Log.i(TAG, "capture cancelled")
            cleanup()
            // Backing out is how a session ends once pages have been taken, so it is not a failure:
            // finish what was captured rather than discarding it.
            if (pages > 0) finishSession() else { toast("Scan cancelled"); finish() }
            return
        }

        deliverCapturedPage()
    }

    /**
     * Send the page currently in [target] and ask what to do next.
     *
     * Shared by the normal result and by the recovery path in [onCreate], because "the camera finished"
     * and "we came back to find the camera had finished" have to do exactly the same thing. When they
     * diverged, the recovery case silently dropped the page.
     */
    private fun deliverCapturedPage() {
        val uri = target ?: run { finishSession(); return }

        // Hand it to the service exactly as a share does, plus the purpose that tells the laptop to
        // scan it rather than just file it, and the document this page belongs to.
        val forward = Intent(this, OrbitService::class.java).apply {
            action = OrbitService.ACTION_SEND_FILES
            putParcelableArrayListExtra(OrbitService.EXTRA_URIS, arrayListOf(uri))
            putExtra(OrbitService.EXTRA_PURPOSE, "scan")
            putExtra(OrbitService.EXTRA_DOC_ID, docId)
            clipData = android.content.ClipData.newRawUri("orbit-scan", uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        try {
            startForegroundService(forward)
            pages++
            target = null
        } catch (e: Exception) {
            Log.w(TAG, "could not hand the page to OrbitService: ${e.message}")
            toast("Orbit could not start: ${e.message}")
            finish()
            return
        }

        askNextStep()
    }

    /**
     * Another page, or done?
     *
     * The only interface this activity has, and it is here because the feature cannot exist without
     * it: something has to decide where the document ends. Three answers rather than two — finishing
     * *and* building the PDF is the common case, while stopping without building leaves the draft for
     * correcting on the laptop first, which is the whole reason drafts exist.
     */
    private fun askNextStep() {
        AlertDialog.Builder(this)
            .setTitle(if (pages == 1) "1 page captured" else "$pages pages captured")
            .setMessage("Add another page, or finish the document?")
            .setPositiveButton("Add page") { d, _ -> d.dismiss(); capturePage() }
            .setNeutralButton("Finish & save PDF") { d, _ -> d.dismiss(); finishSession(save = true) }
            .setNegativeButton("Stop, edit on laptop") { d, _ -> d.dismiss(); finishSession(save = false) }
            .setCancelable(false)
            .show()
    }

    /**
     * End the session, optionally asking the laptop to build the PDF now.
     *
     * Not asking is a real choice, not a lesser one: the pages are already delivered and the draft is
     * waiting, so the crop can be corrected before anything is committed. Asking is the shortcut for
     * when nothing needs fixing — and even then the draft survives, so a bad page can be fixed and the
     * PDF rebuilt over the top.
     */
    private fun finishSession(save: Boolean = false) {
        if (pages == 0) {
            finish()
            return
        }
        if (save) {
            val finishIntent = Intent(this, OrbitService::class.java).apply {
                action = OrbitService.ACTION_DOC_FINISH
                putExtra(OrbitService.EXTRA_DOC_ID, docId)
            }
            runCatching { startForegroundService(finishIntent) }
                .onFailure { Log.w(TAG, "could not ask for the PDF: ${it.message}") }
            toast(if (pages == 1) "Building the PDF…" else "Building a $pages-page PDF…")
        } else {
            toast("$pages page(s) sent — edit them on the laptop")
        }
        Log.i(TAG, "session $docId ended with $pages page(s), save=$save")
        finish()
    }

    private fun cleanup() {
        target?.let { u -> runCatching { contentResolver.delete(u, null, null) } }
        target = null
    }

    private fun toast(msg: String) = Toast.makeText(this, msg, Toast.LENGTH_SHORT).show()
}
