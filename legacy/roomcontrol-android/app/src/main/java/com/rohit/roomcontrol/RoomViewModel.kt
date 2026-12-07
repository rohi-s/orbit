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

/** Immutable snapshot the UI renders from. */
data class UiState(
    val host: String = DEFAULT_HOST,
    val status: Status? = null,
    val alarms: List<Alarm> = emptyList(),
    val loading: Boolean = true,
    val error: String? = null,
    /** Slots edited locally but not yet pushed to the device. */
    val dirty: Set<Int> = emptySet(),
    /** Consecutive failed polls. A single timeout on a jittery link is not "offline". */
    val failures: Int = 0
) {
    val online: Boolean get() = failures < 3 && status != null

    /** Configured slots, earliest first. Local edits are already merged into [alarms]. */
    val visibleAlarms: List<Alarm> get() = alarms.filter { it.inUse }.sortedBy { it.minuteOfDay }
    val freeSlot: Alarm? get() = alarms.firstOrNull { !it.inUse }
}

private const val DEFAULT_HOST = "192.168.1.20"
private const val PREFS = "roomcontrol"
private const val KEY_HOST = "host"

class RoomViewModel(app: Application) : AndroidViewModel(app) {

    private val prefs = app.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    private val api = Api(prefs.getString(KEY_HOST, DEFAULT_HOST) ?: DEFAULT_HOST)

    private val _ui = MutableStateFlow(UiState(host = api.host))
    val ui: StateFlow<UiState> = _ui.asStateFlow()

    private val _toast = MutableStateFlow<Toast?>(null)
    val toast: StateFlow<Toast?> = _toast.asStateFlow()

    private var poller: Job? = null

    init { startPolling() }

    fun setHost(host: String) {
        val clean = host.trim().removePrefix("http://").removeSuffix("/")
        if (clean.isEmpty()) return
        api.host = clean
        prefs.edit().putString(KEY_HOST, clean).apply()
        _ui.update {
            it.copy(host = clean, status = null, alarms = emptyList(), loading = true, dirty = emptySet(), failures = 0)
        }
        startPolling()
    }

    /** Polls status continuously; alarms only reload when nothing is being edited. */
    private fun startPolling() {
        poller?.cancel()
        poller = viewModelScope.launch {
            while (true) {
                refresh(silent = true)
                delay(5_000)
            }
        }
    }

    fun refresh(silent: Boolean = false) {
        viewModelScope.launch {
            if (!silent) _ui.update { it.copy(loading = true) }
            try {
                val st = api.status()
                // Never clobber slots the user is mid-edit on.
                val current = _ui.value
                val alarms = if (current.dirty.isEmpty() || current.alarms.isEmpty()) {
                    api.alarms()
                } else {
                    current.alarms
                }
                _ui.update { it.copy(status = st, alarms = alarms, loading = false, error = null, failures = 0) }
            } catch (e: Exception) {
                // Keep the last good snapshot on screen and just count the miss, so a
                // transient timeout does not blank the UI or flash "offline".
                _ui.update { it.copy(loading = false, error = e.message ?: "unreachable", failures = it.failures + 1) }
            }
        }
    }

    // ---- fire-and-forget commands -----------------------------------------

    private fun send(path: String, label: String) {
        viewModelScope.launch {
            try {
                api.command(path)
                _toast.value = Toast(label)
                delay(250)
                refresh(silent = true)
            } catch (e: Exception) {
                _toast.value = Toast("Failed: ${e.message}", isError = true)
            }
        }
    }

    fun toggleRelay(n: Int, name: String) = send("/toggleRelay?relay=$n", "$name toggled")
    fun fanSpeed(s: Int) = send("/changeSpeed?speed=$s", if (s == 0) "Fan off" else "Fan speed $s")
    fun dim(mode: Int) = send("/dim?mode=$mode", listOf("Dimmed everything", "Dimmed lights", "Undimmed")[mode])
    fun acButton(i: Int) = send("/ACcontrol?button=$i", "AC: ${AC_BUTTONS[i]}")
    fun wakePc() = send("/wakeSystem", "Wake-on-LAN sent")

    fun setStagger(ds: Int) {
        viewModelScope.launch {
            try {
                api.setStagger(ds)
                _toast.value = Toast("Gap set to ${ds / 10f}s")
                refresh(silent = true)
            } catch (e: Exception) { _toast.value = Toast("Failed: ${e.message}", isError = true) }
        }
    }

    // ---- schedule editing -------------------------------------------------

    /** Local-only edit. Marks the slot dirty so polling won't overwrite it. */
    fun editAlarm(updated: Alarm) {
        _ui.update { s ->
            s.copy(
                alarms = s.alarms.map { if (it.id == updated.id) updated else it },
                dirty = s.dirty + updated.id
            )
        }
    }

    fun addAlarm(): Int? {
        val free = _ui.value.freeSlot ?: run {
            _toast.value = Toast("All 10 slots in use", isError = true)
            return null
        }
        val seeded = free.copy(en = 1, h = 7, m = 0, d = 127, ot = 0, a = listOf(1))
        editAlarm(seeded)
        return seeded.id
    }

    fun saveAlarm(id: Int) {
        val a = _ui.value.alarms.firstOrNull { it.id == id } ?: return
        viewModelScope.launch {
            try {
                api.saveAlarm(a)
                _ui.update { it.copy(dirty = it.dirty - id) }
                _toast.value = Toast("Schedule saved")
                reloadAlarms()
            } catch (e: Exception) { _toast.value = Toast("Save failed: ${e.message}", isError = true) }
        }
    }

    fun deleteAlarm(id: Int) {
        viewModelScope.launch {
            try {
                api.deleteAlarm(id)
                _ui.update { it.copy(dirty = it.dirty - id) }
                _toast.value = Toast("Schedule deleted")
                reloadAlarms()
            } catch (e: Exception) { _toast.value = Toast("Delete failed: ${e.message}", isError = true) }
        }
    }

    fun clearAllAlarms() {
        viewModelScope.launch {
            try {
                api.clearAllAlarms()
                _ui.update { it.copy(dirty = emptySet()) }
                _toast.value = Toast("All schedules cleared")
                reloadAlarms()
            } catch (e: Exception) { _toast.value = Toast("Failed: ${e.message}", isError = true) }
        }
    }

    private suspend fun reloadAlarms() {
        try {
            val list = api.alarms()
            _ui.update { it.copy(alarms = list) }
        } catch (_: Exception) { /* next poll will pick it up */ }
    }

    fun consumeToast() { _toast.value = null }
}
