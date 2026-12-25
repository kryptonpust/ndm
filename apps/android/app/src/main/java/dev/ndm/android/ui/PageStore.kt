package dev.ndm.android.ui

import android.annotation.SuppressLint
import android.app.Application
import android.content.Context
import android.webkit.ConsoleMessage
import android.webkit.CookieManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.ServiceWorkerClient
import android.webkit.ServiceWorkerController
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.webkit.ProfileStore
import androidx.webkit.WebStorageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import java.io.ByteArrayInputStream
import java.io.File
import java.util.UUID
import kotlin.coroutines.resume
import kotlinx.coroutines.Job
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull

private const val PROFILE = "pages"
private const val AGAIN_MS = 500L
private const val CALLBACK_MS = 5_000L
private const val SITE_MS = 2_000L

/**
 * Whether this phone's web view can keep the pages' storage apart from the default one that the
 * ad library uses. Where it cannot, no ad runs while a page is kept.
 */
internal val pagesApart: Boolean
    get() = WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)

/**
 * Where one page's cookies and storage are, and how they are erased. Each page has a profile of
 * its own, so nothing of an earlier one is within its reach, also while that is still being
 * erased. All of this on the main thread. None of it before [PageTraces.wipe].
 */
internal class PageStore(private val app: Application) {
    private val profile = if (pagesApart) "$PROFILE-${UUID.randomUUID()}" else null

    /** The profile folders that were there before this page's. */
    private var earlier = emptySet<File>()

    val cookies: CookieManager
        get() = if (profile != null && WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)) {
            ProfileStore.getInstance().getOrCreateProfile(profile).cookieManager
        } else {
            CookieManager.getInstance()
        }

    private val storage: WebStorage
        get() = if (profile != null && WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)) {
            ProfileStore.getInstance().getOrCreateProfile(profile).webStorage
        } else {
            WebStorage.getInstance()
        }

    val workers: ServiceWorkerController
        get() = if (profile != null && WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)) {
            ProfileStore.getInstance().getOrCreateProfile(profile).serviceWorkerController
        } else {
            ServiceWorkerController.getInstance()
        }

    /** Before the first view. */
    fun prepare() {
        if (profile != null && WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)) {
            val store = ProfileStore.getInstance()
            // Those of pages of an earlier run. One that was used in this run cannot be
            // deleted: its folder goes when the app next starts.
            for (name in store.allProfileNames) {
                if (name.startsWith(PROFILE)) runCatching { store.deleteProfile(name) }.onFailure { }
            }
            earlier = profileFolders(app.dataDir, own = true).toSet()
        } else {
            PageTraces.sharedInUse()
        }
    }

    /** Before anything else touches [view]. */
    fun bind(view: WebView) {
        if (profile != null && WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)) {
            WebViewCompat.setProfile(view, profile)
        }
    }

    /** Erases what the web view lets be erased, and waits until it says it has. */
    suspend fun wipe() {
        if (WebViewFeature.isFeatureSupported(WebViewFeature.DELETE_BROWSING_DATA)) {
            // Also the cache, service workers and what they stored.
            suspendCancellableCoroutine { waiting ->
                WebStorageCompat.deleteBrowsingData(storage) { if (waiting.isActive) waiting.resume(Unit) }
            }
        }
        storage.deleteAllData()
        val cookies = cookies
        suspendCancellableCoroutine { waiting -> cookies.removeAllCookies { if (waiting.isActive) waiting.resume(Unit) } }
        cookies.flush()
    }

    /** After the page's view is gone. [sites]: the origins it was on. */
    fun erase(sites: List<String>, cacheCleared: Boolean) {
        erasing = scope.launch {
            val all = WebViewFeature.isFeatureSupported(WebViewFeature.DELETE_BROWSING_DATA)
            // The view was lost with its process, and the cache has no other way out.
            if (!all && !cacheCleared) {
                val view = emptyView()
                view.clearCache(true)
                view.destroy()
            }
            if (!all && sites.isNotEmpty()) {
                // A worker stays for as long as the page it served; the view takes a moment to go.
                delay(AGAIN_MS)
                sites.forEach { clearSite(it) }
            }
            withTimeoutOrNull(CALLBACK_MS) { wipe() }
            forgetVisits(app)
            val shared = profile == null
            val folders = profileFolders(app.dataDir, own = !shared).filter { it !in earlier }
            // The ad library's journals are not for this to write to.
            if (!shared || !Ads.running) PageTraces.blankLater(folders, shared)
            // Once more for what was still being written, unless another page has the storage now.
            scope.launch {
                delay(AGAIN_MS)
                if (!shared || Browser.page == null) wipe()
                forgetVisits(app)
            }
        }
    }

    private fun emptyView(): WebView {
        val view = WebView(app)
        bind(view)
        secure(view, this)
        view.webViewClient = object : WebViewClient() {
            override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail) = true
        }
        view.webChromeClient = object : WebChromeClient() {
            override fun onConsoleMessage(message: ConsoleMessage) = true
        }
        return view
    }

    /**
     * For a web view without [WebStorageCompat.deleteBrowsingData], whose own calls leave
     * service workers and their caches: an empty document at the site's address removes them.
     * NDM answers for the site, so nothing is sent to it. A document made from a string would
     * not do, as it may not ask for the workers.
     */
    private suspend fun clearSite(origin: String) {
        val view = emptyView()
        view.settings.blockNetworkLoads = true
        view.webViewClient = object : WebViewClient() {
            override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest) = blankPage()

            override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail) = true
        }
        // A site's worker may ask for the page in the view's place.
        workers.setServiceWorkerClient(
            object : ServiceWorkerClient() {
                override fun shouldInterceptRequest(request: WebResourceRequest) = blankPage()
            },
        )
        view.loadUrl("$origin/.ndm-clear")
        withTimeoutOrNull(SITE_MS) {
            while (view.ask("document.readyState") != "\"complete\"" || view.ask("location.origin") != "\"$origin\"") delay(50)
            view.evaluateJavascript(CLEAR_SITE, null)
            while (view.ask("window.ndmCleared === true") != "true") delay(50)
        }
        workers.setServiceWorkerClient(null)
        view.destroy()
    }

    private fun blankPage() =
        WebResourceResponse("text/html", "utf-8", ByteArrayInputStream("<!DOCTYPE html><title>-</title>".toByteArray()))

    private suspend fun WebView.ask(script: String): String? =
        suspendCancellableCoroutine { waiting -> evaluateJavascript(script) { if (waiting.isActive) waiting.resume(it) } }

    companion object {
        private val scope = MainScope()

        /** The last closed page's erasing, which the next page waits for. */
        var erasing: Job? = null
            private set
    }
}

/**
 * The web view counts the sites it was on, and for that keeps a number made from each one's
 * address. The number does not give the address away, but it would tell somebody who knows a
 * site whether it was opened.
 */
// Written at once: the process may end right after a page is closed.
@SuppressLint("ApplySharedPref")
internal fun forgetVisits(context: Context) {
    context.getSharedPreferences("AwOriginVisitLoggerPrefs", Context.MODE_PRIVATE).edit().clear().commit()
}

private const val CLEAR_SITE = """(function () {
  var all = [];
  function add(make) { try { all.push(make().catch(function () {})); } catch (e) {} }
  try { localStorage.clear(); } catch (e) {}
  add(function () {
    return navigator.serviceWorker.getRegistrations().then(function (found) {
      return Promise.all(found.map(function (w) { return w.unregister(); }));
    });
  });
  add(function () {
    return caches.keys().then(function (names) {
      return Promise.all(names.map(function (n) { return caches.delete(n); }));
    });
  });
  add(function () {
    return indexedDB.databases().then(function (found) {
      found.forEach(function (d) { indexedDB.deleteDatabase(d.name); });
    });
  });
  Promise.all(all).then(function () { window.ndmCleared = true; });
})()"""
