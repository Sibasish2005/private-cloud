package com.privatephotos.security

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

data class EncryptedSecret(
    val ciphertextB64: String,
    val ivB64: String,
)

interface KeyCipher {
    fun encrypt(plaintext: ByteArray): EncryptedSecret
    fun decrypt(encrypted: EncryptedSecret): ByteArray
}

class AndroidKeyStoreCipher(
    private val keyAlias: String = DEFAULT_KEY_ALIAS,
) : KeyCipher {

    override fun encrypt(plaintext: ByteArray): EncryptedSecret {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, getOrCreateKey())
        val ct = cipher.doFinal(plaintext)
        return EncryptedSecret(
            ciphertextB64 = Base64.encodeToString(ct, Base64.NO_WRAP),
            ivB64 = Base64.encodeToString(cipher.iv, Base64.NO_WRAP),
        )
    }

    override fun decrypt(encrypted: EncryptedSecret): ByteArray {
        val iv = Base64.decode(encrypted.ivB64, Base64.NO_WRAP)
        val ct = Base64.decode(encrypted.ciphertextB64, Base64.NO_WRAP)
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, getOrCreateKey(), GCMParameterSpec(GCM_TAG_BITS, iv))
        return cipher.doFinal(ct)
    }

    @Synchronized
    private fun getOrCreateKey(): SecretKey {
        val keyStore = KeyStore.getInstance(KEYSTORE_PROVIDER).apply { load(null) }
        val existing = keyStore.getKey(keyAlias, null) as? SecretKey
        if (existing != null) {
            return existing
        }
        val keyGenerator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE_PROVIDER)
        val spec = KeyGenParameterSpec.Builder(
            keyAlias,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        keyGenerator.init(spec)
        return keyGenerator.generateKey()
    }

    companion object {
        private const val KEYSTORE_PROVIDER = "AndroidKeyStore"
        private const val DEFAULT_KEY_ALIAS = "private_photos_device_secret_v1"
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
        private const val GCM_TAG_BITS = 128
    }
}

class SecretStore(private val cipher: KeyCipher = AndroidKeyStoreCipher()) {
    private val rng = SecureRandom()

    fun generateSecretBytes(): ByteArray = ByteArray(SECRET_BYTE_LEN).also { rng.nextBytes(it) }

    fun encryptSecret(plaintext: ByteArray): EncryptedSecret {
        require(plaintext.size == SECRET_BYTE_LEN) { "device secret must be 32 bytes" }
        return cipher.encrypt(plaintext)
    }

    fun decryptSecret(encrypted: EncryptedSecret): ByteArray {
        val decrypted = cipher.decrypt(encrypted)
        require(decrypted.size == SECRET_BYTE_LEN) { "decrypted device secret must be 32 bytes" }
        return decrypted
    }

    companion object {
        const val SECRET_BYTE_LEN = 32
    }
}
