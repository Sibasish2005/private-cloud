package com.privatephotos

import android.Manifest
import android.app.Application
import androidx.room.Room
import androidx.test.core.app.ApplicationProvider
import com.privatephotos.engine.BackupEngine
import com.privatephotos.model.BackupControlState
import com.privatephotos.model.PermissionScope
import com.privatephotos.net.ApiClient
import com.privatephotos.security.SecretStore
import com.privatephotos.storage.PrivatePhotosDatabase
import com.privatephotos.storage.SourceRevisionEntity
import kotlinx.coroutines.test.runTest
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.io.File
import java.net.InetAddress
import java.util.UUID

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class BackupEngineTest {

    @Test
    fun pairingAndPermissionKeepActivationDisabledAndMakeZeroMediaReadsUntilEnabled() = runTest {
        val context = ApplicationProvider.getApplicationContext<Application>()
        val dbFile = File(context.filesDir, "engine_${UUID.randomUUID()}.db")
        val cipher = InMemoryAesGcmCipher()
        val secretStore = SecretStore(cipher)

        val localhost = InetAddress.getByName("127.0.0.1").canonicalHostName
        val heldCert = HeldCertificate.Builder().addSubjectAlternativeName(localhost).addSubjectAlternativeName("localhost").build()
        val serverCerts = HandshakeCertificates.Builder().heldCertificate(heldCert).build()
        val clientCerts = HandshakeCertificates.Builder().addTrustedCertificate(heldCert.certificate).build()

        val server = MockWebServer()
        server.useHttps(serverCerts.sslSocketFactory(), false)
        server.start()
        try {
            val okClient = OkHttpClient.Builder()
                .sslSocketFactory(clientCerts.sslSocketFactory(), clientCerts.trustManager)
                .followRedirects(false)
                .followSslRedirects(false)
                .build()
            val api = ApiClient(okClient)
            val host = "localhost:${server.port}"

            val db1 = Room.databaseBuilder(context, PrivatePhotosDatabase::class.java, dbFile.absolutePath)
                .allowMainThreadQueries()
                .build()
            val engine = BackupEngine(context, db1, secretStore, api) { 34 }

            // Fresh install: unpaired & disabled
            val initial = engine.readStatus()
            assertFalse(initial.isPaired)
            assertFalse(initial.backupEnabled)
            assertEquals(BackupControlState.UNPAIRED, initial.controlState)

            // Grant permissions before pairing: still disabled, zero uploads
            shadowOf(context).grantPermissions(
                Manifest.permission.READ_MEDIA_IMAGES,
                Manifest.permission.ACCESS_MEDIA_LOCATION,
            )

            // Pair device -> enrolled, but backupEnabled MUST remain false (AC02)
            server.enqueue(
                MockResponse()
                    .setResponseCode(201)
                    .setBody("""{"id":"ignored-by-server-echo-check","enrolled_at":"2026-12-04T12:00:00Z"}"""),
            )
            val epoch = UUID.randomUUID().toString()
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setBody("""{"id":"ignored","completed_count":3,"last_success_at":"2026-12-04T12:05:00Z","accepting":true,"reason":"ok","max_file_bytes":67108864,"recovery_epoch":"$epoch"}"""),
            )
            val paired = engine.pair(host, "invite-abc", "Owner Pixel")
            assertTrue(paired.isPaired)
            assertFalse(paired.backupEnabled)
            assertEquals(BackupControlState.DISABLED, paired.controlState)
            assertEquals(PermissionScope.FULL, paired.permissionScope)
            assertEquals(3, paired.completedCount)
            assertEquals(epoch, paired.recoveryEpoch)
            // Only 2 HTTP requests made (enroll + status); ZERO backup/media uploads
            assertEquals(2, server.requestCount)

            // Enable -> transitions to ENABLED; pause -> PAUSED; resume -> ENABLED; disable -> DISABLED
            val enabled = engine.enable()
            assertTrue(enabled.backupEnabled)
            assertEquals(BackupControlState.ENABLED, enabled.controlState)

            val paused = engine.pause()
            assertFalse(paused.backupEnabled)
            assertEquals(BackupControlState.PAUSED, paused.controlState)

            val resumed = engine.resume()
            assertTrue(resumed.backupEnabled)
            assertEquals(BackupControlState.ENABLED, resumed.controlState)

            // Permission loss blocks active state visibly
            shadowOf(context).denyPermissions(Manifest.permission.READ_MEDIA_IMAGES)
            val blocked = engine.readStatus()
            assertEquals(PermissionScope.DENIED, blocked.permissionScope)
            assertEquals(BackupControlState.PERMISSION_BLOCKED, blocked.controlState)

            // Simulate process recreation: reopen Room DB with fresh engine instance
            db1.close()
            val db2 = Room.databaseBuilder(context, PrivatePhotosDatabase::class.java, dbFile.absolutePath)
                .allowMainThreadQueries()
                .build()
            val scheduler = RecordingWorkScheduler()
            val engine2 = BackupEngine(context, db2, secretStore, api, workScheduler = scheduler) { 34 }
            val recreated = engine2.readStatus()
            assertTrue(recreated.isPaired)
            assertEquals(host, recreated.destinationHost)
            assertEquals(BackupControlState.PERMISSION_BLOCKED, recreated.controlState)

            shadowOf(context).grantPermissions(Manifest.permission.READ_MEDIA_IMAGES)
            val installed = checkNotNull(db2.installationDao().get())
            db2.installationDao().upsert(installed.copy(lastPeriodicScanAtMs = 1_000L, lastAuditedRecoveryEpoch = epoch))
            db2.sourceRevisionDao().upsert(
                SourceRevisionEntity(
                    localRowId = "queued-photo",
                    volumeName = "external",
                    mediaStoreEpoch = "media-epoch",
                    mediaId = 1L,
                    observedVersion = null,
                    observedSizeBytes = 100L,
                    observedModTimeSec = 1L,
                    revisionUuid = UUID.randomUUID().toString(),
                    filename = "queued.jpg",
                    folder = null,
                    capturedMs = null,
                    expectedSha256 = null,
                    state = "pending",
                    attempt = 0,
                    nextRetryMs = 0L,
                    leaseExpiryMs = null,
                    receiptId = null,
                    errorCode = null,
                ),
            )
            server.enqueue(
                MockResponse().setResponseCode(403)
                    .setBody("""{"error":{"code":"forbidden","message":"peer identity verification failed"}}"""),
            )
            val recovering = engine2.refreshStatus()
            assertTrue(recovering.backupEnabled)
            assertEquals(1, recovering.pendingCount)
            assertEquals(1, scheduler.dailyCalls)
            assertEquals(listOf(0L), scheduler.uploadDelays)

            fun revoke() = MockResponse().setResponseCode(403)
                .setBody("""{"error":{"code":"revoked","message":"suspended"}}""")
            fun reopen() = MockResponse().setResponseCode(200)
                .setBody("""{"id":"ignored","completed_count":3,"accepting":true,"reason":"ok","max_file_bytes":67108864,"recovery_epoch":"$epoch"}""")
            server.enqueue(revoke())
            val suspended = engine2.refreshStatus()
            assertFalse(suspended.backupEnabled)
            assertEquals(1, scheduler.cancelCalls)
            assertEquals(1, scheduler.reopenCalls)
            assertEquals(1, suspended.pendingCount)

            // Upgrade from the previous APK while the installation is already suspended.
            val legacy = checkNotNull(db2.installationDao().get()).copy(lastErrorCode = "permission")
            db2.installationDao().upsert(legacy)
            server.enqueue(reopen())
            val restored = BackupEngine(context, db2, secretStore, api, workScheduler = scheduler) { 34 }
                .refreshStatus()
            assertTrue(restored.backupEnabled)
            assertEquals(suspended.installationId, restored.installationId)
            assertEquals(1, restored.pendingCount)
            assertEquals(1, scheduler.cancelReopenCalls)
            assertEquals(1, scheduler.catchUpCalls)
            assertTrue(scheduler.lastCatchUpForceFull)

            engine2.pause()
            server.enqueue(revoke())
            assertEquals(BackupControlState.PAUSED, engine2.refreshStatus().controlState)
            server.enqueue(reopen())
            val pausedAfterRelaunch = BackupEngine(context, db2, secretStore, api, workScheduler = scheduler) { 34 }
                .refreshStatus()
            assertEquals(BackupControlState.PAUSED, pausedAfterRelaunch.controlState)
            assertEquals(1, scheduler.reopenCalls)
            assertEquals(1, scheduler.catchUpCalls)
            assertEquals(listOf(0L), scheduler.uploadDelays)

            engine2.resume()
            server.enqueue(revoke())
            assertFalse(engine2.refreshStatus().backupEnabled)
            assertEquals(2, scheduler.reopenCalls)
            server.enqueue(MockResponse().setResponseCode(401)
                .setBody("""{"error":{"code":"invalid_credential","message":"removed"}}"""))
            val removed = engine2.refreshStatus()
            assertEquals("invalid_credential", removed.serverReason)
            assertFalse(removed.backupEnabled)
            assertEquals(2, scheduler.reopenCalls)

            val disabled = engine2.disable()
            assertFalse(disabled.backupEnabled)
            assertEquals(BackupControlState.DISABLED, disabled.controlState)

            db2.close()
        } finally {
            server.shutdown()
            dbFile.delete()
        }
    }
}
