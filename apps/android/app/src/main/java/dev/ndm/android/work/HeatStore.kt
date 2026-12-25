package dev.ndm.android.work

/** How the choice "Pause when the phone is hot" is written in the app's preferences. */
fun pauseWhenHotStored(on: Boolean): String = if (on) "on" else "off"

/** Nothing stored, or something unknown: off. */
fun pauseWhenHotOf(stored: String?): Boolean = stored == "on"
