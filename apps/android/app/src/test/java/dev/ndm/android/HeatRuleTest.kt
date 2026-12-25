package dev.ndm.android

import dev.ndm.android.work.COOLED
import dev.ndm.android.work.Headroom
import dev.ndm.android.work.Keep
import dev.ndm.android.work.SEVERE
import dev.ndm.android.work.keepFor
import dev.ndm.android.work.pauseWhenHotOf
import dev.ndm.android.work.pauseWhenHotStored
import org.junit.Assert.assertEquals
import org.junit.Test

class HeatRuleTest {
    @Test
    fun theChoiceIsOffUnlessItWasTurnedOn() {
        assertEquals(false, pauseWhenHotOf(null))
        assertEquals(false, pauseWhenHotOf("something else"))
        for (on in listOf(false, true)) assertEquals(on, pauseWhenHotOf(pauseWhenHotStored(on)))
    }

    @Test
    fun switchedOffNothingEverWaits() {
        for (status in 0..6) {
            for (headroom in listOf(Float.NaN, 0.2f, COOLED, 1f, 1.5f, Float.POSITIVE_INFINITY)) {
                for (waiting in listOf(false, true)) {
                    val job = if (status >= SEVERE) Keep.SERVICE else Keep.JOB
                    assertEquals(job, keepFor(status, headroom, 34, false, waiting))
                    assertEquals(Keep.SERVICE, keepFor(status, headroom, 33, false, waiting))
                }
            }
        }
    }

    @Test
    fun aCoolStatusKeepsTheJobWhateverTheReading() {
        for (headroom in listOf(Float.NaN, 0.2f, 1.4f)) {
            assertEquals(Keep.JOB, keepFor(0, headroom, 34, true))
            assertEquals(Keep.JOB, keepFor(SEVERE - 1, headroom, 36, true))
        }
    }

    @Test
    fun aStuckStatusOnACoolPhoneTakesTheService() {
        assertEquals(Keep.SERVICE, keepFor(SEVERE, 0.7f, 34, true))
        assertEquals(Keep.SERVICE, keepFor(SEVERE + 2, 0.99f, 36, true))
    }

    @Test
    fun aHotPhoneWaits() {
        assertEquals(Keep.WAIT, keepFor(SEVERE, 1f, 34, true))
        assertEquals(Keep.WAIT, keepFor(SEVERE + 1, 1.3f, 36, true))
    }

    @Test
    fun aPhoneThatWasTooHotHasToCoolFirst() {
        assertEquals(Keep.WAIT, keepFor(SEVERE, 0.95f, 34, true, waiting = true))
        assertEquals(Keep.SERVICE, keepFor(SEVERE, 0.89f, 34, true, waiting = true))
        assertEquals(Keep.SERVICE, keepFor(SEVERE, 0.95f, 34, true))
        assertEquals(Keep.JOB, keepFor(0, 0.95f, 34, true, waiting = true))
    }

    @Test
    fun anUnknownReadingIsNeitherCoolNorHot() {
        assertEquals(Keep.JOB, keepFor(SEVERE, Float.NaN, 34, true))
    }

    @Test
    fun beforeAndroid14ThereIsOnlyTheService() {
        for (sdk in listOf(29, 30, 33)) {
            assertEquals(Keep.SERVICE, keepFor(0, Float.NaN, sdk, true))
            assertEquals(Keep.SERVICE, keepFor(SEVERE, 1.5f, sdk, true))
        }
    }

    @Test
    fun theReadingIsRateLimitedAndAShortNaNIsBridged() {
        var at = 0L
        var next = 0.5f
        var reads = 0
        val h = Headroom({ reads++; next }, { at })
        assertEquals(0.5f, h.get(), 0f)
        next = 0.6f
        at = Headroom.EVERY_MS - 1
        assertEquals(0.5f, h.get(), 0f)
        assertEquals(1, reads)
        next = Float.NaN
        at = Headroom.EVERY_MS
        assertEquals(0.5f, h.get(), 0f)
        assertEquals(2, reads)
        // Too old to say anything about now.
        at = Headroom.KEPT_MS + 1
        assertEquals(Float.NaN, h.get(), 0f)
    }
}
