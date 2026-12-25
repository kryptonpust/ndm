package dev.ndm.android

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Encrypts the file with this phone's device keys under a key that never leaves the Android
 * Keystore (in hardware where the phone has it). If that key is gone, after a restore or a
 * reset, [open] fails: nothing here ever makes a new key in its place.
 */
object KeySeal {
    private const val ALIAS = "ndm-device-keys"
    private const val STORE = "AndroidKeyStore"
    private const val CIPHER = "AES/GCM/NoPadding"
    private const val IV = 12

    /** First byte of what [seal] returns. */
    private const val VERSION: Byte = 1

    private fun existing(): SecretKey? =
        KeyStore.getInstance(STORE).apply { load(null) }.getKey(ALIAS, null) as? SecretKey

    private fun make(): SecretKey = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE).run {
        init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        generateKey()
    }

    fun seal(plain: ByteArray): ByteArray {
        val c = Cipher.getInstance(CIPHER)
        c.init(Cipher.ENCRYPT_MODE, existing() ?: make())
        check(c.iv.size == IV)
        return byteArrayOf(VERSION) + c.iv + c.doFinal(plain).also { plain.fill(0) }
    }

    fun open(sealed: ByteArray): ByteArray {
        require(sealed.size > 1 + IV && sealed[0] == VERSION) { "not a sealed key file" }
        val key = checkNotNull(existing()) { "the Keystore key is gone" }
        val c = Cipher.getInstance(CIPHER)
        c.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, sealed, 1, IV))
        return c.doFinal(sealed, 1 + IV, sealed.size - 1 - IV)
    }
}
