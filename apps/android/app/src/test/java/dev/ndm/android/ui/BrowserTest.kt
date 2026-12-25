package dev.ndm.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BrowserTest {
    private fun load(text: String, search: Search = Search.DUCKDUCKGO): String = (typed(text, search) as Typed.Load).url

    private fun searched(text: String) = load(text).startsWith("https://duckduckgo.com/?q=")

    @Test
    fun `addresses are opened over a protected connection`() {
        assertEquals("https://example.org", load("example.org"))
        assertEquals("https://example.org/path?q=1#x", load("  example.org/path?q=1#x  "))
        assertEquals("https://example.org/a", load("http://example.org/a"))
        assertEquals("https://Example.org", load("HTTPS://Example.org"))
        assertEquals("https://intranet/x", load("http://intranet/x"))
        assertEquals("https://localhost:8080", load("localhost:8080"))
        assertEquals("https://1.2.3.4", load("1.2.3.4"))
        assertEquals("https://1.2.3.4:8443/x", load("1.2.3.4:8443/x"))
        assertEquals("https://[::1]:80/", load("[::1]:80/"))
        assertEquals("https://münchen.example/ü", load("münchen.example/ü"))
        assertEquals("https://пример.рф", load("пример.рф"))
        assertEquals("https://example.xn--p1ai", load("example.xn--p1ai"))
        assertEquals("https://example.org.", load("example.org."))
        assertEquals("https://example.org", load("example.org \n"))
    }

    @Test
    fun `words are searched for`() {
        assertEquals("https://duckduckgo.com/?q=what+is+3.5", load("what is 3.5"))
        assertEquals("https://duckduckgo.com/?q=a%26b%3Dc+%23d", load(" a&b=c #d "))
        assertEquals("https://duckduckgo.com/?q=%C3%BC", load("ü"))
        assertEquals("https://www.google.com/search?q=cats", load("cats", Search.GOOGLE))
        for (words in listOf("cats", "3.5", "1.2.3", "999.1.1.1", "localhost:x", "example.org is down", "me@example.org", "a..b", ".org", "https://", "https:// x", "http:example.org", "example.org:123456", "/etc/passwd")) {
            assertTrue(words, searched(words))
        }
    }

    @Test
    fun `a file's name is searched for, a real domain is opened`() {
        for (name in listOf("notes.txt", "index.html", "a.PHP", "setup.exe", "film.mkv", "data.json")) {
            assertTrue(name, searched(name))
        }
        for (name in listOf("example.zip", "example.mov", "readme.md", "main.rs", "x.py", "run.sh")) {
            assertEquals("https://$name", load(name))
        }
        // With a scheme, a port or a path it is meant as an address.
        assertEquals("https://notes.txt", load("http://notes.txt"))
        assertEquals("https://notes.txt:8443", load("notes.txt:8443"))
        assertEquals("https://notes.txt/a", load("notes.txt/a"))
        assertEquals("https://example.org/index.html", load("example.org/index.html"))
    }

    @Test
    fun `only what was typed without a scheme can be searched for after all`() {
        assertEquals("file.name", (typed(" file.name ", Search.DUCKDUCKGO) as Typed.Load).words)
        assertNull((typed("https://file.name", Search.DUCKDUCKGO) as Typed.Load).words)
        assertNull((typed("two words", Search.DUCKDUCKGO) as Typed.Load).words)
    }

    @Test
    fun `spaces after the host of an address are encoded`() {
        assertEquals("https://example.org/a%20b.zip?q=c%20d", load("https://example.org/a b.zip?q=c d"))
        assertTrue(searched("https:// x"))
        assertTrue(searched("https://exa mple.org/"))
        assertTrue(searched("https://example.org/a\u0007 b"))
        assertTrue(searched("https://example.org/a\nb"))
    }

    @Test
    fun `the port of the unprotected connection is dropped`() {
        assertEquals("https://example.org/a", load("http://example.org:80/a"))
        assertEquals("https://[::1]/", load("http://[::1]:80/"))
        assertEquals("https://example.org:8080", load("http://example.org:8080"))
        assertEquals("https://example.org:80", load("https://example.org:80"))
        assertEquals("https://example.org?x=:80", secured("HTTP://example.org:80?x=:80"))
        assertEquals("magnet:?x", secured("magnet:?x"))
    }

    @Test
    fun `half a bracket is no host`() {
        assertTrue(searched("[::1"))
        assertTrue(searched("[::1:80/x"))
    }

    @Test
    fun `no other scheme is ever loaded`() {
        for (words in listOf(
            "javascript:alert(1)", "JavaScript:alert(document.cookie)", "javascript://example.org/%0aalert(1)",
            "file:///etc/passwd", "file://example.org/x", "data:text/html,<script>x</script>", "content://media/external",
            "intent://x#Intent;end", "about:blank", "blob:https://example.org/1", "market://details?id=x",
            "mailto:a@example.org", "tel:123", "chrome://version", "ws://example.org", "\u0000javascript:alert(1)",
            "jav\tascript:alert(1)", "view-source:https://example.org",
        )) {
            assertTrue(words, searched(words))
        }
    }

    @Test
    fun `magnet links are taken and nothing is nothing`() {
        assertEquals(Typed.Magnet("magnet:?xt=urn:btih:1&dn=a b"), typed(" magnet:?xt=urn:btih:1&dn=a b ", Search.GOOGLE))
        assertNull(typed("", Search.DUCKDUCKGO))
        assertNull(typed("  \n ", Search.DUCKDUCKGO))
    }

    @Test
    fun `a page closes after its time`() {
        assertEquals(1_000L + 5 * 60_000L, closesAt(1_000L, 5))
        assertNull(closesAt(1_000L, 0))
        assertFalse(expired(1_000L, 15, 900_999L))
        assertTrue(expired(1_000L, 15, 901_000L))
        // Long asleep.
        assertTrue(expired(1_000L, 60, 86_400_000L))
        // Never, and while it is looked at.
        assertFalse(expired(1_000L, 0, Long.MAX_VALUE))
        assertFalse(expired(null, 5, Long.MAX_VALUE))
    }
}
