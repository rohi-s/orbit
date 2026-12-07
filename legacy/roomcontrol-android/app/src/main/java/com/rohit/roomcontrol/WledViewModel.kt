package com.rohit.roomcontrol

import android.app.Application
import android.content.Context
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.rohit.roomcontrol.ui.Toast
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class WledUi(
    val host: String = DEFAULT_WLED_HOST,
    val info: WledInfo? = null,
    val state: WledState? = null,
    val effects: List<String> = emptyList(),
    val palettes: List<String> = emptyList(),
    val failures: Int = 0,
    val error: String? = null
) {
    val online: Boolean get() = failures < 3 && state != null
}

private const val DEFAULT_WLED_HOST = "192.168.1.30"
private const val PREFS = "roomcontrol"
private const val KEY_WLED = "wled_host"

class WledViewModel(app: Application) : AndroidViewModel(app) {

    private val prefs = app.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    private val api = WledApi(prefs.getString(KEY_WLED, DEFAULT_WLED_HOST) ?: DEFAULT_WLED_HOST)

    private val _ui = MutableStateFlow(WledUi(host = api.host))
    val ui: StateFlow<WledUi> = _ui.asStateFlow()

    private val _toast = MutableStateFlow<Toast?>(null)
    val toast: StateFlow<Toast?> = _toast.asStateFlow()

    /** Local edits win for a moment, so polling cannot yank a slider back. */
    private var localEditUntil = 0L
    private var poller: Job? = null

    init { start() }

    fun setHost(host: String) {
        val clean = host.trim().removePrefix("http://").removeSuffix("/")
        if (clean.isEmpty()) return
        api.host = clean
        prefs.edit().putString(KEY_WLED, clean).apply()
        _ui.update { WledUi(host = clean) }
        start()
    }

    private fun start() {
        poller?.cancel()
        poller = viewModelScope.launch {
            // Effect and palette names are static per firmware — fetch once.
            try {
                val info = api.info()
                val eff = api.effects()
                val pal = api.palettes()
                _ui.update { it.copy(info = info, effects = eff, palettes = pal) }
            } catch (_: Exception) { /* retried on next poll cycle below */ }

            while (true) {
                poll()
                delay(5_000)
            }
        }
    }

    private suspend fun poll() {
        if (System.currentTimeMillis() < localEditUntil) return
        try {
            val st = api.state()
            // info must be re-read every cycle: live/lm/lip change as HyperHDR starts
            // and stops streaming. Effect and palette names are static, so fetch once.
            val info = api.info()
            if (_ui.value.effects.isEmpty()) {
                runCatching {
                    val eff = api.effects(); val pal = api.palettes()
                    _ui.update { it.copy(effects = eff, palettes = pal) }
                }
            }
            _ui.update { it.copy(state = st, info = info, failures = 0, error = null) }
        } catch (e: Exception) {
            android.util.Log.w("WLED", "poll failed", e)
            _ui.update { it.copy(failures = it.failures + 1, error = "${e::class.simpleName}: ${e.message}") }
        }
    }

    /** Take control back from (or hand it back to) a realtime source such as HyperHDR. */
    fun setLiveOverride(takeControl: Boolean) {
        val mode = if (takeControl) 1 else 0
        localEditUntil = System.currentTimeMillis() + 1_500
        _ui.value.state?.let { cur -> _ui.update { it.copy(state = cur.copy(lor = mode)) } }
        viewModelScope.launch {
            try {
                api.setLiveOverride(mode)
                _toast.value = Toast(if (takeControl) "Ignoring live data" else "Live data allowed")
                delay(400); localEditUntil = 0; poll()
            } catch (e: Exception) {
                _toast.value = Toast("WLED: ${e.message}", isError = true)
                localEditUntil = 0
            }
        }
    }

    fun refresh() = viewModelScope.launch { localEditUntil = 0; poll() }

    /** Applies an optimistic local state, then pushes it. */
    private fun act(optimistic: (WledState) -> WledState, label: String, call: suspend () -> Unit) {
        localEditUntil = System.currentTimeMillis() + 1_500
        _ui.value.state?.let { cur -> _ui.update { it.copy(state = optimistic(cur)) } }
        viewModelScope.launch {
            try {
                call()
                _toast.value = Toast(label)
                delay(400)
                localEditUntil = 0
                poll()
            } catch (e: Exception) {
                _toast.value = Toast("WLED: ${e.message}", isError = true)
                localEditUntil = 0
            }
        }
    }

    fun togglePower() {
        val on = _ui.value.state?.on ?: false
        act({ it.copy(on = !on) }, if (on) "LEDs off" else "LEDs on") { api.setPower(!on) }
    }

    fun setBrightness(bri: Int) =
        act({ it.copy(bri = bri, on = true) }, "Brightness $bri") { api.setBrightness(bri) }

    fun setEffect(fx: Int) {
        val name = _ui.value.effects.getOrElse(fx) { "Effect $fx" }
        act({ it.copy(seg = listOf(it.seg0.copy(fx = fx))) }, name) { api.setEffect(fx) }
    }

    fun setPalette(pal: Int) {
        val name = _ui.value.palettes.getOrElse(pal) { "Palette $pal" }
        act({ it.copy(seg = listOf(it.seg0.copy(pal = pal))) }, name) { api.setPalette(pal) }
    }

    fun setSpeed(sx: Int) = act({ it.copy(seg = listOf(it.seg0.copy(sx = sx))) }, "Speed $sx") { api.setSpeed(sx) }
    fun setIntensity(ix: Int) = act({ it.copy(seg = listOf(it.seg0.copy(ix = ix))) }, "Intensity $ix") { api.setIntensity(ix) }

    fun setColor(name: String, rgb: Triple<Int, Int, Int>) =
        act({ it.copy(on = true, seg = listOf(it.seg0.copy(col = listOf(listOf(rgb.first, rgb.second, rgb.third))))) }, name) {
            api.setColor(rgb.first, rgb.second, rgb.third)
        }

    fun consumeToast() { _toast.value = null }
}
