package com.privatephotos

import android.Manifest
import android.app.Application
import androidx.room.Room
import androidx.test.core.app.ApplicationProvider
import com.privatephotos.media.MediaRow
import com.privatephotos.media.MediaStoreClient
import com.privatephotos.media.MediaStoreQueryException
import com.privatephotos.media.MediaStoreScanner
import com.privatephotos.media.VolumeVersionSnapshot
import com.privatephotos.storage.InstallationEntity
import com.privatephotos.storage.PrivatePhotosDatabase
import com.privatephotos.storage.SourceRevisionDao
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.io.File
import java.util.UUID

class FakeMediaStoreClient : MediaStoreClient {
    var volumes: List<String> = listOf("external_primary")
    var snapshots: MutableMap<String, VolumeVersionSnapshot?> = mutableMapOf(
        "external_primary" to VolumeVersionSnapshot("external_primary", "v1", 10L),
    )
    var rowsByVolume: MutableMap<String, List<MediaRow>> = mutableMapOf()
    var queryCalls = 0
    var failPageQuery = false

    override fun listActiveVolumes(): List<String> = volumes

    override fun readVolumeSnapshot(volumeName: String): VolumeVersionSnapshot? = snapshots[volumeName]

    override fun queryIncrementalPage(
        volumeName: String,
        afterGeneration: Long,
        upToGeneration: Long,
        afterMediaId: Long,
        limit: Int,
    ): List<MediaRow> {
        if (failPageQuery) throw MediaStoreQueryException()
        queryCalls += 1
        val all = rowsByVolume[volumeName].orEmpty()
        return all
            .filter { row ->
                val gen = row.generationModified ?: 0L
                val afterKey = gen > afterGeneration || (gen == afterGeneration && row.mediaId > afterMediaId)
                afterKey && gen <= upToGeneration && row.sizeBytes > 0L
            }
            .sortedWith(compareBy<MediaRow> { it.generationModified ?: 0L }.thenBy { it.mediaId })
            .take(limit)
    }

    override fun queryFullPage(volumeName: String, afterMediaId: Long, limit: Int): List<MediaRow> {
        if (failPageQuery) throw MediaStoreQueryException()
        queryCalls += 1
        val all = rowsByVolume[volumeName].orEmpty()
        return all
            .filter { it.mediaId > afterMediaId && it.sizeBytes > 0L }
            .sortedBy { it.mediaId }
            .take(limit)
    }

    override fun querySingleRow(volumeName: String, mediaId: Long): MediaRow? =
        rowsByVolume[volumeName]?.firstOrNull { it.mediaId == mediaId }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class MediaStoreScannerTest {

    private fun seedInstall(state: String = "enabled", maxBytes: Long = 67_108_864L) = InstallationEntity(
        id = 1,
        installationId = UUID.randomUUID().toString(),
        endpointHost = "photos.tailnet.ts.net:8443",
        controlEpoch = 1L,
        activationState = state,
        encryptedSecretB64 = "ct",
        secretIvB64 = "iv",
        lastContactResult = "Paired",
        lastContactAtMs = 1000L,
        lastConfirmedSuccessAtMs = null,
        serverReason = "ok",
        recoveryEpoch = UUID.randomUUID().toString(),
        completedCount = 0,
        maxFileBytes = maxBytes,
    )

    @Test
    fun refusesToScanUntilActivationIsEnabled() = runTest {
        val context = ApplicationProvider.getApplicationContext<Application>()
        val db = Room.inMemoryDatabaseBuilder(context, PrivatePhotosDatabase::class.java)
            .allowMainThreadQueries().build()
        try {
            shadowOf(context).grantPermissions(
                Manifest.permission.READ_MEDIA_IMAGES,
                Manifest.permission.ACCESS_MEDIA_LOCATION,
            )
            db.installationDao().upsert(seedInstall(state = "disabled"))
            val client = FakeMediaStoreClient().apply {
                rowsByVolume["external_primary"] = listOf(
                    MediaRow("external_primary", 1L, "a.jpg", "DCIM/Camera/", "Camera", 1024L, 100L, 100000L, "image/jpeg", 5L),
                )
            }
            val scanner = MediaStoreScanner(context, db, client, sdkIntProvider = { 34 })
            val result = scanner.scan()
            assertEquals(0, result.discoveredOrUpdated)
            assertEquals(0, client.queryCalls)
        } finally {
            db.close()
        }
    }

    @Test
    fun keysetPagingResumesAndHandlesFormatsAndLocation() = runTest {
        val context = ApplicationProvider.getApplicationContext<Application>()
        val db = Room.inMemoryDatabaseBuilder(context, PrivatePhotosDatabase::class.java)
            .allowMainThreadQueries().build()
        try {
            shadowOf(context).grantPermissions(Manifest.permission.READ_MEDIA_IMAGES)
            // Start WITHOUT ACCESS_MEDIA_LOCATION on API 34 -> eligible items must be blocked as original_unavailable
            db.installationDao().upsert(seedInstall(state = "enabled", maxBytes = 5_000L))
            val client = FakeMediaStoreClient().apply {
                snapshots["external_primary"] = VolumeVersionSnapshot("external_primary", "v1", 20L)
                rowsByVolume["external_primary"] = listOf(
                    MediaRow("external_primary", 10L, "p1.jpg", "DCIM/Camera/", null, 1000L, 10L, 1000L, "image/jpeg", 10L),
                    MediaRow("external_primary", 20L, "p2.png", "Pictures/Screenshots/", null, 1200L, 11L, 1100L, "image/png", 12L),
                    MediaRow("external_primary", 30L, "anim.heic", "DCIM/Camera/", null, 1500L, 12L, 1200L, "image/heic", 14L),
                    MediaRow("external_primary", 40L, "huge.webp", "DCIM/Camera/", null, 9_000L, 13L, 1300L, "image/webp", 16L),
                )
            }
            var now = 1_000_000L
            val scanner = MediaStoreScanner(context, db, client, sdkIntProvider = { 34 }, pageSize = 2, clockMs = { now })

            // Interrupt after first page of 2 rows
            var pages = 0
            val partial = scanner.scan(shouldContinue = {
                pages += 1
                pages <= 1
            })
            assertTrue(partial.interrupted)
            assertEquals("full:1:20", db.volumeCursorDao().getByVolume("external_primary")!!.pageKey)

            // Resume finishes remaining 2 rows
            now += 1000L
            val full = scanner.scan()
            assertEquals(false, full.interrupted)
            val cursor = db.volumeCursorDao().getByVolume("external_primary")!!
            assertNull(cursor.pageKey)
            assertEquals(20L, cursor.generationUpperBound)

            assertEquals(2, db.sourceRevisionDao().countBlocked())
            assertEquals(2, db.sourceRevisionDao().countUnsupported())
            assertEquals("original_unavailable", db.sourceRevisionDao().findPrimaryBlockedError())

            // Grant ACCESS_MEDIA_LOCATION -> blocked items promote back to pending
            shadowOf(context).grantPermissions(Manifest.permission.ACCESS_MEDIA_LOCATION)
            now += 1000L
            scanner.scan()
            assertEquals(0, db.sourceRevisionDao().countBlocked())
            assertEquals(2, db.sourceRevisionDao().countPending())
        } finally {
            db.close()
        }
    }

    @Test
    fun incrementalEditAndSelectedShrinkWork() = runTest {
        val context = ApplicationProvider.getApplicationContext<Application>()
        val db = Room.inMemoryDatabaseBuilder(context, PrivatePhotosDatabase::class.java)
            .allowMainThreadQueries().build()
        try {
            shadowOf(context).grantPermissions(
                Manifest.permission.READ_MEDIA_IMAGES,
                Manifest.permission.ACCESS_MEDIA_LOCATION,
            )
            db.installationDao().upsert(seedInstall(state = "enabled"))
            val client = FakeMediaStoreClient().apply {
                snapshots["external_primary"] = VolumeVersionSnapshot("external_primary", "v1", 10L)
                rowsByVolume["external_primary"] = listOf(
                    MediaRow("external_primary", 1L, "keep.jpg", "DCIM/Camera/", null, 1000L, 100L, 5000L, "image/jpeg", 5L),
                    MediaRow("external_primary", 2L, "edit.jpg", "DCIM/Camera/", null, 1200L, 101L, 6000L, "image/jpeg", 6L),
                )
            }
            val now = 1_000_000L
            val scanner = MediaStoreScanner(context, db, client, sdkIntProvider = { 34 }, pageSize = 200, clockMs = { now })
            scanner.scan()

            // Simulate both uploaded & complete
            val row1 = db.sourceRevisionDao().getByLocalRowId("external_primary:1")!!
            val row2 = db.sourceRevisionDao().getByLocalRowId("external_primary:2")!!
            db.sourceRevisionDao().upsertAll(
                listOf(
                    row1.copy(state = SourceRevisionDao.STATE_COMPLETE, expectedSha256 = "aa", receiptId = "r1"),
                    row2.copy(state = SourceRevisionDao.STATE_COMPLETE, expectedSha256 = "bb", receiptId = "r2"),
                ),
            )

            // Rescan unchanged -> still complete, same revisionUuid
            scanner.scan()
            assertEquals(row1.revisionUuid, db.sourceRevisionDao().getByLocalRowId("external_primary:1")!!.revisionUuid)
            assertEquals(SourceRevisionDao.STATE_COMPLETE, db.sourceRevisionDao().getByLocalRowId("external_primary:1")!!.state)

            // Row 2 edited -> new generation -> new revisionUuid + pending; row 1 untouched
            client.snapshots["external_primary"] = VolumeVersionSnapshot("external_primary", "v1", 25L)
            client.rowsByVolume["external_primary"] = listOf(
                MediaRow("external_primary", 1L, "keep.jpg", "DCIM/Camera/", null, 1000L, 100L, 5000L, "image/jpeg", 5L),
                MediaRow("external_primary", 2L, "edit.jpg", "DCIM/Camera/", null, 1500L, 200L, 6000L, "image/jpeg", 25L),
            )
            val cursor = db.volumeCursorDao().getByVolume("external_primary")
            client.failPageQuery = true
            assertTrue(scanner.scan().retryRequired)
            assertEquals(cursor, db.volumeCursorDao().getByVolume("external_primary"))
            assertEquals(row2.revisionUuid, db.sourceRevisionDao().getByLocalRowId("external_primary:2")!!.revisionUuid)
            client.failPageQuery = false
            scanner.scan()
            val row2After = db.sourceRevisionDao().getByLocalRowId("external_primary:2")!!
            assertNotEquals(row2.revisionUuid, row2After.revisionUuid)
            assertEquals(SourceRevisionDao.STATE_PENDING, row2After.state)
            assertNull(row2After.expectedSha256)

            // Narrow to SELECTED with only row 2 plus older unselected row 3 (unchanged old timestamp/gen 2)
            shadowOf(context).denyPermissions(Manifest.permission.READ_MEDIA_IMAGES)
            shadowOf(context).grantPermissions("android.permission.READ_MEDIA_VISUAL_USER_SELECTED")
            client.rowsByVolume["external_primary"] = listOf(
                MediaRow("external_primary", 2L, "edit.jpg", "DCIM/Camera/", null, 1500L, 200L, 6000L, "image/jpeg", 25L),
                MediaRow("external_primary", 3L, "old_selected.jpg", "Download/", null, 800L, 10L, 2000L, "image/jpeg", 2L),
            )
            client.failPageQuery = true
            assertTrue(scanner.scan(forceFullReconciliation = true).retryRequired)
            assertEquals("keep.jpg", db.sourceRevisionDao().getByLocalRowId("external_primary:1")!!.filename)
            assertEquals(SourceRevisionDao.STATE_PENDING, db.sourceRevisionDao().getByLocalRowId("external_primary:2")!!.state)
            client.failPageQuery = false
            scanner.scan(forceFullReconciliation = true)

            // Completed row 1 keeps opaque receipt history while scrubbing name/folder; row 3 queued
            val row1After = db.sourceRevisionDao().getByLocalRowId("external_primary:1")!!
            assertEquals(SourceRevisionDao.STATE_COMPLETE, row1After.state)
            assertEquals("", row1After.filename)
            assertNull(row1After.folder)
            assertEquals("r1", row1After.receiptId)
            assertEquals(SourceRevisionDao.STATE_PENDING, db.sourceRevisionDao().getByLocalRowId("external_primary:3")!!.state)
        } finally {
            db.close()
        }
    }
}
