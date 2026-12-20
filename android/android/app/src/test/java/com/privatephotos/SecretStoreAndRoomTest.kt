package com.privatephotos

import android.app.Application
import android.util.Base64
import androidx.room.Room
import androidx.test.core.app.ApplicationProvider
import com.privatephotos.security.EncryptedSecret
import com.privatephotos.security.KeyCipher
import com.privatephotos.security.SecretStore
import com.privatephotos.storage.InstallationEntity
import com.privatephotos.storage.PrivatePhotosDatabase
import com.privatephotos.storage.SourceRevisionEntity
import com.privatephotos.storage.VolumeCursorEntity
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.io.File
import java.security.SecureRandom
import java.util.UUID
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

class InMemoryAesGcmCipher : KeyCipher {
    private val key: SecretKey = KeyGenerator.getInstance("AES").apply { init(256) }.generateKey()

    override fun encrypt(plaintext: ByteArray): EncryptedSecret {
        val iv = ByteArray(12).also { SecureRandom().nextBytes(it) }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key, GCMParameterSpec(128, iv))
        val ct = cipher.doFinal(plaintext)
        return EncryptedSecret(
            ciphertextB64 = Base64.encodeToString(ct, Base64.NO_WRAP),
            ivB64 = Base64.encodeToString(iv, Base64.NO_WRAP),
        )
    }

    override fun decrypt(encrypted: EncryptedSecret): ByteArray {
        val ct = Base64.decode(encrypted.ciphertextB64, Base64.NO_WRAP)
        val iv = Base64.decode(encrypted.ivB64, Base64.NO_WRAP)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, iv))
        return cipher.doFinal(ct)
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class SecretStoreAndRoomTest {

    @Test
    fun secretStoreGenerates32BytesAndEncryptsWithoutPlaintextLeak() {
        val store = SecretStore(InMemoryAesGcmCipher())
        val raw = store.generateSecretBytes()
        assertEquals(32, raw.size)

        val encrypted = store.encryptSecret(raw)
        val rawB64 = Base64.encodeToString(raw, Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING)
        assertNotEquals(rawB64, encrypted.ciphertextB64)
        assertTrue(encrypted.ivB64.isNotEmpty())

        val decrypted = store.decryptSecret(encrypted)
        assertArrayEquals(raw, decrypted)
    }

    @Test
    fun roomPersistsInstallationCursorsAndRevisionsAcrossReopen() = runTest {
        val context = ApplicationProvider.getApplicationContext<Application>()
        val dbFile = File(context.filesDir, "test_reopen_${UUID.randomUUID()}.db")

        val db1 = Room.databaseBuilder(context, PrivatePhotosDatabase::class.java, dbFile.absolutePath)
            .allowMainThreadQueries()
            .build()

        val install = InstallationEntity(
            id = 1,
            installationId = UUID.randomUUID().toString(),
            endpointHost = "photos.tailnet.ts.net:8443",
            controlEpoch = 3L,
            activationState = "disabled",
            encryptedSecretB64 = "cipher",
            secretIvB64 = "iv",
            lastContactResult = "paired",
            lastContactAtMs = 1700000000000L,
            lastConfirmedSuccessAtMs = null,
            serverReason = "ok",
            recoveryEpoch = UUID.randomUUID().toString(),
            completedCount = 0,
        )
        db1.installationDao().upsert(install)
        db1.volumeCursorDao().upsert(
            VolumeCursorEntity("external_primary", "v1", 42L, 1L, null, 1700000000000L),
        )
        db1.sourceRevisionDao().upsert(
            SourceRevisionEntity(
                localRowId = UUID.randomUUID().toString(),
                volumeName = "external_primary",
                mediaStoreEpoch = "e1",
                mediaId = 99L,
                observedVersion = "1",
                observedSizeBytes = 1024L,
                observedModTimeSec = 100L,
                revisionUuid = UUID.randomUUID().toString(),
                filename = "IMG_001.jpg",
                folder = "DCIM/Camera",
                capturedMs = 1700000000000L,
                expectedSha256 = null,
                state = "pending",
                attempt = 0,
                nextRetryMs = 500L,
                leaseExpiryMs = null,
                receiptId = null,
                errorCode = null,
            ),
        )
        db1.close()

        val db2 = Room.databaseBuilder(context, PrivatePhotosDatabase::class.java, dbFile.absolutePath)
            .allowMainThreadQueries()
            .build()
        val loaded = db2.installationDao().get()!!
        assertEquals(install.installationId, loaded.installationId)
        assertEquals("disabled", loaded.activationState)
        assertEquals(3L, loaded.controlEpoch)
        assertEquals(42L, db2.volumeCursorDao().getByVolume("external_primary")!!.generationUpperBound)
        assertEquals(1, db2.sourceRevisionDao().findEligible("pending", 1000L).size)
        db2.close()
        dbFile.delete()
    }

    @Test
    fun roomMigratesFromV1ToV2AndSupportsPhase4Queries() = runTest {
        val context = ApplicationProvider.getApplicationContext<Application>()
        val dbFile = File(context.filesDir, "migrate_${UUID.randomUUID()}.db")

        // Seed raw SQLite v1 tables directly matching 1.json schema
        val rawDb = android.database.sqlite.SQLiteDatabase.openOrCreateDatabase(dbFile, null)
        rawDb.execSQL(
            """
            CREATE TABLE IF NOT EXISTS `installation` (
              `id` INTEGER NOT NULL,
              `installationId` TEXT NOT NULL,
              `endpointHost` TEXT NOT NULL,
              `controlEpoch` INTEGER NOT NULL,
              `activationState` TEXT NOT NULL,
              `encryptedSecretB64` TEXT NOT NULL,
              `secretIvB64` TEXT NOT NULL,
              `lastContactResult` TEXT NOT NULL,
              `lastContactAtMs` INTEGER,
              `lastConfirmedSuccessAtMs` INTEGER,
              `serverReason` TEXT NOT NULL,
              `recoveryEpoch` TEXT NOT NULL,
              `completedCount` INTEGER NOT NULL,
              PRIMARY KEY(`id`)
            )
            """.trimIndent(),
        )
        rawDb.execSQL(
            """
            CREATE TABLE IF NOT EXISTS `volume_cursor` (
              `volumeName` TEXT NOT NULL,
              `providerVersion` TEXT NOT NULL,
              `generationUpperBound` INTEGER,
              `scanEpoch` INTEGER NOT NULL,
              `pageKey` TEXT,
              `updatedAtMs` INTEGER NOT NULL,
              PRIMARY KEY(`volumeName`)
            )
            """.trimIndent(),
        )
        rawDb.execSQL(
            """
            CREATE TABLE IF NOT EXISTS `source_revision` (
              `localRowId` TEXT NOT NULL,
              `volumeName` TEXT NOT NULL,
              `mediaStoreEpoch` TEXT NOT NULL,
              `mediaId` INTEGER NOT NULL,
              `observedVersion` TEXT,
              `observedSizeBytes` INTEGER NOT NULL,
              `observedModTimeSec` INTEGER NOT NULL,
              `revisionUuid` TEXT NOT NULL,
              `filename` TEXT NOT NULL,
              `folder` TEXT,
              `capturedMs` INTEGER,
              `expectedSha256` TEXT,
              `state` TEXT NOT NULL,
              `attempt` INTEGER NOT NULL,
              `nextRetryMs` INTEGER NOT NULL,
              `leaseExpiryMs` INTEGER,
              `receiptId` TEXT,
              `errorCode` TEXT,
              PRIMARY KEY(`localRowId`)
            )
            """.trimIndent(),
        )
        rawDb.execSQL("CREATE UNIQUE INDEX IF NOT EXISTS `index_source_revision_revisionUuid` ON `source_revision` (`revisionUuid`)")
        rawDb.execSQL("CREATE INDEX IF NOT EXISTS `index_source_revision_state_nextRetryMs` ON `source_revision` (`state`, `nextRetryMs`)")
        rawDb.execSQL(
            "INSERT INTO installation VALUES (1, 'inst-1', 'photos.tailnet.ts.net:8443', 2, 'enabled', 'ct', 'iv', 'Connected', 1000, NULL, 'ok', 'epoch-1', 4)",
        )
        rawDb.execSQL(
            "INSERT INTO source_revision VALUES ('external:1', 'external', 'v1', 1, '1', 2048, 500, 'rev-1', 'IMG.jpg', 'DCIM', NULL, 'abcd', 'sending', 1, 0, 100, NULL, NULL)",
        )
        rawDb.version = 1
        rawDb.close()

        val migrated = Room.databaseBuilder(context, PrivatePhotosDatabase::class.java, dbFile.absolutePath)
            .addMigrations(PrivatePhotosDatabase.MIGRATION_1_2)
            .allowMainThreadQueries()
            .build()
        val inst = migrated.installationDao().get()!!
        assertEquals("inst-1", inst.installationId)
        assertEquals(67_108_864L, inst.maxFileBytes)
        val expired = migrated.sourceRevisionDao().findExpiredLeases(200L)
        assertEquals(1, expired.size)
        assertEquals("image/jpeg", expired.first().mimeType)
        migrated.close()
        dbFile.delete()
    }
}
