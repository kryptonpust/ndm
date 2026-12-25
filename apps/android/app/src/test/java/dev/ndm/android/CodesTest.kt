package dev.ndm.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class CodesTest {
    // As long as a real one: keys, a secret and three addresses.
    private val code = "ndm-pair-1:" + "aB3_-xYz09".repeat(16)

    /** A camera picture with the code in it: a stride wider than the picture, [scale] pixels per module. */
    private fun picture(scale: Int, dark: Boolean, turned: Boolean): Triple<ByteArray, Int, Int> {
        val m = Codes.make(code)
        val size = m.width * scale + 80
        val stride = size + 24
        val (off, on) = if (dark) 20 to 230 else 235 to 25
        val y = ByteArray(stride * size) { off.toByte() }
        for (r in 0 until m.height * scale) {
            for (c in 0 until m.width * scale) {
                val set = if (turned) m[m.width - 1 - r / scale, c / scale] else m[c / scale, r / scale]
                if (set) y[(r + 40) * stride + c + 40] = on.toByte()
            }
        }
        return Triple(y, stride, size)
    }

    @Test
    fun `a code is read back, whichever way the phone is held`() {
        for (dark in listOf(false, true)) {
            for (turned in listOf(false, true)) {
                val (y, stride, size) = picture(5, dark, turned)
                assertEquals("dark=$dark turned=$turned", code, Codes.read(y, stride, size, size))
            }
        }
    }

    @Test
    fun `a picture without a code is nothing`() {
        assertNull(Codes.read(ByteArray(640 * 480) { (it * 31).toByte() }, 640, 640, 480))
    }
}
