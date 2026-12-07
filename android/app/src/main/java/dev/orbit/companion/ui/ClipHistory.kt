package dev.orbit.companion.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.SystemClock
import android.util.Log
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.platform.LocalContext
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * What has crossed over, recently — the Home section that replaced the Clip tab.
 *
 * A whole bottom-bar destination for a list of four short strings was more room than the feature has
 * content for, and the room it took was one of five slots that a real surface (the light switches) now
 * uses. So the history is a section, and this is where it comes from.
 *
 * ## Why this watches the clipboard instead of the link
 *
 * The obvious source would be `OrbitClipboard`, which sees every laptop→phone text and every
 * phone→laptop send. It is deliberately not touched: it is a shipped, load-bearing file with an echo
 * guard whose correctness argument runs to three paragraphs, and a history is not worth threading
 * through it.
 *
 * `ClipboardManager.OnPrimaryClipChangedListener` sees the same events from the other side. When the
 * laptop sends text, `OrbitClipboard.onPacket` sets the primary clip and this listener fires; when the
 * user copies something in another app while Orbit is in front, it fires too.
 *
 * ## The gap, stated rather than hidden
 *
 * Android 10+ only lets the app with input focus read the clipboard — `OrbitClipboard.captureLimitation`
 * has the full wording, and it is the same limitation that makes phone→laptop capture one tap rather
 * than automatic. So this list holds what arrived **while Orbit was on screen**, and nothing else. The
 * section says so in as many words rather than presenting a suspiciously short history as complete. The
 * change *notification* still arrives when Orbit is in the background; the read is what is refused, so a
 * background change is counted and named as unreadable rather than silently dropped.
 *
 * In memory only, and deliberately: this is other applications' text, some of it a password manager's.
 * Writing it to `SharedPreferences` to survive a process death would be creating a plaintext store of
 * exactly the material Android's own restriction exists to protect, for the benefit of a list four rows
 * long.
 */
object ClipHistory {

    /** Most rows kept. Four is what fits on Home under the media card without pushing it off screen. */
    private const val KEEP = 4

    /**
     * The label `OrbitClipboard.onPacket` puts on a clip that came from the laptop
     * (`ClipData.newPlainText("Orbit", …)` / `newHtmlText("Orbit", …)`). Matching on it is how a row
     * knows its own source — there is no other channel that carries provenance to here.
     */
    private const val LAPTOP_LABEL = "Orbit"

    data class Entry(
        val text: String,
        /** Where it came from, in words for a person. Never invented — see [note]. */
        val source: String,
        val fromLaptop: Boolean,
        /** `elapsedRealtime` when this phone saw it. Monotonic, so it survives a clock change. */
        val atElapsedMs: Long,
    )

    private val _entries = MutableStateFlow<List<Entry>>(emptyList())
    val entries: StateFlow<List<Entry>> = _entries.asStateFlow()

    /** Changes seen while the read was refused. Reported as a count, because that is all it is. */
    private val _unreadable = MutableStateFlow(0)
    val unreadable: StateFlow<Int> = _unreadable.asStateFlow()

    /**
     * Record one clip.
     *
     * The source is the `ClipData` label and nothing more inferred than the one match above. An app that
     * sets no label gets "this phone" rather than a guessed app name: `ClipDescription` does not carry
     * the copying package, and resolving one from the foreground task would be a guess dressed as a fact.
     */
    private fun note(clip: ClipData?, ctx: Context) {
        val item = clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)
        val text = item?.coerceToText(ctx)?.toString()?.takeIf { it.isNotBlank() }
        if (text == null) {
            // Either an empty clipboard or a refused read; the two are indistinguishable through this
            // API (OrbitClipboard's note says why), so it is counted rather than described.
            _unreadable.value = _unreadable.value + 1
            return
        }
        val rawLabel = clip.description?.label?.toString()?.takeIf { it.isNotBlank() }
        val fromLaptop = rawLabel == LAPTOP_LABEL
        // A label is only a source if it is not the clip itself.
        //
        // The assumption here was that apps name themselves in `ClipData`'s label. Many do not: Gmail,
        // Samsung's keyboard and several browsers put **the copied text** there. The row then printed an
        // email's first line — "Dear United Schools Organisation Of India," — in the source slot beneath
        // the same line as the clip, and pushed the timestamp off the end. It read as a rendering glitch.
        //
        // So a label that the text starts with, or one long enough to be content rather than a name, is
        // treated as no label. 40 characters is generous for an app name and short for a sentence.
        val label = rawLabel?.takeUnless { l ->
            val t = l.trim()
            t.length > 40 || text.trim().startsWith(t) || t == text.trim()
        }
        val entry = Entry(
            text = text,
            source = when {
                fromLaptop -> "from the laptop"
                label != null -> label
                else -> "this phone"
            },
            fromLaptop = fromLaptop,
            atElapsedMs = SystemClock.elapsedRealtime(),
        )
        // Deduplicated on the text: the listener fires more than once for one logical copy on some OEM
        // builds (a `setPrimaryClip` that also updates the description arrives as two changes), and two
        // identical rows would read as the user having copied the same thing twice.
        val existing = _entries.value
        if (existing.firstOrNull()?.text == entry.text) return
        _entries.value = (listOf(entry) + existing.filterNot { it.text == entry.text }).take(KEEP)
        Log.i(TAG, "clip noted (${text.length} chars, ${entry.source})")
    }

    /**
     * Put a remembered row back on the clipboard.
     *
     * The one action a history row can offer that is worth having: the text is already on this phone, and
     * the useful thing is to be able to paste it again. It goes back with its own provenance preserved —
     * a laptop row is re-set with the laptop's label, so re-copying it does not launder it into a phone
     * entry, and `OrbitClipboard`'s echo guard sees the same text it last sent and stays quiet.
     */
    /**
     * Drop one entry from the history.
     *
     * Phone-local and immediate, because the history is phone-local: there is no daemon copy to tell and
     * nothing to undo against. Matched on [Entry.text] rather than on identity, for the same reason
     * [note] dedupes on it — the same text copied twice is one entry here, so removing "this text" is the
     * only removal that is well defined.
     *
     * Deliberately no confirmation. The cost of a wrong tap is one line of history that Android would
     * have dropped at [KEEP] anyway, and a dialog for that is worse than the mistake.
     */
    fun dismiss(entry: Entry) {
        _entries.value = _entries.value.filterNot { it.text == entry.text }
    }

    fun recopy(ctx: Context, entry: Entry): Boolean = runCatching {
        val cm = ctx.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        cm.setPrimaryClip(
            ClipData.newPlainText(if (entry.fromLaptop) LAPTOP_LABEL else "Orbit history", entry.text)
        )
        true
    }.getOrElse {
        Log.w(TAG, "could not re-copy: ${it.message}")
        false
    }

    /**
     * Watch the clipboard for as long as the caller is composed.
     *
     * Registered from the UI rather than from a service on purpose: the listener is only useful while
     * this app is in front (that is when the read succeeds), and a permanently registered one would be a
     * process-lifetime hold on a callback that could not read anything.
     */
    @Composable
    fun watch(): List<Entry> {
        val ctx = LocalContext.current
        val list by entries.collectAsState()
        DisposableEffect(ctx) {
            val cm = ctx.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
            val listener = ClipboardManager.OnPrimaryClipChangedListener {
                runCatching { note(cm?.primaryClip, ctx) }
                    .onFailure { Log.d(TAG, "clip read threw: ${it.message}") }
            }
            // Read once on the way in. Composition happens with the window focused, which is the only
            // moment the platform permits the read — so what is already on the clipboard gets a row
            // instead of the list starting empty every time the app is opened.
            runCatching { note(cm?.primaryClip, ctx) }
            val ok = runCatching { cm?.addPrimaryClipChangedListener(listener) }.isSuccess
            onDispose {
                if (ok) runCatching { cm?.removePrimaryClipChangedListener(listener) }
            }
        }
        return list
    }

    private const val TAG = "OrbitClipHistory"
}

/**
 * "just now" / "4m ago" / "2h ago", from a monotonic stamp.
 *
 * Coarse on purpose. The exact second a clip arrived is not information anybody needs, and a value that
 * changed every second would be a ticking number in a list — the one thing `Motion.kt` says not to draw.
 */
internal fun sinceLabel(elapsedMs: Long): String {
    val ago = (SystemClock.elapsedRealtime() - elapsedMs).coerceAtLeast(0)
    val mins = ago / 60_000
    return when {
        mins < 1 -> "just now"
        mins < 60 -> "${mins}m ago"
        else -> "${mins / 60}h ago"
    }
}
