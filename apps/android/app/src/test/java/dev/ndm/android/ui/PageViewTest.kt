package dev.ndm.android.ui

import java.io.File
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class PageViewTest {
    @Test
    fun `the host shown is the one that is asked`() {
        assertEquals("evil.example", hostShown("https://good.com@evil.example/path"))
        assertEquals("evil.example", hostShown("https://a@b@evil.example"))
        assertEquals("example.com:8443", hostShown("HTTPS://Example.COM:8443/x?y"))
        assertEquals("[::1]:80", hostShown("http://[::1]:80/"))
        assertEquals("evil.example", hostShown("https://evil.example?u=@good.com"))
        assertEquals("evil.example", hostShown("https://evil.example\\@good.com"))
        assertEquals("a_b.example", hostShown("https://a_b.example/|{ }"))
        assertEquals("", hostShown("file:///etc/passwd"))
        assertEquals("", hostShown("nonsense"))
    }

    @Test
    fun `a referer has no fragment and no password`() {
        assertEquals("https://a.example/p?q=1", referer("https://me:secret@a.example/p?q=1#part"))
        assertEquals("http://a.example/x@y", referer("http://a.example/x@y"))
        assertNull(referer("about:blank"))
        assertNull(referer("https:///x"))
    }

    @Test
    fun `only the web loads and magnets are taken`() {
        assertEquals(LinkKind.LOAD, linkKind("HTTPS://a.example", true))
        assertEquals(LinkKind.MAGNET, linkKind("magnet:?xt=urn:btih:1", true))
        for (url in listOf("intent://x#Intent;end", "market://x", "mailto:a@b", "tel:1", "javascript:alert(1)", "file:///a", "data:text/html,x")) {
            assertEquals(url, LinkKind.IGNORE, linkKind(url, true))
        }
        assertEquals(LinkKind.LOAD, linkKind("data:text/html,x", false))
        assertEquals(LinkKind.IGNORE, linkKind("intent://x", false))
    }

    @Test
    fun `what evaluateJavascript hands over is read back`() {
        assertEquals("<a href=\"x\">\n\t\\/</a>", decodeJsString("\"\\u003Ca href=\\\"x\\\">\\n\\t\\\\/\\u003C/a>\""))
        assertEquals("\uD83D\uDE00é", decodeJsString("\"\\uD83D\\uDE00é\""))
        assertEquals("", decodeJsString("\"\""))
        for (bad in listOf(null, "null", "\"", "\"a", "\"\\\"", "\"\\u12\"", "\"\\uzzzz\"", "\"\\q\"")) {
            assertNull(bad, decodeJsString(bad))
        }
    }

    @Test
    fun `names that say nothing are left out`() {
        assertTrue(isUselessName("downloadfile.zip", "https://a.example/", null))
        assertTrue(isUselessName("get.bin", "https://a.example/get", null))
        assertTrue(isUselessName("download.php", "https://a.example/download.php", null))
        assertFalse(isUselessName("firmware.bin", "https://a.example/firmware.bin", null))
        assertFalse(isUselessName("a.bin", "https://a.example/get", "attachment; filename=a.bin"))
        assertFalse(isUselessName("report.pdf", "https://a.example/report.pdf", null))
    }

    @Test
    fun `a site that sends back to http is found out`() {
        val safe = "https://site.example/"
        assertFalse(sendsBack(null, 0, safe, 100, byPerson = false))
        assertTrue(sendsBack(safe, 100, safe, 200, byPerson = false))
        assertFalse(sendsBack(safe, 100, safe, 200, byPerson = true))
        assertFalse(sendsBack(safe, 100, safe, 100_000, byPerson = false))
        assertFalse(sendsBack(safe, 100, "https://other.example/", 200, byPerson = false))
    }

    @Test
    fun `an origin has no path and no password`() {
        assertEquals("https://site.example:8443", originOf("https://user:pw@site.example:8443/a?b#c"))
        assertEquals(null, originOf("magnet:?x"))
    }

    @Test
    fun `one tap is one download`() {
        assertTrue(isRepeat("u", 5000, "u", 5999))
        assertFalse(isRepeat("u", 5000, "u", 6000))
        assertFalse(isRepeat("u", 5000, "v", 5001))
        assertFalse(isRepeat(null, 0, "u", 10))
    }

    @Test
    fun `one document with and without a fragment`() {
        assertTrue(sameDocument("https://a.example/", "https://a.example#x"))
        assertFalse(sameDocument("https://a.example/x", "https://a.example/y"))
        assertFalse(sameDocument("https://a.example/", null))
    }

    @Test
    fun `a video is known by the end of its path`() {
        for (url in listOf("https://a.example/x.mp4", "HTTP://A.EXAMPLE/X.MKV?sig=1#t", "https://u:p@a.example/d/x.3gp")) {
            assertEquals(url, VideoKind.FILE, videoKind(url))
        }
        assertEquals(VideoKind.HLS, videoKind("https://a.example/v/Master.M3U8?t=a.mp4"))
        assertEquals(VideoKind.DASH, videoKind("https://a.example/v.mpd"))
        for (url in listOf("https://a.mov", "https://a.example/?f=x.mp4", "https://a.example/x.ts", "blob:https://a.example/x.mp4", "https://a.example/x.mp3")) {
            assertNull(url, videoKind(url))
        }
    }

    @Test
    fun `pieces of a video are not videos`() {
        for (name in listOf("seg1.mp4", "SEG-2.MP4", "v_chunk_10.m4v", "frag(3).mp4", "init.mp4", "segment5.mp4", "x-init-v1.mp4", "a.m4s", "0.ts")) {
            assertTrue(name, isPiece("https://a.example/v/$name?x=1"))
        }
        for (name in listOf("initial.mp4", "segovia.mp4", "fragile.mp4", "msg1.mp4", "clip.mp4")) {
            assertFalse(name, isPiece("https://a.example/seg-1/$name"))
        }
    }

    @Test
    fun `YouTube is matched by whole host labels`() {
        for (url in listOf(
            "https://youtube.com/watch", "https://M.YouTube.COM:443/", "https://youtu.be/x", "https://www.youtube-nocookie.com/embed/x",
            "https://r1---sn.googlevideo.com/videoplayback", "https://i.ytimg.com/a.webm", "https://me@youtube.com./",
        )) {
            assertTrue(url, isYouTube(url))
        }
        for (url in listOf("https://notyoutube.com/", "https://youtube.com.evil.example/", "https://youtube.com@evil.example/", "https://a.example/youtube.com", "https://a.example/?u=https://youtu.be")) {
            assertFalse(url, isYouTube(url))
        }
    }

    @Test
    fun `a player's address may have no ending`() {
        assertEquals(VideoKind.FILE, sourceKind("https://a.example/get?id=1", "VIDEO", ""))
        assertEquals(VideoKind.FILE, sourceKind("https://a.example/get.php?id=1", "VIDEO", "video/mp4"))
        assertEquals(VideoKind.HLS, sourceKind("https://a.example/live", "VIDEO", "application/x-mpegURL"))
        assertEquals(VideoKind.DASH, sourceKind("https://a.example/live", "VIDEO", "application/dash+xml"))
        assertNull(sourceKind("https://a.example/get", "AUDIO", ""))
        assertNull(sourceKind("blob:https://a.example/1", "VIDEO", ""))
        assertNull(sourceKind("https://a.example/seg1.mp4", "VIDEO", ""))
    }

    @Test
    fun `a video is named after its address or its page`() {
        assertEquals("My film.mp4", videoName("https://a.example/My%20film.mp4?x", "Page"))
        assertEquals("a+b.mp4", videoName("https://a.example/a+b.mp4", null))
        assertEquals("A  B.mp4", videoName("https://u:p@a.example/video.mp4", "A: B"))
        assertEquals("Page", videoName("https://a.example/v/INDEX.m3u8", "Page"))
        assertEquals("index", videoName("https://a.example/v/index.m3u8", "a.example/v/"))
        assertEquals("a.example", videoName("https://a.example/", null))
        assertEquals("100%.mp4", videoName("https://a.example/100%.mp4", null))
        assertEquals("a b.mp4", videoName("https://a.example/a%2Fb.mp4", null))
        assertEquals("xgpj.mp4", videoName("https://a.example/x%E2%80%AEgpj.mp4", null).replace(" ", ""))
    }

    @Test
    fun `one entry per file and master playlists stand for their sizes`() {
        fun file(url: String) = Video(url, VideoKind.FILE, null)
        fun hls(url: String) = Video(url, VideoKind.HLS, null)
        val old = file("https://a.example/x.mp4?t=1")
        val new = file("https://a.example/x.mp4?t=2")
        assertEquals(listOf(new), addVideo(listOf(old), new))
        val master = hls("https://a.example/v/master.m3u8")
        assertEquals(listOf(master), addVideo(listOf(master), hls("https://a.example/v/720/index.m3u8")))
        assertEquals(2, addVideo(listOf(master), hls("https://a.example/w/index.m3u8")).size)
        assertEquals(2, addVideo(listOf(hls("https://a.example/v/one.m3u8")), hls("https://a.example/v/two.m3u8")).size)
        var all = emptyList<Video>()
        for (i in 1..40) all = addVideo(all, file("https://a.example/$i.mp4"))
        assertEquals(30, all.size)
        assertEquals("https://a.example/40.mp4", all.last().url)
    }

    @Test
    fun `the main video is told from ads and previews`() {
        val page = "https://www.site.example/view.php?v=1"
        fun file(url: String, seconds: Int = 0, loops: Boolean = false, elsewhere: Boolean = false) =
            Video(url, VideoKind.FILE, null, seconds, loops, elsewhere)
        val main = Video("https://m.cdn.example/v/master.m3u8", VideoKind.HLS, null)
        val ads = listOf(
            file("https://ads.example/1_video.mp4", elsewhere = true),
            file("https://cdn.example/mp4_720.mp4"),
            file("https://cdn.example/preview.mp4", seconds = 9, loops = true),
        )
        // Whenever it came.
        assertEquals(main, mainVideo(ads + main))
        assertEquals(main, mainVideo(listOf(main) + ads))
        assertEquals(main, likelyFirst(ads + main).first())
        // An ordinary file, by its length.
        val long = file("https://cdn.example/film.mp4", seconds = 1018)
        assertEquals(long, mainVideo(ads + long))
        // Played by a frame of another site, among ads.
        val framed = main.copy(elsewhere = true)
        assertEquals(framed, mainVideo(ads + framed))
        // Alike: not guessed.
        assertEquals(null, mainVideo(listOf(file("https://a.example/1.mp4"), file("https://a.example/2.mp4"))))
        assertEquals(null, mainVideo(listOf(long, long.copy(url = "https://cdn.example/other.mp4"))))
        assertEquals(ads[1], mainVideo(listOf(ads[1])))
        // Many ads do not push it out.
        var all = listOf(main)
        for (i in 1..50) all = addVideo(all, file("https://ads.example/$i.mp4", elsewhere = true))
        assertEquals(30, all.size)
        assertEquals(main, mainVideo(all))
        // The length the player shows is that of the only playlist.
        assertEquals(1018, mainVideo(withLength(ads + main, 1018))?.seconds)
        val two = listOf(main, main.copy(url = "https://m.cdn.example/w/master.m3u8"))
        assertEquals(two, withLength(two, 1018))
        // What the request and the player say about one file comes together.
        val known = addVideo(listOf(file("https://x.example/a.mp4?t=1", elsewhere = true)), file("https://x.example/a.mp4?t=2", seconds = 70))
        assertEquals(listOf(file("https://x.example/a.mp4?t=2", seconds = 70)), known)
        // An empty player names the page.
        assertTrue(isPageItself("$page#", page, 0))
        assertTrue(isPageItself("https://www.site.example/view.php", page, 0))
        assertFalse(isPageItself("https://www.site.example/view.php?file=2", page, 90))
        assertFalse(isPageItself("https://www.site.example/film.mp4", "https://www.site.example/film.mp4", 0))
    }

    @Test
    fun `the sizes of one film are one entry`() {
        fun hls(name: String) = Video("https://cdn.example/f/12/$name?t=1", VideoKind.HLS, null)
        val film = hls("hls.m3u8")
        val sizes = listOf(hls("hls-360p-3e232.m3u8"), hls("hls-480p-6a73c.m3u8"), hls("hls-1080p-039d3.m3u8"))
        val ad = Video("https://ads.example/b1959f.mp4", VideoKind.FILE, null, seconds = 30)
        // Whichever comes first.
        for (order in listOf(listOf(ad, film) + sizes, sizes + film + ad)) {
            val list = order.fold(emptyList<Video>(), ::addVideo)
            assertEquals(setOf(film, ad), list.toSet())
            assertEquals(1285, mainVideo(withLength(list, 1285))?.seconds)
        }
        assertEquals(1, listOf(hls("index.m3u8"), hls("720p/index.m3u8"), hls("v_1280x720.m3u8")).fold(emptyList<Video>(), ::addVideo).size)
        // Two films, and sizes without the list that names them, stay apart.
        assertEquals(2, listOf(hls("one.m3u8"), hls("two.m3u8")).fold(emptyList<Video>(), ::addVideo).size)
        assertEquals(2, listOf(hls("film1.m3u8"), hls("film12.m3u8")).fold(emptyList<Video>(), ::addVideo).size)
        assertEquals(3, sizes.fold(emptyList<Video>(), ::addVideo).size)
    }

    @Test
    fun `the main video is called what the page is called`() {
        assertEquals("A walk", videoName("https://a.example/hls.m3u8", "A walk", main = true))
        assertEquals("A walk.mp4", videoName("https://a.example/b1959f.mp4", "A walk", main = true))
        assertEquals("b1959f.mp4", videoName("https://a.example/b1959f.mp4", "A walk"))
        assertEquals("hls", videoName("https://a.example/hls.m3u8", null, main = true))
    }

    @Test
    fun `sites and lengths`() {
        assertTrue(sameSite("https://cdn.example.org/a", "https://www.example.org/b"))
        assertFalse(sameSite("https://a.co.uk/", "https://b.co.uk/"))
        assertTrue(sameSite("https://x.a.co.uk/", "https://a.co.uk/"))
        assertFalse(sameSite("http://10.0.0.1/", "http://10.1.0.1/"))
        assertEquals("16:58", lengthText(1018))
        assertEquals("0:09", lengthText(9))
        assertEquals("1:02:03", lengthText(3723))
    }

    @get:Rule
    val temp = TemporaryFolder()

    @Test
    fun `only the web view's folders are chosen`() {
        for (name in listOf("app_webview", "app_webview_other")) assertTrue(name, isWebData(name))
        for (name in listOf("files", "databases", "shared_prefs", "app_webviews", "app_web", "cache")) assertFalse(name, isWebData(name))
        for (name in listOf("webview", "WebView", "webview_other", "org.chromium.android_webview")) assertTrue(name, isWebCache(name))
        for (name in listOf("webview-torrents", "WebViewer", "image_cache")) assertFalse(name, isWebCache(name))
    }

    @Test
    fun `wiping does not follow links out`() {
        val data = temp.newFolder("data")
        val cache = temp.newFolder("cache")
        val outside = temp.newFolder("outside")
        val kept = File(outside, "kept").apply { writeText("x") }
        File(data, "app_webview/Default").mkdirs()
        File(data, "app_webview/Default/Cookies").writeText("x")
        Files.createSymbolicLink(File(data, "app_webview/Default/link").toPath(), outside.toPath())
        Files.createSymbolicLink(File(cache, "WebView").toPath(), outside.toPath())
        val other = File(data, "databases").apply { mkdirs() }

        wipeFolders(data, cache)

        assertFalse(File(data, "app_webview").exists())
        assertFalse(Files.isSymbolicLink(File(cache, "WebView").toPath()))
        assertTrue(kept.exists())
        assertTrue(other.exists())
    }

    @Test
    fun `journals of the web storage are blanked where they are`() {
        val data = temp.newFolder("data")
        val storage = File(data, "app_webview/Default/Session Storage").apply { mkdirs() }
        val journal = File(storage, "000003.log").apply { writeText("https://site.example/".repeat(9000)) }
        val table = File(storage, "MANIFEST-000001").apply { writeText("x") }
        val own = File(data, "ndm.log").apply { writeText("x") }
        val length = journal.length()

        // The pages' own profile has its storage beside the default one.
        val profile = File(data, "app_webview/Profile 1/Local Storage/leveldb").apply { mkdirs() }
        val of = File(profile, "000003.log").apply { writeText("https://site.example/") }

        blankJournals(profileFolders(data, own = true))

        // The default storage is the ad library's too: a page's closing leaves it alone.
        assertTrue(of.readBytes().all { it == 0.toByte() })
        assertEquals("https://site.example/".repeat(9000), journal.readText())

        blankJournals(profileFolders(data, own = false))

        assertEquals(length, journal.length())
        assertTrue(journal.readBytes().all { it == 0.toByte() })
        assertEquals("x", table.readText())
        assertEquals("x", own.readText())
    }
}
