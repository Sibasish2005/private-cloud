package com.privatephotos.media

import android.content.Context
import android.os.Build
import com.privatephotos.engine.BackupEngine
import com.privatephotos.model.PermissionScope
import com.privatephotos.model.PermissionState
import com.privatephotos.permissions.PermissionEvaluator
import com.privatephotos.storage.PrivatePhotosDatabase
import com.privatephotos.storage.SourceRevisionDao
import com.privatephotos.storage.SourceRevisionEntity
import com.privatephotos.storage.VolumeCursorEntity
import com.privatephotos.storage.updateCurrentInstallation
import java.util.UUID

data class ScanResult(
    val discoveredOrUpdated: Int,
    val interrupted: Boolean,
    val blockedByPermission: Boolean,
    val retryRequired: Boolean = false,
)

class MediaStoreScanner(
    private val context: Context,
    private val db: PrivatePhotosDatabase,
    private val mediaClient: MediaStoreClient = AndroidMediaStoreClient(context),
    private val sdkIntProvider: () -> Int = { Build.VERSION.SDK_INT },
    private val pageSize: Int = DEFAULT_PAGE_SIZE,
    private val clockMs: () -> Long = { System.currentTimeMillis() },
) {
    suspend fun scan(
        forceFullReconciliation: Boolean = false,
        shouldContinue: () -> Boolean = { true },
    ): ScanResult = try {
        scanAvailableVolumes(forceFullReconciliation, shouldContinue)
    } catch (_: MediaStoreQueryException) {
        val denied = PermissionEvaluator.evaluate(context, sdkIntProvider()).scope == PermissionScope.DENIED
        ScanResult(0, interrupted = true, blockedByPermission = denied, retryRequired = !denied)
    }

    private suspend fun scanAvailableVolumes(
        forceFullReconciliation: Boolean,
        shouldContinue: () -> Boolean,
    ): ScanResult {
        val install = db.installationDao().get()
            ?: return ScanResult(0, interrupted = false, blockedByPermission = false)
        if (install.activationState != BackupEngine.STATE_ENABLED) {
            return ScanResult(0, interrupted = false, blockedByPermission = false)
        }

        val sdkInt = sdkIntProvider()
        val perm = PermissionEvaluator.evaluate(context, sdkInt)
        val revDao = db.sourceRevisionDao()
        val cursorDao = db.volumeCursorDao()
        val nowMs = clockMs()

        if (perm.scope == PermissionScope.DENIED) {
            revDao.blockActiveItems("permission")
            if (install.lastErrorCode != "permission") {
                db.updateCurrentInstallation(install) { it.copy(lastErrorCode = "permission") }
            }
            return ScanResult(0, interrupted = false, blockedByPermission = true)
        }

        revDao.promoteBlockedByError("permission", nowMs)
        if (sdkInt < 29 || perm.hasMediaLocation) {
            revDao.promoteBlockedByError("original_unavailable", nowMs)
        }
        revDao.promoteTooLargeUpTo(install.maxFileBytes, nowMs)

        val volumes = mediaClient.listActiveVolumes()
        var totalUpdated = 0
        var interrupted = false

        for (volume in volumes) {
            val currentInstall = db.installationDao().get()
            if (currentInstall == null ||
                currentInstall.activationState != BackupEngine.STATE_ENABLED ||
                currentInstall.controlEpoch != install.controlEpoch
            ) {
                interrupted = true
                break
            }
            val snapBefore = mediaClient.readVolumeSnapshot(volume) ?: throw MediaStoreQueryException()
            val existingCursor = cursorDao.getByVolume(volume)
            val useFullScan = shouldRunFullScan(
                sdkInt = sdkInt,
                perm = perm,
                cursor = existingCursor,
                snapshot = snapBefore,
                forceFull = forceFullReconciliation,
                nowMs = nowMs,
            )

            val outcome = if (useFullScan) {
                scanVolumeFull(
                    volume = volume,
                    snapBefore = snapBefore,
                    existingCursor = existingCursor,
                    maxFileBytes = currentInstall.maxFileBytes,
                    hasOriginalAccess = sdkInt < 29 || perm.hasMediaLocation,
                    shouldContinue = shouldContinue,
                    expectedControlEpoch = install.controlEpoch,
                )
            } else {
                scanVolumeIncremental(
                    volume = volume,
                    snapBefore = snapBefore,
                    existingCursor = existingCursor!!,
                    maxFileBytes = currentInstall.maxFileBytes,
                    hasOriginalAccess = sdkInt < 29 || perm.hasMediaLocation,
                    shouldContinue = shouldContinue,
                    expectedControlEpoch = install.controlEpoch,
                )
            }
            totalUpdated += outcome.updatedCount
            if (outcome.interrupted) {
                interrupted = true
                break
            }
        }

        if (!interrupted) {
            val latest = db.installationDao().get()
            if (latest != null && latest.activationState == BackupEngine.STATE_ENABLED) {
                val primaryErr = if (sdkInt >= 29 && !perm.hasMediaLocation) {
                    "original_unavailable"
                } else {
                    revDao.findPrimaryBlockedError()
                }
                db.updateCurrentInstallation(install) {
                    it.copy(
                        lastPeriodicScanAtMs = clockMs(),
                        lastErrorCode = primaryErr,
                    )
                }
            }
        }

        return ScanResult(
            discoveredOrUpdated = totalUpdated,
            interrupted = interrupted,
            blockedByPermission = false,
        )
    }

    private suspend fun isStillActive(expectedControlEpoch: Long): Boolean {
        val current = db.installationDao().get() ?: return false
        if (current.activationState != BackupEngine.STATE_ENABLED || current.controlEpoch != expectedControlEpoch) {
            return false
        }
        return PermissionEvaluator.evaluate(context, sdkIntProvider()).scope != PermissionScope.DENIED
    }

    private fun shouldRunFullScan(
        sdkInt: Int,
        perm: PermissionState,
        cursor: VolumeCursorEntity?,
        snapshot: VolumeVersionSnapshot,
        forceFull: Boolean,
        nowMs: Long,
    ): Boolean {
        if (forceFull || cursor == null || sdkInt < 30 || perm.scope == PermissionScope.SELECTED) {
            return true
        }
        if (cursor.providerVersion != snapshot.providerVersion || cursor.generationUpperBound == null) {
            return true
        }
        val key = cursor.pageKey
        if (key != null && key.startsWith("full:")) {
            return true
        }
        if (key != null && key.startsWith("gen:")) {
            return false
        }
        return (nowMs - cursor.updatedAtMs) >= ROLLING_FULL_RECONCILE_INTERVAL_MS
    }

    private data class VolumeScanOutcome(val updatedCount: Int, val interrupted: Boolean)

    private suspend fun scanVolumeFull(
        volume: String,
        snapBefore: VolumeVersionSnapshot,
        existingCursor: VolumeCursorEntity?,
        maxFileBytes: Long,
        hasOriginalAccess: Boolean,
        shouldContinue: () -> Boolean,
        expectedControlEpoch: Long,
    ): VolumeScanOutcome {
        val revDao = db.sourceRevisionDao()
        val cursorDao = db.volumeCursorDao()

        val resumedKey = existingCursor?.pageKey?.takeIf {
            it.startsWith("full:") && existingCursor.providerVersion == snapBefore.providerVersion
        }
        val (activeScanEpoch, startAfterId) = if (resumedKey != null) {
            parseFullKey(resumedKey)
        } else {
            ((existingCursor?.scanEpoch ?: 0L) + 1L) to 0L
        }

        var cursorId = startAfterId
        val currentGenBound = existingCursor?.generationUpperBound
        var updatedTotal = 0

        while (true) {
            if (!shouldContinue() || !isStillActive(expectedControlEpoch)) {
                return VolumeScanOutcome(updatedTotal, interrupted = true)
            }
            val page = mediaClient.queryFullPage(volume, cursorId, pageSize)
            if (page.isEmpty()) {
                break
            }
            val nextId = page.last().mediaId
            val positiveRows = page.filter { it.sizeBytes > 0L }
            val mapped = if (positiveRows.isEmpty()) {
                emptyList()
            } else {
                mapRowsToRevisions(
                    volume = volume,
                    providerVersion = snapBefore.providerVersion,
                    rows = positiveRows,
                    activeScanEpoch = activeScanEpoch,
                    maxFileBytes = maxFileBytes,
                    hasOriginalAccess = hasOriginalAccess,
                )
            }
            val pageCursor = VolumeCursorEntity(
                volumeName = volume,
                providerVersion = snapBefore.providerVersion,
                generationUpperBound = currentGenBound,
                scanEpoch = activeScanEpoch,
                pageKey = "full:$activeScanEpoch:$nextId",
                updatedAtMs = clockMs(),
            )
            revDao.commitScanPage(cursorDao, pageCursor, mapped)
            updatedTotal += mapped.size
            cursorId = nextId
        }

        val snapAfter = mediaClient.readVolumeSnapshot(volume) ?: throw MediaStoreQueryException()
        if (snapAfter.providerVersion != snapBefore.providerVersion) {
            // Provider epoch changed mid-scan; invalidate cursor so next scan reconciles from scratch.
            cursorDao.deleteByVolume(volume)
            return VolumeScanOutcome(updatedTotal, interrupted = true)
        }
        if (!shouldContinue() || !isStillActive(expectedControlEpoch)) {
            return VolumeScanOutcome(updatedTotal, interrupted = true)
        }

        // Full volume scan finished cleanly: purge vanished incomplete items and scrub names on vanished completed rows.
        revDao.purgeMissingIncompleteFromVolume(volume, activeScanEpoch)
        revDao.scrubNamesForMissingCompleted(volume, activeScanEpoch)

        cursorDao.upsert(
            VolumeCursorEntity(
                volumeName = volume,
                providerVersion = snapAfter.providerVersion,
                generationUpperBound = snapBefore.currentGeneration,
                scanEpoch = activeScanEpoch,
                pageKey = null,
                updatedAtMs = clockMs(),
            ),
        )
        return VolumeScanOutcome(updatedTotal, interrupted = false)
    }

    private suspend fun scanVolumeIncremental(
        volume: String,
        snapBefore: VolumeVersionSnapshot,
        existingCursor: VolumeCursorEntity,
        maxFileBytes: Long,
        hasOriginalAccess: Boolean,
        shouldContinue: () -> Boolean,
        expectedControlEpoch: Long,
    ): VolumeScanOutcome {
        val revDao = db.sourceRevisionDao()
        val cursorDao = db.volumeCursorDao()

        val resumedGen = existingCursor.pageKey?.takeIf {
            it.startsWith("gen:") && existingCursor.providerVersion == snapBefore.providerVersion
        }
        val (baseGen, startAfterGen, startAfterId, targetGen) = if (resumedGen != null) {
            parseGenKey(resumedGen, existingCursor.generationUpperBound ?: 0L)
        } else {
            val prevG = existingCursor.generationUpperBound ?: 0L
            val targetG = snapBefore.currentGeneration ?: prevG
            GenKeyParts(prevG, prevG, Long.MAX_VALUE, targetG)
        }

        if (targetGen <= baseGen && resumedGen == null) {
            return VolumeScanOutcome(0, interrupted = false)
        }

        var cursorGen = startAfterGen
        var cursorId = startAfterId
        var updatedTotal = 0

        while (true) {
            if (!shouldContinue() || !isStillActive(expectedControlEpoch)) {
                return VolumeScanOutcome(updatedTotal, interrupted = true)
            }
            val page = mediaClient.queryIncrementalPage(
                volumeName = volume,
                afterGeneration = cursorGen,
                upToGeneration = targetGen,
                afterMediaId = cursorId,
                limit = pageSize,
            )
            if (page.isEmpty()) {
                break
            }
            val lastRow = page.last()
            val nextGen = lastRow.generationModified ?: cursorGen
            val nextId = lastRow.mediaId

            val positiveRows = page.filter { it.sizeBytes > 0L }
            val mapped = if (positiveRows.isEmpty()) {
                emptyList()
            } else {
                mapRowsToRevisions(
                    volume = volume,
                    providerVersion = snapBefore.providerVersion,
                    rows = positiveRows,
                    activeScanEpoch = existingCursor.scanEpoch,
                    maxFileBytes = maxFileBytes,
                    hasOriginalAccess = hasOriginalAccess,
                )
            }
            val pageCursor = VolumeCursorEntity(
                volumeName = volume,
                providerVersion = snapBefore.providerVersion,
                generationUpperBound = baseGen,
                scanEpoch = existingCursor.scanEpoch,
                pageKey = "gen:$baseGen:$nextGen:$nextId:$targetGen",
                updatedAtMs = clockMs(),
            )
            revDao.commitScanPage(cursorDao, pageCursor, mapped)
            updatedTotal += mapped.size
            cursorGen = nextGen
            cursorId = nextId
        }

        val snapAfter = mediaClient.readVolumeSnapshot(volume) ?: throw MediaStoreQueryException()
        if (snapAfter.providerVersion != snapBefore.providerVersion) {
            cursorDao.deleteByVolume(volume)
            return VolumeScanOutcome(updatedTotal, interrupted = true)
        }
        if (!shouldContinue() || !isStillActive(expectedControlEpoch)) {
            return VolumeScanOutcome(updatedTotal, interrupted = true)
        }

        cursorDao.upsert(
            VolumeCursorEntity(
                volumeName = volume,
                providerVersion = snapAfter.providerVersion,
                generationUpperBound = targetGen,
                scanEpoch = existingCursor.scanEpoch,
                pageKey = null,
                updatedAtMs = clockMs(),
            ),
        )
        return VolumeScanOutcome(updatedTotal, interrupted = false)
    }

    private suspend fun mapRowsToRevisions(
        volume: String,
        providerVersion: String,
        rows: List<MediaRow>,
        activeScanEpoch: Long,
        maxFileBytes: Long,
        hasOriginalAccess: Boolean,
    ): List<SourceRevisionEntity> {
        val revDao = db.sourceRevisionDao()
        val existingByMediaId = revDao.findByMediaIds(volume, rows.map { it.mediaId }).associateBy { it.mediaId }

        return rows.map { row ->
            val localRowId = "$volume:${row.mediaId}"
            val existing = existingByMediaId[row.mediaId]
            val canonicalMime = SourceSanitizer.normalizeMimeType(row.mimeType)
            val folder = SourceSanitizer.normalizeRelativeFolder(row.relativePath, row.bucketDisplayName)
            val capturedMs = row.dateTakenMs?.takeIf { it > 0L }
            val genStr = row.generationModified?.toString()

            if (canonicalMime == null) {
                val safeRawName = row.displayName?.take(255) ?: "unknown_${row.mediaId}"
                return@map existing?.copy(
                    mediaStoreEpoch = providerVersion,
                    observedVersion = genStr,
                    observedSizeBytes = row.sizeBytes,
                    observedModTimeSec = row.dateModifiedSec,
                    filename = safeRawName,
                    folder = folder,
                    capturedMs = capturedMs,
                    state = SourceRevisionDao.STATE_REJECTED,
                    errorCode = "unsupported_format",
                    mimeType = row.mimeType ?: "application/octet-stream",
                    lastSeenScanEpoch = activeScanEpoch,
                ) ?: SourceRevisionEntity(
                    localRowId = localRowId,
                    volumeName = volume,
                    mediaStoreEpoch = providerVersion,
                    mediaId = row.mediaId,
                    observedVersion = genStr,
                    observedSizeBytes = row.sizeBytes,
                    observedModTimeSec = row.dateModifiedSec,
                    revisionUuid = UUID.randomUUID().toString(),
                    filename = safeRawName,
                    folder = folder,
                    capturedMs = capturedMs,
                    expectedSha256 = null,
                    state = SourceRevisionDao.STATE_REJECTED,
                    attempt = 0,
                    nextRetryMs = 0L,
                    leaseExpiryMs = null,
                    receiptId = null,
                    errorCode = "unsupported_format",
                    mimeType = row.mimeType ?: "application/octet-stream",
                    lastSeenScanEpoch = activeScanEpoch,
                )
            }

            val filename = SourceSanitizer.sanitizeFilename(row.displayName, row.mediaId, canonicalMime)
            if (filename == null) {
                return@map (existing ?: SourceRevisionEntity(
                    localRowId = localRowId,
                    volumeName = volume,
                    mediaStoreEpoch = providerVersion,
                    mediaId = row.mediaId,
                    observedVersion = genStr,
                    observedSizeBytes = row.sizeBytes,
                    observedModTimeSec = row.dateModifiedSec,
                    revisionUuid = UUID.randomUUID().toString(),
                    filename = "invalid_${row.mediaId}",
                    folder = folder,
                    capturedMs = capturedMs,
                    expectedSha256 = null,
                    state = SourceRevisionDao.STATE_REJECTED,
                    attempt = 0,
                    nextRetryMs = 0L,
                    leaseExpiryMs = null,
                    receiptId = null,
                    errorCode = "unsupported_format",
                    mimeType = canonicalMime,
                    lastSeenScanEpoch = activeScanEpoch,
                )).copy(
                    state = SourceRevisionDao.STATE_REJECTED,
                    errorCode = "unsupported_format",
                    lastSeenScanEpoch = activeScanEpoch,
                )
            }

            val isOversized = row.sizeBytes > maxFileBytes
            val immutableChanged = existing != null && (
                existing.observedSizeBytes != row.sizeBytes ||
                    existing.observedModTimeSec != row.dateModifiedSec ||
                    existing.mimeType != canonicalMime ||
                    existing.filename != filename ||
                    existing.folder != folder ||
                    existing.capturedMs != capturedMs
                )

            if (existing != null && !immutableChanged) {
                // Keep confirmed completed state (or active waiting/capacity_hold/uncertain) intact across unchanged scans
                val updatedState = when {
                    existing.state == SourceRevisionDao.STATE_COMPLETE -> SourceRevisionDao.STATE_COMPLETE
                    isOversized -> SourceRevisionDao.STATE_REJECTED
                    !hasOriginalAccess -> SourceRevisionDao.STATE_BLOCKED
                    existing.state == SourceRevisionDao.STATE_BLOCKED -> SourceRevisionDao.STATE_PENDING
                    existing.state == SourceRevisionDao.STATE_REJECTED && existing.errorCode == "too_large" ->
                        SourceRevisionDao.STATE_PENDING
                    else -> existing.state
                }
                val updatedErr = when (updatedState) {
                    SourceRevisionDao.STATE_REJECTED -> if (isOversized) "too_large" else existing.errorCode
                    SourceRevisionDao.STATE_BLOCKED -> "original_unavailable"
                    SourceRevisionDao.STATE_PENDING -> null
                    else -> existing.errorCode
                }
                return@map existing.copy(
                    mediaStoreEpoch = providerVersion,
                    observedVersion = genStr,
                    state = updatedState,
                    errorCode = updatedErr,
                    lastSeenScanEpoch = activeScanEpoch,
                )
            }

            val initialState = when {
                isOversized -> SourceRevisionDao.STATE_REJECTED
                !hasOriginalAccess -> SourceRevisionDao.STATE_BLOCKED
                else -> SourceRevisionDao.STATE_PENDING
            }
            val initialErr = when (initialState) {
                SourceRevisionDao.STATE_REJECTED -> "too_large"
                SourceRevisionDao.STATE_BLOCKED -> "original_unavailable"
                else -> null
            }

            SourceRevisionEntity(
                localRowId = localRowId,
                volumeName = volume,
                mediaStoreEpoch = providerVersion,
                mediaId = row.mediaId,
                observedVersion = genStr,
                observedSizeBytes = row.sizeBytes,
                observedModTimeSec = row.dateModifiedSec,
                revisionUuid = UUID.randomUUID().toString(),
                filename = filename,
                folder = folder,
                capturedMs = capturedMs,
                expectedSha256 = null,
                state = initialState,
                attempt = 0,
                nextRetryMs = 0L,
                leaseExpiryMs = null,
                receiptId = null,
                errorCode = initialErr,
                mimeType = canonicalMime,
                lastSeenScanEpoch = activeScanEpoch,
            )
        }
    }

    private fun parseFullKey(key: String): Pair<Long, Long> {
        val parts = key.split(':')
        val epoch = parts.getOrNull(1)?.toLongOrNull() ?: 1L
        val afterId = parts.getOrNull(2)?.toLongOrNull() ?: 0L
        return epoch to afterId
    }

    private data class GenKeyParts(
        val baseGen: Long,
        val afterGen: Long,
        val afterId: Long,
        val targetGen: Long,
    )

    private fun parseGenKey(key: String, defaultGen: Long): GenKeyParts {
        val parts = key.split(':')
        return GenKeyParts(
            baseGen = parts.getOrNull(1)?.toLongOrNull() ?: defaultGen,
            afterGen = parts.getOrNull(2)?.toLongOrNull() ?: defaultGen,
            afterId = parts.getOrNull(3)?.toLongOrNull() ?: 0L,
            targetGen = parts.getOrNull(4)?.toLongOrNull() ?: defaultGen,
        )
    }

    companion object {
        const val DEFAULT_PAGE_SIZE = 200
        const val ROLLING_FULL_RECONCILE_INTERVAL_MS = 7L * 24L * 60L * 60L * 1000L
    }
}
