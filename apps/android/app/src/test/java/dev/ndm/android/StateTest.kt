package dev.ndm.android

import dev.ndm.android.work.Transfers.Later
import dev.ndm.core.Activity
import dev.ndm.core.Bulk
import dev.ndm.core.FileKind
import dev.ndm.core.Header
import dev.ndm.core.ListUpdate
import dev.ndm.core.Row
import dev.ndm.core.WakePlan
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

/** The little logic there is on the Kotlin side; everything else is tested in Rust. */
class StateTest {
    private val header = Header("", 0u, emptyList(), Bulk(resume = false, label = "", disabled = true), null)

    private fun row(id: ULong, figure: String = "") = Row(
        id, "key$id", "file$id", FileKind.OTHER, emptyList(), figure, "", "", emptyList(),
        showBar = false, moving = false, toggle = null, play = false, menu = emptyList(), fix = null, label = "",
    )

    @Test
    fun `an update without an order keeps the order and the other rows`() {
        val first = null.with(ListUpdate(header, listOf(2uL, 1uL), listOf(row(1uL), row(2uL))))
        val next = first.with(ListUpdate(header, null, listOf(row(1uL, "5 MB"))))
        assertEquals(listOf(2uL, 1uL), next.ids)
        assertEquals("5 MB", next.rows.getValue(1uL).figure)
        assertSame(first.rows[2uL], next.rows[2uL])
    }

    @Test
    fun `rows a filter hid are still there when it is lifted`() {
        val all = null.with(ListUpdate(header, listOf(2uL, 1uL), listOf(row(1uL), row(2uL))))
        val hidden = all.with(ListUpdate(header, listOf(2uL), emptyList()))
        val again = hidden.with(ListUpdate(header, listOf(2uL, 1uL), emptyList()))
        assertTrue(again.ids.all { it in again.rows })
    }

    private fun activity(active: UInt = 0u, stopped: Boolean = false, wake: WakePlan = WakePlan(false, false, null)) =
        Activity(active, "", null, null, 0uL, wake, false, stopped)

    @Test
    fun `the app is woken for what is unfinished and for nothing else`() {
        assertFalse(Later.of(activity()).unfinished)
        assertTrue(Later.of(activity(active = 1u)).unfinished)
        assertTrue(Later.of(activity(stopped = true)).unfinished)
        assertEquals(5L, Later.of(activity(wake = WakePlan(true, false, 5L))).wake.atMs)
        // Progress alone is no new plan.
        assertEquals(Later.of(activity(active = 1u)), Later.of(activity(active = 1u).copy(bytesLeft = 9uL)))
    }
}
