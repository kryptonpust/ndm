package dev.ndm.android.tile

import android.annotation.SuppressLint
import android.app.PendingIntent
import android.content.Intent
import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import dev.ndm.android.MainActivity
import dev.ndm.android.NdmApp
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.work.Notifications
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.launch

/** Quick Settings: what is downloading, and "Pause all" / "Resume all". */
class DownloadsTile : TileService() {
    private var watching: Job? = null

    override fun onStartListening() {
        val ndm = NdmApp.ndm(this)
        watching?.cancel()
        watching = ndm.scope.launch {
            combine(ndm.activity.filterNotNull(), ndm.list.filterNotNull()) { a, l -> a to l.header.bulk }
                .collect { (a, bulk) ->
                    val tile = qsTile ?: return@collect
                    tile.state = if (a.active > 0u) Tile.STATE_ACTIVE else Tile.STATE_INACTIVE
                    tile.label = getString(R.string.tile_label)
                    tile.subtitle = if (a.active == 0u && bulk.resume) bulk.label else a.summary
                    tile.contentDescription = "${getString(R.string.tile_label)}, ${a.summary}"
                    tile.updateTile()
                }
        }
    }

    override fun onStopListening() {
        watching?.cancel()
    }

    override fun onClick() {
        // Not for whoever holds a locked phone.
        if (isLocked) unlockAndRun(::act) else act()
    }

    private fun act() {
        val ndm = NdmApp.ndm(this)
        val bulk = ndm.list.value?.header?.bulk
        // Nothing to pause or resume: show the app instead of doing nothing.
        if (bulk == null || bulk.disabled) return openApp()
        ndm.run { core ->
            val note = core.bulk(bulk.resume)
            if (note != null) ndm.say(note)
            if (bulk.resume) Notifications.hidePaused(this) else Notifications.offerResume(this)
        }
    }

    // The deprecated call is the only one before Android 14.
    @SuppressLint("StartActivityAndCollapseDeprecated")
    private fun openApp() {
        val open = Intent(this, MainActivity::class.java).setFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startActivityAndCollapse(PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE))
        } else {
            @Suppress("DEPRECATION")
            startActivityAndCollapse(open)
        }
    }
}
