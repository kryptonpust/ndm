package dev.ndm.android

import dev.ndm.android.work.stored
import dev.ndm.android.work.whenIdleOf
import dev.ndm.core.WhenIdle
import org.junit.Assert.assertEquals
import org.junit.Test

class WhenIdleTest {
    @Test
    fun eachChoiceIsReadAsItWasStored() {
        for (choice in WhenIdle.entries) assertEquals(choice, whenIdleOf(choice.stored))
    }

    @Test
    fun nothingOrUnknownIsTheDefault() {
        assertEquals(WhenIdle.DECIDE, whenIdleOf(null))
        assertEquals(WhenIdle.DECIDE, whenIdleOf(""))
        assertEquals(WhenIdle.DECIDE, whenIdleOf("true"))
    }
}
