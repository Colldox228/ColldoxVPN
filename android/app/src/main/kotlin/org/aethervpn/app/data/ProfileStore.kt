package org.aethervpn.app.data

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.aethervpn.core.profile.Profile
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Stores the device profile encrypted with AES-256-GCM. The AES key lives in
 * the Android Keystore (non-exportable, hardware-backed where available), so
 * a copy of the app's files is useless without this device.
 */
class ProfileStore(context: Context) {
    private val file = File(context.noBackupFilesDir, "profile.enc")
    private val _profile = MutableStateFlow<Profile?>(null)
    val profile: StateFlow<Profile?> = _profile.asStateFlow()

    init {
        _profile.value = runCatching { load() }.getOrNull()
    }

    private fun key(): SecretKey {
        val ks = KeyStore.getInstance(KEYSTORE).apply { load(null) }
        (ks.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE)
        gen.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }

    @Synchronized
    fun save(p: Profile) {
        p.validate()
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, key())
        val ct = cipher.doFinal(p.toJson().toByteArray(Charsets.UTF_8))
        val iv = cipher.iv
        val tmp = File(file.parentFile, "profile.enc.tmp")
        tmp.writeBytes(byteArrayOf(FORMAT_VERSION, iv.size.toByte()) + iv + ct)
        if (!tmp.renameTo(file)) throw IllegalStateException("cannot store profile")
        _profile.value = p
    }

    @Synchronized
    fun load(): Profile? {
        if (!file.exists()) return null
        val data = file.readBytes()
        require(data.size > 2 && data[0] == FORMAT_VERSION) { "unknown profile storage format" }
        val ivLen = data[1].toInt()
        val iv = data.copyOfRange(2, 2 + ivLen)
        val ct = data.copyOfRange(2 + ivLen, data.size)
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, iv))
        return Profile.parse(String(cipher.doFinal(ct), Charsets.UTF_8))
    }

    @Synchronized
    fun delete() {
        file.delete()
        runCatching { KeyStore.getInstance(KEYSTORE).apply { load(null) }.deleteEntry(ALIAS) }
        _profile.value = null
    }

    private companion object {
        const val KEYSTORE = "AndroidKeyStore"
        const val ALIAS = "aether-profile-key"
        const val TRANSFORMATION = "AES/GCM/NoPadding"
        const val FORMAT_VERSION: Byte = 1
    }
}
