package dev.ndm.android.work

import dev.ndm.core.WhenIdle

/** How the choice "When nothing is downloading" is written in the app's preferences. */
val WhenIdle.stored: String
    get() = when (this) {
        WhenIdle.DECIDE -> "android"
        WhenIdle.CLOSE -> "close"
        WhenIdle.STAY -> "available"
    }

/** Nothing stored, or something unknown: the default. */
fun whenIdleOf(stored: String?): WhenIdle = WhenIdle.entries.firstOrNull { it.stored == stored } ?: WhenIdle.DECIDE
