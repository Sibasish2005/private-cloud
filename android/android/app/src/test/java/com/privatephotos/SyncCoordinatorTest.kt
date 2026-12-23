package com.privatephotos

import android.Manifest
import android.app.Application
import androidx.room.Room
import androidx.test.core.app.ApplicationProvider
import com.privatephotos.engine.BackoffPolicy
import com.privatephotos.engine.BackupEngine
import com.privatephotos.engine.SyncCoordinator
import com.privatephotos.media.MediaOpener
import com.privatephotos.media.MediaRow
import com.privatephotos.media.MediaStoreScanner
import com.privatephotos.media.OriginalOpenResult
import com.privatephotos.model.BackupControlState
import com.privatephotos.net.ApiClient
import com.privatephotos.security.SecretStore
import com.privatephotos.storage.InstallationEntity
import com.privatephotos.storage.PrivatePhotosDatabase
import com.privatephotos.storage.SourceRevisionDao
import com.privatephotos.storage.SourceRevisionEntity
import kotlinx.coroutines.test.runTest
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.io.ByteArrayInputStream
import java.net.InetAddress
import java.security.MessageDigest
import java.util.UUID

class FakeMediaOpener(
    private val bytesById: MutableMap<Long, ByteArray> = mutableMapOf(),
) : MediaOpener {
    var onOpenHook: ((Long) -> Unit)? = null

    override fun openOriginal(volumeName: String, mediaId: Long): OriginalOpenResult {
        val data = bytesById[mediaId]
            ?: return OriginalOpenResult.Unavailable("original_unavailable", "missing test fixture")
        return OriginalOpenResult.Opened {
            onOpenHook?.invoke(mediaId)
            ByteArrayInputStream(data)
        }
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class SyncCoordinatorTest {

    private fun buildHttpsHarness(): Triple<MockWebServer, ApiClient, String> {
        val localhost = InetAddress.getByName("127.0.0.1").canonicalHostName
        val heldCert = HeldCertificate.Builder()
            .addSubjectAlternativeName(localhost)
            .addSubjectAlternativeName("localhost")
            .build()
        val serverCerts = HandshakeCertificates.Builder().heldCertificate(heldCert).build()
        val clientCerts = HandshakeCertificates.Builder().addTrustedCertificate(heldCert.certificate).build()
        val server = MockWebServer()
        server.useHttps(serverCerts.sslSocketFactory(), false)
        server.start()
        val client = OkHttpClient.Builder()
            .sslSocketFactory(clientCerts.sslSocketFactory(), clientCerts.trustManager)
            .followRedirects(false)
            .followSslRedirects(false)
            .build()
        return Triple(server, ApiClient(client), "localhost:${server.port}")
    }

    private fun shaHex(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

    private fun seedInstall(
        secretStore: SecretStore,
        host: String,
        state: String = "enabled",
        epoch: Long = 1L,
        recoveryEpoch: String = UUID.randomUUID().toString(),
    ): InstallationEntity {
        val enc = secretStore.encryptSecret(ByteArray(32) { (it + 7).toByte() })
        return InstallationEntity(
            id = 1,
            installationId = UUID.randomUUID().toString(),
            endpointHost = host,
            controlEpoch = epoch,
            activationState = state,
            encryptedSecretB64 = enc.ciphertextB64,
            secretIvB64 = enc.ivB64,
            lastContactResult = "Paired",
            lastContactAtMs = 1000L,
            lastConfirmedSuccessAtMs = null,
            serverReason = "ok",
            recoveryEpoch = recoveryEpoch,
            lastAuditedRecoveryEpoch = recoveryEpoch,
            completedCount = 0,
        )
    }

    @Test
    fun backoffPolicyDoublesToMaxAndHonorsRetryAfter() {
        assertEquals(30_000L, BackoffPolicy.nextDelayMs(0, jitter = { 1.0 }))
        assertEquals(60_000L, BackoffPolicy.nextDelayMs(1, jitter = { 1.0 }))
        assertEquals(21_600_000L, BackoffPolicy.nextDelayMs(20, jitter = { 1.0 }))
        assertEquals(3_600_000L, BackoffPolicy.nextDelayMs(0, retryAfterSeconds = 3600L, jitter = { 1.0 }))
    }

    @Test
    fun dailyScanUploadsNewPhotoOnceAndKeepsExistingReceipt() = runTest {
        val context = ApplicationProvider.getApplicationContext<Application>()
        shadowOf(context).grantPermissions(Manifest.permission.READ_MEDIA_IMAGES, Manifest.permission.ACCESS_MEDIA_LOCATION)
        val db = Room.inMemoryDatabaseBuilder(context, PrivatePhotosDatabase::class.java)
            .allowMainThreadQueries().build()
        val secrets = SecretStore(InMemoryAesGcmCipher())
        val (server, api, host) = buildHttpsHarness()
        try {
            val install = seedInstall(secrets, host)
            db.installationDao().upsert(install)
            val volume = "external_primary"
            val media = FakeMediaStoreClient()
            val payload = "new image".toByteArray()
            val old = MediaRow(volume, 1L, "old.webp", "DCIM/Camera/", null, 9L, 10L, 1000L, "image/webp", 10L)
            media.rowsByVolume[volume] = listOf(old)
            val scanner = MediaStoreScanner(context, db, media)
            scanner.scan()
            val dao = db.sourceRevisionDao()
            val saved = dao.getByLocalRowId("$volume:1")!!
            dao.upsert(saved.copy(state = SourceRevisionDao.STATE_COMPLETE, receiptId = "old-receipt"))

            media.snapshots[volume] = com.privatephotos.media.VolumeVersionSnapshot(volume, "v1", 11L)
            media.rowsByVolume[volume] = listOf(old, old.copy(
                mediaId = 2L, displayName = "new.webp", sizeBytes = payload.size.toLong(), generationModified = 11L,
            ))
            scanner.scan()
            val key = dao.getByLocalRowId("$volume:2")!!.revisionUuid
            val coordinator = SyncCoordinator(
                context, db, secrets, api, media, FakeMediaOpener(mutableMapOf(2L to payload)), scanner,
                isMeteredNetwork = { false },
                uploadPreparer = com.privatephotos.media.PassThroughUploadPreparer,
            )
            val uploads = java.util.concurrent.atomic.AtomicInteger()
            server.dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest) = when (request.path) {
                    "/api/v1/device/status" -> MockResponse().setBody(
                        """{"id":"id","completed_count":1,"accepting":true,"reason":"ok","max_file_bytes":67108864,"recovery_epoch":"${install.recoveryEpoch}"}""",
                    )
                    "/api/v1/device/backups/$key" -> {
                        uploads.incrementAndGet()
                        MockResponse().setResponseCode(201).setBody(
                            """{"id":"new-receipt","source_key":"$key","image_id":"i","sha256":"${shaHex(payload)}","size_bytes":${payload.size},"backed_up_at":"2026-12-21T02:00:00Z","integrity":"verified"}""",
                        )
                    }
                    "/api/v1/device/report" -> MockResponse().setResponseCode(204)
                    else -> MockResponse().setResponseCode(404)
                }
            }
            assertEquals(1, coordinator.runUploadSlice().uploadedCount)
            scanner.scan()
            assertEquals(0, coordinator.runUploadSlice().uploadedCount)
            assertEquals(1, uploads.get())
            assertEquals("old-receipt", dao.getByLocalRowId("$volume:1")!!.receiptId)
            assertEquals("new-receipt", dao.getByLocalRowId("$volume:2")!!.receiptId)
        } finally {
            server.shutdown()
            db.close()
        }
    }

    @Test
    fun uploadsOriginalReconcilesLostReplyAndRotatesAround507CapacityHold() = runTest {
        val context = ApplicationProvider.getApplicationContext<Application>()
        val db = Room.inMemoryDatabaseBuilder(context, PrivatePhotosDatabase::class.java)
            .allowMainThreadQueries().build()
        val secretStore = SecretStore(InMemoryAesGcmCipher())
        val (server, apiClient, host) = buildHttpsHarness()
        try {
            shadowOf(context).grantPermissions(
                Manifest.permission.READ_MEDIA_IMAGES,
                Manifest.permission.ACCESS_MEDIA_LOCATION,
            )
            val epoch = UUID.randomUUID().toString()
            db.installationDao().upsert(seedInstall(secretStore, host, recoveryEpoch = epoch))

            val largeBytes = ByteArray(2048) { 0x41 }
            val smallBytes = ByteArray(128) { 0x42 }
            val thirdBytes = ByteArray(256) { 0x43 }

            val mediaClient = FakeMediaStoreClient().apply {
                snapshots["external_primary"] = com.privatephotos.media.VolumeVersionSnapshot("external_primary", "v1", 10L)
                rowsByVolume["external_primary"] = listOf(
                    MediaRow("external_primary", 1L, "big.jpg", "DCIM/Camera/", null, largeBytes.size.toLong(), 10L, 1000L, "image/jpeg", 1L),
                    MediaRow("external_primary", 2L, "small.png", "Pictures/Screenshots/", null, smallBytes.size.toLong(), 11L, 1100L, "image/png", 2L),
                    MediaRow("external_primary", 3L, "third.webp", "DCIM/Camera/", null, thirdBytes.size.toLong(), 12L, 1200L, "image/webp", 3L),
                )
            }
            val opener = FakeMediaOpener(mutableMapOf(1L to largeBytes, 2L to smallBytes, 3L to thirdBytes))
            val scanner = MediaStoreScanner(context, db, mediaClient, sdkIntProvider = { 34 })

            val revDao = db.sourceRevisionDao()
            // 1. Seed initial scan
            scanner.scan()
            // Row 3 was in flight when the app stopped. The server committed the photo.
            val r1 = revDao.getByLocalRowId("external_primary:1")!!
            val r2 = revDao.getByLocalRowId("external_primary:2")!!
            val r3 = revDao.getByLocalRowId("external_primary:3")!!
            revDao.upsertAll(
                listOf(
                    r1.copy(nextRetryMs = 1L),
                    r2.copy(nextRetryMs = 2L),
                    r3.copy(
                        state = SourceRevisionDao.STATE_SENDING,
                        expectedSha256 = shaHex(thirdBytes),
                        leaseExpiryMs = 10_005_000L,
                    ),
                ),
            )

            var putCallsForSmall = 0
            var putCallsForThird = 0
            server.dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    val path = request.path.orEmpty()
                    return when {
                        path.startsWith("/api/v1/device/status") -> MockResponse().setResponseCode(200)
                            .setBody("""{"id":"id","completed_count":2,"last_success_at":"2026-12-04T12:10:00Z","accepting":true,"reason":"ok","max_file_bytes":67108864,"recovery_epoch":"$epoch"}""")
                        path == "/api/v1/device/report" -> MockResponse().setResponseCode(204)
                        request.method == "GET" && path == "/api/v1/device/backups/${r3.revisionUuid}" ->
                            MockResponse().setResponseCode(200)
                                .setBody("""{"id":"rcpt-3","source_key":"${r3.revisionUuid}","image_id":"img-3","sha256":"${shaHex(thirdBytes)}","size_bytes":${thirdBytes.size},"backed_up_at":"2026-12-04T12:09:00Z","integrity":"verified"}""")
                        request.method == "PUT" && path == "/api/v1/device/backups/${r1.revisionUuid}" ->
                            MockResponse().setResponseCode(507)
                                .setBody("""{"error":{"code":"disk_low","message":"low space","request_id":"1"}}""")
                        request.method == "PUT" && path == "/api/v1/device/backups/${r2.revisionUuid}" -> {
                            putCallsForSmall += 1
                            MockResponse().setResponseCode(201)
                                .setBody("""{"id":"rcpt-2","source_key":"${r2.revisionUuid}","image_id":"img-2","sha256":"${shaHex(smallBytes)}","size_bytes":${smallBytes.size},"backed_up_at":"2026-12-04T12:11:00Z","integrity":"verified"}""")
                        }
                        request.method == "PUT" && path == "/api/v1/device/backups/${r3.revisionUuid}" -> {
                            putCallsForThird += 1
                            MockResponse().setResponseCode(500)
                        }
                        else -> MockResponse().setResponseCode(404)
                    }
                }
            }

            var now = 10_000_000L
            val coordinator = SyncCoordinator(
                context = context,
                db = db,
                secretStore = secretStore,
                apiClient = apiClient,
                mediaClient = mediaClient,
                mediaOpener = opener,
                scanner = scanner,
                sdkIntProvider = { 34 },
                clockMs = { now },
                jitterRatio = { 1.0 },
                uploadPreparer = com.privatephotos.media.PassThroughUploadPreparer,
            )

            val outcome = coordinator.runUploadSlice()
            assertEquals(0, outcome.reconciledCount)
            assertEquals(1, outcome.uploadedCount)
            assertEquals(1, putCallsForSmall) // Rotated past 507 big.jpg and uploaded small.png!
            assertEquals(SourceRevisionDao.STATE_COMPLETE, revDao.getByLocalRowId("external_primary:2")!!.state)
            assertEquals(SourceRevisionDao.STATE_CAPACITY_HOLD, revDao.getByLocalRowId("external_primary:1")!!.state)
            assertEquals(5_000L, outcome.followUpDelayMs)

            now += 5_000L
            val recovered = coordinator.runUploadSlice()
            assertEquals(1, recovered.reconciledCount)
            assertEquals(0, putCallsForThird)
            assertEquals(SourceRevisionDao.STATE_COMPLETE, revDao.getByLocalRowId("external_primary:3")!!.state)
            assertEquals(BackoffPolicy.CAPACITY_HOLD_PROBE_MS - 5_000L, recovered.followUpDelayMs)
        } finally {
            server.shutdown()
            db.close()
        }
    }

    @Test
    fun midUploadPauseCancelsStreamAndRecoveryAuditRequeuesMissingReceipt() = runTest {
        val context = ApplicationProvider.getApplicationContext<Application>()
        val db = Room.inMemoryDatabaseBuilder(context, PrivatePhotosDatabase::class.java)
            .allowMainThreadQueries().build()
        val secretStore = SecretStore(InMemoryAesGcmCipher())
        val (server, apiClient, host) = buildHttpsHarness()
        try {
            shadowOf(context).grantPermissions(
                Manifest.permission.READ_MEDIA_IMAGES,
                Manifest.permission.ACCESS_MEDIA_LOCATION,
            )
            val epoch1 = UUID.randomUUID().toString()
            val epoch2 = UUID.randomUUID().toString()
            val install = seedInstall(secretStore, host, recoveryEpoch = epoch1)
            db.installationDao().upsert(install)

            val imgBytes = ByteArray(1024) { 0x55 }
            val mediaClient = FakeMediaStoreClient().apply {
                snapshots["external_primary"] = com.privatephotos.media.VolumeVersionSnapshot("external_primary", "v1", 2L)
                rowsByVolume["external_primary"] = listOf(
                    MediaRow("external_primary", 10L, "p.jpg", "DCIM/Camera/", null, imgBytes.size.toLong(), 10L, 1000L, "image/jpeg", 1L),
                )
            }
            val scanner = MediaStoreScanner(context, db, mediaClient, sdkIntProvider = { 34 })
            scanner.scan()

            // When opener streams for PUT, simulate owner tapping Pause (activationState=paused, epoch=2)
            var opens = 0
            val opener = FakeMediaOpener(mutableMapOf(10L to imgBytes)).apply {
                onOpenHook = {
                    opens += 1
                    if (opens == 2) {
                        kotlinx.coroutines.runBlocking {
                            db.installationDao().upsert(install.copy(activationState = "paused", controlEpoch = 2L))
                        }
                    }
                }
            }

            server.dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    val path = request.path.orEmpty()
                    return when {
                        path.startsWith("/api/v1/device/status") -> MockResponse().setResponseCode(200)
                            .setBody("""{"id":"id","completed_count":0,"last_success_at":null,"accepting":true,"reason":"ok","max_file_bytes":67108864,"recovery_epoch":"$epoch1"}""")
                        path == "/api/v1/device/report" -> MockResponse().setResponseCode(204)
                        else -> MockResponse().setResponseCode(500)
                    }
                }
            }

            val coordinator = SyncCoordinator(
                context = context,
                db = db,
                secretStore = secretStore,
                apiClient = apiClient,
                mediaClient = mediaClient,
                mediaOpener = opener,
                scanner = scanner,
                sdkIntProvider = { 34 },
                uploadPreparer = com.privatephotos.media.PassThroughUploadPreparer,
            )
            val cancelledOutcome = coordinator.runUploadSlice()
            assertEquals(0, cancelledOutcome.uploadedCount)
            // Must NOT mark complete; because hash was persisted before PUT, cancellation leaves 'uncertain' for safe receipt check on Resume!
            val afterPause = db.sourceRevisionDao().getByLocalRowId("external_primary:10")!!
            assertEquals(SourceRevisionDao.STATE_UNCERTAIN, afterPause.state)

            // Resume & epoch change audit: simulate item 10 previously complete under epoch1, server switched to epoch2 & lost receipt -> 404 -> requeued pending!
            opener.onOpenHook = null
            db.installationDao().upsert(install.copy(activationState = "enabled", controlEpoch = 3L, recoveryEpoch = epoch1, lastAuditedRecoveryEpoch = epoch1))
            db.sourceRevisionDao().upsert(
                afterPause.copy(
                    state = SourceRevisionDao.STATE_COMPLETE,
                    expectedSha256 = shaHex(imgBytes),
                    receiptId = "old-rcpt",
                    auditedEpoch = epoch1,
                ),
            )
            server.dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    val path = request.path.orEmpty()
                    return when {
                        path.startsWith("/api/v1/device/status") -> MockResponse().setResponseCode(200)
                            .setBody("""{"id":"id","completed_count":0,"last_success_at":null,"accepting":true,"reason":"ok","max_file_bytes":67108864,"recovery_epoch":"$epoch2"}""")
                        path == "/api/v1/device/report" -> MockResponse().setResponseCode(204)
                        request.method == "GET" && path == "/api/v1/device/backups/${afterPause.revisionUuid}" ->
                            MockResponse().setResponseCode(404).setBody("""{"error":{"code":"not_found","message":"missing","request_id":"1"}}""")
                        request.method == "PUT" && path == "/api/v1/device/backups/${afterPause.revisionUuid}" ->
                            MockResponse().setResponseCode(201)
                                .setBody("""{"id":"new-rcpt","source_key":"${afterPause.revisionUuid}","image_id":"img-1","sha256":"${shaHex(imgBytes)}","size_bytes":${imgBytes.size},"backed_up_at":"2026-12-04T13:00:00Z","integrity":"verified"}""")
                        else -> MockResponse().setResponseCode(404)
                    }
                }
            }

            val healed = coordinator.runUploadSlice()
            assertEquals(1, healed.uploadedCount)
            val restored = db.sourceRevisionDao().getByLocalRowId("external_primary:10")!!
            assertEquals(SourceRevisionDao.STATE_COMPLETE, restored.state)
            assertEquals("new-rcpt", restored.receiptId)
            assertNull(healed.followUpDelayMs)
        } finally {
            server.shutdown()
            db.close()
        }
    }

    @Test
    fun revocationStopsUploadsUntilReopenedWithSameIdentity() = runTest {
        val context = ApplicationProvider.getApplicationContext<Application>()
        val db = Room.inMemoryDatabaseBuilder(context, PrivatePhotosDatabase::class.java)
            .allowMainThreadQueries().build()
        val secretStore = SecretStore(InMemoryAesGcmCipher())
        val (server, apiClient, host) = buildHttpsHarness()
        try {
            shadowOf(context).grantPermissions(
                Manifest.permission.READ_MEDIA_IMAGES,
                Manifest.permission.ACCESS_MEDIA_LOCATION,
            )
            db.installationDao().upsert(seedInstall(secretStore, host))
            val mediaClient = FakeMediaStoreClient()
            val payload = "queued photo".toByteArray()
            mediaClient.snapshots["external_primary"] =
                com.privatephotos.media.VolumeVersionSnapshot("external_primary", "v1", 10L)
            mediaClient.rowsByVolume["external_primary"] = listOf(
                MediaRow("external_primary", 1L, "resume.webp", "DCIM/Camera/", null,
                    payload.size.toLong(), 10L, 1000L, "image/webp", 1L),
            )
            val scanner = MediaStoreScanner(context, db, mediaClient, sdkIntProvider = { 34 })
            scanner.scan()
            val key = db.sourceRevisionDao().getByLocalRowId("external_primary:1")!!.revisionUuid
            val coordinator = SyncCoordinator(
                context = context,
                db = db,
                secretStore = secretStore,
                apiClient = apiClient,
                mediaClient = mediaClient,
                mediaOpener = FakeMediaOpener(mutableMapOf(1L to payload)),
                scanner = scanner,
                isMeteredNetwork = { false },
                uploadPreparer = com.privatephotos.media.PassThroughUploadPreparer,
                sdkIntProvider = { 34 },
            )
            server.enqueue(
                MockResponse().setResponseCode(503)
                    .setBody("""{"error":{"code":"unavailable","message":"Identity service unavailable"}}"""),
            )
            val unavailable = coordinator.runUploadSlice()
            assertTrue(!unavailable.revokedOrInvalid)
            assertTrue(unavailable.followUpDelayMs != null)
            assertEquals("enabled", db.installationDao().get()!!.activationState)

            val queue = server.dispatcher
            val enabled = db.installationDao().get()!!
            server.dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    kotlinx.coroutines.runBlocking {
                        db.installationDao().upsert(
                            enabled.copy(activationState = "paused", controlEpoch = enabled.controlEpoch + 1),
                        )
                    }
                    return MockResponse().setResponseCode(200)
                        .setBody("""{"id":"id","completed_count":0,"accepting":true,"reason":"ok","max_file_bytes":67108864,"recovery_epoch":"${enabled.recoveryEpoch}"}""")
                }
            }
            assertNull(coordinator.runUploadSlice().followUpDelayMs)
            val paused = db.installationDao().get()!!
            assertEquals("paused", paused.activationState)
            assertEquals(enabled.controlEpoch + 1, paused.controlEpoch)
            db.installationDao().upsert(paused.copy(activationState = "enabled", controlEpoch = paused.controlEpoch + 1))
            server.dispatcher = queue

            server.enqueue(
                MockResponse()
                    .setResponseCode(403)
                    .setBody("""{"error":{"code":"revoked","message":"device revoked","request_id":"9"}}"""),
            )

            val outcome = coordinator.runUploadSlice()
            assertTrue(outcome.revokedOrInvalid)
            assertNull(outcome.followUpDelayMs)
            val inst = db.installationDao().get()!!
            assertEquals("disabled", inst.activationState)
            assertEquals("revoked", inst.serverReason)
            val scheduler = RecordingWorkScheduler()
            val engine = BackupEngine(context, db, secretStore, apiClient, workScheduler = scheduler) { 34 }
            server.enqueue(MockResponse().setResponseCode(403)
                .setBody("""{"error":{"code":"revoked","message":"suspended"}}"""))
            assertTrue(!engine.refreshStatus().backupEnabled)
            server.enqueue(MockResponse().setResponseCode(503)
                .setBody("""{"error":{"code":"unavailable","message":"try later"}}"""))
            assertEquals("revoked", engine.refreshStatus().serverReason)
            assertEquals(2, scheduler.reopenCalls)
            assertEquals(0, scheduler.catchUpCalls)
            assertTrue(scheduler.uploadDelays.isEmpty())

            val status = """{"id":"id","completed_count":0,"accepting":true,"reason":"ok","max_file_bytes":67108864,"recovery_epoch":"${inst.recoveryEpoch}"}"""
            server.enqueue(MockResponse().setBody(status))
            val reopened = engine.refreshStatus()
            assertTrue(reopened.backupEnabled)
            assertEquals(inst.installationId, reopened.installationId)
            assertEquals(1, scheduler.cancelReopenCalls)
            assertEquals(1, scheduler.dailyCalls)
            assertEquals(1, scheduler.catchUpCalls)
            assertTrue(scheduler.lastCatchUpForceFull)
            scanner.scan(forceFullReconciliation = scheduler.lastCatchUpForceFull)
            server.enqueue(MockResponse().setBody(status))
            server.enqueue(MockResponse().setResponseCode(201)
                .setBody("""{"id":"r","source_key":"$key","image_id":"i","sha256":"${shaHex(payload)}","size_bytes":${payload.size},"backed_up_at":"2026-12-01T00:00:00Z","integrity":"verified"}"""))
            server.enqueue(MockResponse().setResponseCode(204))
            assertEquals(1, coordinator.runUploadSlice().uploadedCount)
            val uploaded = db.sourceRevisionDao().getByLocalRowId("external_primary:1")!!
            assertEquals(key, uploaded.revisionUuid)
            assertEquals(SourceRevisionDao.STATE_COMPLETE, uploaded.state)
        } finally {
            server.shutdown()
            db.close()
        }
    }

    @Test
    fun meteredDailyCapStopsAfterLimitAndWebpExtensionReplacesOriginal() = runTest {
        assertEquals(
            "IMG_2026.webp",
            com.privatephotos.media.AndroidWebpPreparer.replaceExtensionWithWebp("IMG_2026.jpg"),
        )
        assertEquals(
            "photo.webp",
            com.privatephotos.media.AndroidWebpPreparer.replaceExtensionWithWebp("photo.PNG"),
        )

        val context = ApplicationProvider.getApplicationContext<Application>()
        shadowOf(context).grantPermissions(
            Manifest.permission.READ_MEDIA_IMAGES,
            Manifest.permission.ACCESS_MEDIA_LOCATION,
        )
        context.getSharedPreferences("private_photos_metered_quota", android.content.Context.MODE_PRIVATE)
            .edit().clear().commit()

        val db = Room.inMemoryDatabaseBuilder(context, PrivatePhotosDatabase::class.java)
            .allowMainThreadQueries().build()
        val secretStore = SecretStore(InMemoryAesGcmCipher())
        val (server, apiClient, host) = buildHttpsHarness()
        try {
            val install = seedInstall(secretStore, host)
            db.installationDao().upsert(install)
            val now = 1_700_000_000_000L
            val payload1 = "123456".toByteArray()
            val payload2 = "abcdef".toByteArray()
            val mediaClient = FakeMediaStoreClient().apply {
                snapshots["external_primary"] = com.privatephotos.media.VolumeVersionSnapshot("external_primary", "v1", 10L)
                rowsByVolume["external_primary"] = listOf(
                    MediaRow("external_primary", 11L, "a.jpg", "DCIM/Camera/", null, payload1.size.toLong(), 10L, 1000L, "image/jpeg", 1L),
                    MediaRow("external_primary", 12L, "b.jpg", "DCIM/Camera/", null, payload2.size.toLong(), 11L, 1100L, "image/jpeg", 2L),
                )
            }
            val opener = FakeMediaOpener(mutableMapOf(11L to payload1, 12L to payload2))
            val scanner = MediaStoreScanner(context, db, mediaClient, sdkIntProvider = { 34 })
            scanner.scan()
            val coordinator = SyncCoordinator(
                context = context,
                db = db,
                secretStore = secretStore,
                apiClient = apiClient,
                mediaClient = mediaClient,
                mediaOpener = opener,
                scanner = scanner,
                sdkIntProvider = { 34 },
                clockMs = { now },
                jitterRatio = { 1.0 },
                isMeteredNetwork = { true },
                meteredDailyLimitBytes = payload1.size.toLong(),
                uploadPreparer = com.privatephotos.media.PassThroughUploadPreparer,
            )

            server.enqueue(
                MockResponse().setResponseCode(200)
                    .setBody("""{"id":"id","completed_count":0,"accepting":true,"reason":"ok","max_file_bytes":67108864,"recovery_epoch":"${install.recoveryEpoch}"}"""),
            )
            val sha1 = MessageDigest.getInstance("SHA-256").digest(payload1).joinToString("") { "%02x".format(it) }
            server.enqueue(
                MockResponse().setResponseCode(201)
                    .setBody("""{"id":"r-1","source_key":"k","image_id":"i-1","sha256":"$sha1","size_bytes":${payload1.size},"backed_up_at":"2026-12-01T00:00:00Z","integrity":"verified"}"""),
            )
            server.enqueue(MockResponse().setResponseCode(200).setBody("{}"))

            val outcome = coordinator.runUploadSlice()
            assertEquals(1, outcome.uploadedCount)
            assertEquals(BackoffPolicy.CAPACITY_HOLD_PROBE_MS, outcome.followUpDelayMs)
            assertEquals("Mobile data daily limit reached", db.installationDao().get()!!.lastContactResult)
        } finally {
            server.shutdown()
            db.close()
        }
    }
}
