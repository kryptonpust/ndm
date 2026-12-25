package dev.ndm.android.work

/** What keeps a transfer running, or that it has to wait. */
enum class Keep { JOB, SERVICE, WAIT }

/** `PowerManager.THERMAL_STATUS_SEVERE`; written out so the rule has no Android in it. */
const val SEVERE = 3

/** The reading at which a phone that was too hot counts as cool again. */
const val COOLED = 0.9f

/**
 * [pauseWhenHot] is the person's choice, off unless turned on. Off, heat never makes a download
 * wait; but Android still stops the transfer job while the status says severe, so the service
 * takes over then, and [headroom] is not looked at.
 *
 * [status] is `PowerManager.currentThermalStatus`, which some phones leave stuck after they
 * have cooled (seen on HyperOS): Android then keeps stopping the transfer job. [headroom] is
 * the live reading (`getThermalHeadroom(0)`, 1.0 = the severe threshold, NaN = unknown).
 *
 * Unknown is not trusted as cool: the job stays. It is not trusted as hot either, so nobody
 * is told that the phone is too hot. Before Android 14 there is only the service.
 *
 * Once [waiting] for a hot phone, it has to cool to [COOLED] first: right at the limit the
 * downloads would otherwise stop and start again every few seconds.
 */
fun keepFor(status: Int, headroom: Float, sdk: Int, pauseWhenHot: Boolean, waiting: Boolean = false): Keep = when {
    sdk < 34 -> Keep.SERVICE
    status < SEVERE -> Keep.JOB
    !pauseWhenHot -> Keep.SERVICE
    headroom.isNaN() -> Keep.JOB
    headroom < (if (waiting) COOLED else 1f) -> Keep.SERVICE
    else -> Keep.WAIT
}

/**
 * The live reading, asked for at most every [EVERY_MS]: Android answers NaN to a caller that
 * asks too often. Such a NaN does not replace a number that is younger than [KEPT_MS].
 */
class Headroom(private val read: () -> Float, private val now: () -> Long) {
    private var asked: Long? = null
    private var value = Float.NaN
    private var valueAt = 0L

    @Synchronized
    fun get(): Float {
        val t = now()
        if (asked.let { it == null || t - it >= EVERY_MS }) {
            asked = t
            val v = read()
            if (!v.isNaN()) {
                value = v
                valueAt = t
            }
        }
        return if (t - valueAt <= KEPT_MS) value else Float.NaN
    }

    companion object {
        const val EVERY_MS = 10_000L
        const val KEPT_MS = 30_000L
    }
}
