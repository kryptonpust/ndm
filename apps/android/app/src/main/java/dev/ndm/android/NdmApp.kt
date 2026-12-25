package dev.ndm.android

import android.app.Application
import android.content.Context
import android.util.Log
import dev.ndm.android.ui.Browser
import dev.ndm.android.ui.PageTraces
import dev.ndm.android.work.Availability
import dev.ndm.android.work.CloseWhenDone
import dev.ndm.android.work.Notifications
import dev.ndm.android.work.ProgressOverlay
import dev.ndm.android.work.Transfers
import kotlin.concurrent.thread

/** The process: one [Ndm], and [Transfers] watching it to keep the process alive while needed. */
class NdmApp : Application() {
    lateinit var ndm: Ndm
        private set

    override fun onCreate() {
        super.onCreate()
        ndm = Ndm(this)
        Notifications.createChannels(this)
        Transfers.watch(this, ndm)
        Availability.watch(this, ndm)
        Background.watch(this, ndm)
        CloseWhenDone.watch(this, ndm)
        ProgressOverlay.watch(this, ndm)
        ndm.start()
        Browser.attach(this)
        // What a page view left behind when the app was killed. Before any page is opened.
        thread(name = "page-traces") { PageTraces.wipe(this) }
    }

    // Android's web view (seen with version 145) ends the process, and with it the downloads,
    // when it hears this while it holds a page. It hears it through the app, so not from here.
    override fun onTrimMemory(level: Int) {
        if (level != TRIM_MEMORY_BACKGROUND || !Browser.holdsView) super.onTrimMemory(level)
    }

    companion object {
        const val TAG = "ndm"

        fun ndm(context: Context): Ndm = (context.applicationContext as NdmApp).ndm
    }
}

/** The JNI entry of `ndm-ffi` that UniFFI cannot express. */
object Native {
    init {
        System.loadLibrary("ndm_ffi")
    }

    /** Gives the TLS verifier access to the phone's trust store. */
    @JvmStatic
    external fun init(context: Context)

    fun prepare(context: Context) {
        init(context.applicationContext)
        Log.i(NdmApp.TAG, "native code loaded")
    }
}
