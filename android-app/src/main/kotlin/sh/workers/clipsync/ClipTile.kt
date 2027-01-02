package sh.workers.clipsync

import android.annotation.SuppressLint
import android.app.PendingIntent
import android.content.Intent
import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** The system decides how wide the tile is; on a wide one it also shows the subtitle. */
class ClipTile : TileService() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)
    private var updates: Job? = null

    override fun onStartListening() {
        updates?.cancel()
        updates = scope.launch {
            while (true) {
                show(Agent.request("/status"))
                delay(1500)
            }
        }
    }

    override fun onStopListening() {
        updates?.cancel()
    }

    override fun onDestroy() {
        scope.cancel()
    }

    private fun show(status: Status?) {
        val tile = qsTile ?: return
        tile.state = if (status != null && !status.paused && status.online.isNotEmpty()) {
            Tile.STATE_ACTIVE
        } else {
            Tile.STATE_INACTIVE
        }
        tile.label = "ClipSync"
        tile.subtitle = summary(status)
        tile.updateTile()
    }

    override fun onClick() {
        if (isLocked) unlockAndRun(::open) else open()
    }

    @SuppressLint("StartActivityAndCollapseDeprecated")
    private fun open() {
        val intent = Intent(this, SheetActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (Build.VERSION.SDK_INT >= 34) {
            startActivityAndCollapse(PendingIntent.getActivity(this, 0, intent, PendingIntent.FLAG_IMMUTABLE))
        } else {
            @Suppress("DEPRECATION")
            startActivityAndCollapse(intent)
        }
    }
}

fun summary(status: Status?): String = when {
    status == null -> "Не запущен"
    status.paused -> "На паузе"
    status.online.size == 1 -> status.online[0].name
    status.online.isNotEmpty() -> "Компьютеров: ${status.online.size}"
    status.computers.isEmpty() -> "Нет компьютеров"
    else -> "Ищу компьютер"
}
