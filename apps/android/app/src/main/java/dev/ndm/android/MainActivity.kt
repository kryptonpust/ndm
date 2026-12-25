package dev.ndm.android

import android.Manifest
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.core.content.IntentCompat
import dev.ndm.android.ui.AddStart
import dev.ndm.android.ui.App
import dev.ndm.android.ui.Browser
import dev.ndm.android.ui.Sheets
import dev.ndm.android.work.Availability
import dev.ndm.android.work.Heat
import dev.ndm.android.work.Notifications
import dev.ndm.android.work.ProgressOverlay
import dev.ndm.android.work.Transfers
import dev.ndm.core.linkIn

class MainActivity : ComponentActivity() {
    private val ndm get() = NdmApp.ndm(this)
    private val sheets by viewModels<Sheets>()

    private val askPermission = registerForActivityResult(ActivityResultContracts.RequestPermission()) {
        ndm.onChanged()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        // Before any web view can be made. A fresh start has no page: one that is still
        // there was left by a window the system destroyed before the app was closed.
        Browser.created(this, fresh = savedInstanceState == null)
        // Turning the phone must not open the sheet for the same link again.
        if (savedInstanceState == null) take(intent)
        setContent { App(ndm, sheets, onSheetClosed = ::askOnce, askNotifications = ::askNotifications) }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        take(intent)
    }

    override fun onStart() {
        super.onStart()
        ndm.visible.value = true
        Browser.returned(this)
        // The person is here: whatever the system stopped may go on.
        ndm.run {
            // Without a network it would only use up the engine's patience; it goes on when
            // the network is back (see Ndm.watchNetwork).
            if (ndm.isOnline() && Heat.allows(ndm)) it.resume()
            it.refreshConditions()
        }
        // Refused after a reboot, or killed since: now it may start.
        Availability.ensure(this)
    }

    override fun onPause() {
        Transfers.leaving(this)
        super.onPause()
    }

    override fun onResume() {
        super.onResume()
        Background.returned(this)
        ProgressOverlay.returned(this)
    }

    override fun onStop() {
        // Turning the phone is not leaving.
        if (!isChangingConfigurations) {
            Background.left(this, ndm)
            Browser.left(this)
        }
        ndm.visible.value = false
        super.onStop()
    }

    override fun onDestroy() {
        // Closed, not merely made anew: the browser's page goes with the app's window.
        Browser.destroyed(this, forGood = isFinishing)
        super.onDestroy()
    }

    /** What another app sent. One that sends nonsense must not end the running downloads. */
    private fun take(intent: Intent) {
        val start = runCatching { asked(intent) }.getOrNull()
        if (start != null) sheets.open(start)
    }

    private fun asked(intent: Intent): AddStart? =
        when (intent.action) {
            Intent.ACTION_SEND -> {
                val file = IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
                val text = intent.getStringExtra(Intent.EXTRA_TEXT).orEmpty()
                val link = linkIn(text)
                when {
                    file != null -> torrent(file)
                    link != null -> AddStart.of(link)
                    // Not a link: show what came, with the form's own words about it.
                    else -> AddStart.Link(text.take(500))
                }
            }
            Intent.ACTION_VIEW -> {
                val data = intent.data
                when (data?.scheme) {
                    "magnet" -> AddStart.Link(intent.dataString.orEmpty())
                    "https" -> AddStart.of(intent.dataString.orEmpty(), intent.type)
                    null -> null
                    else -> torrent(data)
                }
            }
            else -> null
        }

    /** Only a file another app offers: any other address could be one of NDM's own files. */
    private fun torrent(file: Uri): AddStart? =
        if (file.scheme == "content") AddStart.Torrent(file) else null

    /** After the first download was added: now it is clear what the notifications are for. */
    private fun askOnce() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU || Notifications.allowed(this)) return
        val prefs = getSharedPreferences("app", MODE_PRIVATE)
        if (prefs.getBoolean(ASKED, false)) return
        prefs.edit().putBoolean(ASKED, true).apply()
        askPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
    }

    private fun askNotifications() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            shouldShowRequestPermissionRationale(Manifest.permission.POST_NOTIFICATIONS)
        ) {
            askPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
        } else {
            // Refused for good, or switched off: only the system's own page can change it.
            startActivity(
                Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, packageName),
            )
        }
    }

    private companion object {
        const val ASKED = "asked-notifications"
    }
}
