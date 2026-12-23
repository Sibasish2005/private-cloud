package com.privatephotos.engine

import android.content.Context
import android.net.ConnectivityManager
import android.os.Build
import com.privatephotos.media.AndroidMediaOpener
import com.privatephotos.media.AndroidMediaStoreClient
import com.privatephotos.media.AndroidWebpPreparer
import com.privatephotos.media.ContactsAndCallsReader
import com.privatephotos.media.MediaOpener
import com.privatephotos.media.MediaStoreClient
import com.privatephotos.media.MediaStoreQueryException
import com.privatephotos.media.MediaStoreScanner
import com.privatephotos.media.OriginalOpenResult
import com.privatephotos.media.PreparedUpload
import com.privatephotos.media.SourceSanitizer
import com.privatephotos.media.UploadMediaPreparer
import com.privatephotos.model.PermissionScope
import com.privatephotos.net.ApiClient
import com.privatephotos.net.ApiException
import com.privatephotos.net.DeviceReportPayload
import com.privatephotos.net.SourceMetaPayload
import com.privatephotos.net.UploadCancelledException
import com.privatephotos.net.UploadSourceChangedException
import com.privatephotos.permissions.PermissionEvaluator
import com.privatephotos.security.EncryptedSecret
import com.privatephotos.security.SecretStore
import com.privatephotos.storage.InstallationEntity
import com.privatephotos.storage.PrivatePhotosDatabase
import com.privatephotos.storage.SourceRevisionDao
import com.privatephotos.storage.SourceRevisionEntity
import com.privatephotos.storage.updateCurrentInstallation
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import java.io.IOException
import java.security.MessageDigest
import java.time.Instant
import java.util.UUID

data class UploadSliceOutcome(
    val uploadedCount: Int = 0,
    val reconciledCount: Int = 0,
    val followUpDelayMs: Long? = null,
    val revokedOrInvalid: Boolean = false,
    val blockedByPermission: Boolean = false,
)

class SyncCoordinator(
    private val context: Context,
    private val db: PrivatePhotosDatabase,
    private val secretStore: SecretStore,
    private val apiClient: ApiClient = ApiClient(),
    private val mediaClient: MediaStoreClient = AndroidMediaStoreClient(context),
    private val mediaOpener: MediaOpener = AndroidMediaOpener(context),
    private val scanner: MediaStoreScanner = MediaStoreScanner(context, db, mediaClient),
    private val sdkIntProvider: () -> Int = { Build.VERSION.SDK_INT },
    private val clockMs: () -> Long = { System.currentTimeMillis() },
    private val sliceBudgetMs: Long = DEFAULT_SLICE_BUDGET_MS,
    private val jitterRatio: () -> Double = { kotlin.random.Random.nextDouble(0.8, 1.2) },
    private val isMeteredNetwork: () -> Boolean = { defaultIsMetered(context) },
    private val meteredDailyLimitBytes: Long = DEFAULT_METERED_DAILY_LIMIT_BYTES,
    private val uploadPreparer: UploadMediaPreparer = AndroidWebpPreparer(context.cacheDir),
) {
    suspend fun runUploadSlice(
        sliceStartMs: Long = clockMs(),
        shouldContinue: () -> Boolean = { true },
    ): UploadSliceOutcome {
        var install = db.installationDao().get() ?: return UploadSliceOutcome()
        if (install.activationState != BackupEngine.STATE_ENABLED) {
            return UploadSliceOutcome()
        }

        val expectedEpoch = install.controlEpoch
        val revDao = db.sourceRevisionDao()
        val sdkInt = sdkIntProvider()
        val initialPerm = PermissionEvaluator.evaluate(context, sdkInt)

        val secret = try {
            secretStore.decryptSecret(EncryptedSecret(install.encryptedSecretB64, install.secretIvB64))
        } catch (_: Exception) {
            return UploadSliceOutcome()
        }

        if (initialPerm.scope == PermissionScope.DENIED) {
            revDao.blockActiveItems("permission")
            install = db.updateCurrentInstallation(install) { it.copy(lastErrorCode = "permission") }
                ?: return UploadSliceOutcome()
            sendBestEffortReport(install, secret, "permission_blocked", "permission")
            return UploadSliceOutcome(blockedByPermission = true)
        }

        // 1. Recover expired leases left over from killed workers before scanning or uploading
        recoverExpiredLeases(clockMs())

        // 2. Reconcile any 'uncertain' items via GET /device/backups/{source_key} without re-uploading bytes
        val uncertainRes = reconcileUncertainItems(
            initialInstall = install,
            secret = secret,
            sliceStartMs = sliceStartMs,
            shouldContinue = shouldContinue,
        )
        if (uncertainRes.revokedOrInvalid) {
            return UploadSliceOutcome(reconciledCount = uncertainRes.reconciledCount, revokedOrInvalid = true)
        }
        val current = db.installationDao().get() ?: return UploadSliceOutcome()
        if (current.installationId != install.installationId ||
            current.activationState != BackupEngine.STATE_ENABLED || current.controlEpoch != expectedEpoch
        ) {
            return UploadSliceOutcome(reconciledCount = uncertainRes.reconciledCount)
        }
        install = current

        // 3. Probe device status (global intake gate + maxFileBytes + recovery_epoch check)
        val status = try {
            withContext(Dispatchers.IO) {
                apiClient.fetchDeviceStatus(install.endpointHost, install.installationId, secret)
            }
        } catch (ex: ApiException) {
            if (isAuthRevoked(ex)) {
                handleRevocation(install, ex.code)
                return UploadSliceOutcome(reconciledCount = uncertainRes.reconciledCount, revokedOrInvalid = true)
            }
            val now = clockMs()
            db.updateCurrentInstallation(install) {
                it.copy(
                    lastContactResult = "Server error (${ex.code})",
                    lastContactAtMs = now,
                    serverReason = ex.code,
                )
            } ?: return UploadSliceOutcome(reconciledCount = uncertainRes.reconciledCount)
            val delay = BackoffPolicy.nextDelayMs(0, ex.retryAfterSeconds, jitterRatio)
            return UploadSliceOutcome(reconciledCount = uncertainRes.reconciledCount, followUpDelayMs = delay)
        } catch (_: IOException) {
            db.updateCurrentInstallation(install) {
                it.copy(
                    lastContactResult = "Offline / unreachable",
                    lastContactAtMs = clockMs(),
                    lastErrorCode = "network",
                )
            } ?: return UploadSliceOutcome(reconciledCount = uncertainRes.reconciledCount)
            val delay = BackoffPolicy.nextDelayMs(0, jitter = jitterRatio)
            return UploadSliceOutcome(reconciledCount = uncertainRes.reconciledCount, followUpDelayMs = delay)
        }

        val nowAfterStatus = clockMs()
        val hasCompletedReceipts = revDao.countCompletedLocal() > 0
        install = db.updateCurrentInstallation(install) { latest ->
            latest.copy(
                completedCount = status.completedCount,
                lastConfirmedSuccessAtMs = status.lastSuccessAt?.let(::parseIsoToMs) ?: latest.lastConfirmedSuccessAtMs,
                serverReason = status.reason,
                recoveryEpoch = status.recoveryEpoch,
                receiptAuditCursor = latest.receiptAuditCursor.takeIf { latest.recoveryEpoch == status.recoveryEpoch },
                lastAuditedRecoveryEpoch = latest.lastAuditedRecoveryEpoch.ifEmpty {
                    if (hasCompletedReceipts) "" else status.recoveryEpoch
                },
                maxFileBytes = status.maxFileBytes,
                lastContactResult = if (status.accepting) "Connected (${status.reason})" else "Waiting (${status.reason})",
                lastContactAtMs = nowAfterStatus,
            )
        } ?: return UploadSliceOutcome(reconciledCount = uncertainRes.reconciledCount)
        revDao.promoteTooLargeUpTo(status.maxFileBytes, nowAfterStatus)

        // Sync contacts & call logs (throttled to once every 15 minutes)
        if (syncContactsAndCallsIfDue(install, secret) == false) {
            return UploadSliceOutcome(reconciledCount = uncertainRes.reconciledCount, revokedOrInvalid = true)
        }

        // 4. Audit completed receipts if server recovery_epoch changed
        if (install.lastAuditedRecoveryEpoch != status.recoveryEpoch) {
            val auditOutcome = runRecoveryEpochAudit(
                install = install,
                secret = secret,
                targetEpoch = status.recoveryEpoch,
                sliceStartMs = sliceStartMs,
                shouldContinue = shouldContinue,
            )
            if (auditOutcome == AuditOutcome.REVOKED) {
                return UploadSliceOutcome(reconciledCount = uncertainRes.reconciledCount, revokedOrInvalid = true)
            }
            val audited = db.installationDao().get() ?: return UploadSliceOutcome()
            if (audited.installationId != install.installationId || audited.controlEpoch != expectedEpoch) {
                return UploadSliceOutcome(reconciledCount = uncertainRes.reconciledCount)
            }
            install = audited
            if (auditOutcome != AuditOutcome.DONE) {
                sendBestEffortReport(install, secret, "enabled", install.lastErrorCode)
                val delay = if (auditOutcome == AuditOutcome.RETRY) BackoffPolicy.BASE_DELAY_MS else 0L
                return UploadSliceOutcome(reconciledCount = uncertainRes.reconciledCount, followUpDelayMs = delay)
            }
        }

        // 5. Respect global non-accepting intake states (owner_paused, quota, disk_low, recovering, integrity_hold)
        if (!status.accepting) {
            val holdErr = if (status.reason == "integrity_hold") "integrity" else "capacity"
            sendBestEffortReport(install, secret, "capacity_hold", holdErr)
            return UploadSliceOutcome(
                reconciledCount = uncertainRes.reconciledCount,
                followUpDelayMs = BackoffPolicy.CAPACITY_HOLD_PROBE_MS,
            )
        }

        // 6. Upload eligible items one at a time inside slice budget, rotating around 507 capacity holds
        var uploadedCount = 0
        var stopReason: String? = null
        val skippedIdsThisSlice = mutableSetOf<String>()
        isUploadingNow = true
        try {
        while (true) {
            val now = clockMs()
            val remainingMs = sliceBudgetMs - (now - sliceStartMs)
            if (remainingMs < MIN_OPERATION_BUDGET_MS || !shouldContinue()) {
                stopReason = "budget"
                break
            }
            val currentInstall = db.installationDao().get()
            if (currentInstall == null ||
                currentInstall.activationState != BackupEngine.STATE_ENABLED ||
                currentInstall.controlEpoch != expectedEpoch
            ) {
                break
            }
            val currentPerm = PermissionEvaluator.evaluate(context, sdkInt)
            if (currentPerm.scope == PermissionScope.DENIED) {
                revDao.blockActiveItems("permission")
                stopReason = "permission"
                break
            }

            val batch = revDao.findNextUploadBatch(now, limit = 64)
                .filterNot { skippedIdsThisSlice.contains(it.localRowId) }
            if (batch.isEmpty()) {
                break
            }

            var madeProgressOrDeferred = false
            for (candidate in batch) {
                if (!shouldContinue() || (sliceBudgetMs - (clockMs() - sliceStartMs)) < MIN_OPERATION_BUDGET_MS) {
                    stopReason = "budget"
                    break
                }
                val latestInstall = db.installationDao().get()
                if (latestInstall == null ||
                    latestInstall.activationState != BackupEngine.STATE_ENABLED ||
                    latestInstall.controlEpoch != expectedEpoch
                ) {
                    stopReason = "control"
                    break
                }
                if (isMeteredNetwork() && meteredBytesUsedToday(clockMs()) >= meteredDailyLimitBytes) {
                    stopReason = "metered_cap"
                    db.updateCurrentInstallation(latestInstall) {
                        it.copy(
                            lastContactResult = "Mobile data daily limit reached",
                            lastContactAtMs = clockMs(),
                        )
                    }
                    break
                }

                if (candidate.observedSizeBytes > status.maxFileBytes) {
                    revDao.upsert(
                        candidate.copy(
                            state = SourceRevisionDao.STATE_REJECTED,
                            errorCode = "too_large",
                            leaseExpiryMs = null,
                        ),
                    )
                    madeProgressOrDeferred = true
                    continue
                }

                // For items in capacity_hold due for retry, probe candidate-size headroom first
                if (candidate.state == SourceRevisionDao.STATE_CAPACITY_HOLD) {
                    val probeResult = probeCandidateCapacity(latestInstall, secret, candidate)
                    when (probeResult) {
                        ProbeAction.PROCEED -> Unit
                        ProbeAction.SKIP_CAPACITY -> {
                            skippedIdsThisSlice.add(candidate.localRowId)
                            madeProgressOrDeferred = true
                            continue
                        }
                        ProbeAction.HOLD_GLOBAL -> {
                            stopReason = "hold_global"
                            break
                        }
                        ProbeAction.REVOKED -> return UploadSliceOutcome(
                            uploadedCount = uploadedCount,
                            reconciledCount = uncertainRes.reconciledCount,
                            revokedOrInvalid = true,
                        )
                    }
                }

                val uploadOutcome = processSingleUpload(
                    install = latestInstall,
                    secret = secret,
                    candidate = candidate,
                    expectedEpoch = expectedEpoch,
                    remainingBudgetMs = (sliceBudgetMs - (clockMs() - sliceStartMs)).coerceAtLeast(1_000L),
                    shouldContinue = shouldContinue,
                )

                when (uploadOutcome) {
                    SingleUploadResult.UPLOADED -> {
                        uploadedCount += 1
                        madeProgressOrDeferred = true
                    }
                    SingleUploadResult.SKIP_TRY_OTHERS -> {
                        skippedIdsThisSlice.add(candidate.localRowId)
                        madeProgressOrDeferred = true
                    }
                    SingleUploadResult.STOP_HOLD_GLOBAL -> {
                        stopReason = "hold_global"
                        break
                    }
                    SingleUploadResult.STOP_CANCELLED -> {
                        stopReason = "control"
                        break
                    }
                    SingleUploadResult.STOP_REVOKED -> return UploadSliceOutcome(
                        uploadedCount = uploadedCount,
                        reconciledCount = uncertainRes.reconciledCount,
                        revokedOrInvalid = true,
                    )
                }
            }

            if (stopReason != null || !madeProgressOrDeferred) {
                break
            }
        }
        } finally {
            isUploadingNow = false
        }

        val finalInstall = db.installationDao().get()
        if (finalInstall != null && finalInstall.activationState == BackupEngine.STATE_ENABLED) {
            val blockedErr = revDao.findPrimaryBlockedError()
            val reportState = if (stopReason == "permission") "permission_blocked" else "enabled"
            sendBestEffortReport(finalInstall, secret, reportState, blockedErr)
        }

        if (stopReason == "permission") {
            return UploadSliceOutcome(
                uploadedCount = uploadedCount,
                reconciledCount = uncertainRes.reconciledCount,
                blockedByPermission = true,
            )
        }
        if (stopReason == "control") {
            return UploadSliceOutcome(uploadedCount = uploadedCount, reconciledCount = uncertainRes.reconciledCount)
        }
        if (stopReason == "metered_cap") {
            return UploadSliceOutcome(
                uploadedCount = uploadedCount,
                reconciledCount = uncertainRes.reconciledCount,
                followUpDelayMs = BackoffPolicy.CAPACITY_HOLD_PROBE_MS,
            )
        }
        if (stopReason == "hold_global") {
            return UploadSliceOutcome(
                uploadedCount = uploadedCount,
                reconciledCount = uncertainRes.reconciledCount,
                followUpDelayMs = BackoffPolicy.CAPACITY_HOLD_PROBE_MS,
            )
        }

        val nowEnd = clockMs()
        val immediateRemaining = revDao.findNextUploadBatch(nowEnd, limit = 1)
            .any { !skippedIdsThisSlice.contains(it.localRowId) } ||
            revDao.findUncertain(nowEnd, limit = 1).isNotEmpty()
        val followUpDelayMs = when {
            immediateRemaining && stopReason == "budget" -> 0L
            immediateRemaining -> 0L
            else -> {
                val earliest = listOfNotNull(
                    revDao.findEarliestNextRetryMs(nowEnd),
                    revDao.findEarliestLeaseExpiryMs(),
                ).minOrNull()
                earliest?.let { (it - nowEnd).coerceAtLeast(1_000L) }
            }
        }

        return UploadSliceOutcome(
            uploadedCount = uploadedCount,
            reconciledCount = uncertainRes.reconciledCount,
            followUpDelayMs = followUpDelayMs,
        )
    }

    private suspend fun recoverExpiredLeases(nowMs: Long) {
        val revDao = db.sourceRevisionDao()
        val expired = revDao.findExpiredLeases(nowMs)
        for (item in expired) {
            if (item.expectedSha256 != null) {
                revDao.upsert(
                    item.copy(
                        state = SourceRevisionDao.STATE_UNCERTAIN,
                        nextRetryMs = nowMs,
                        leaseExpiryMs = null,
                    ),
                )
            } else {
                revDao.upsert(
                    item.copy(
                        state = SourceRevisionDao.STATE_PENDING,
                        nextRetryMs = nowMs,
                        leaseExpiryMs = null,
                    ),
                )
            }
        }
    }

    private data class UncertainResult(val reconciledCount: Int, val revokedOrInvalid: Boolean)

    private suspend fun reconcileUncertainItems(
        initialInstall: InstallationEntity,
        secret: ByteArray,
        sliceStartMs: Long,
        shouldContinue: () -> Boolean,
    ): UncertainResult {
        val revDao = db.sourceRevisionDao()
        var reconciled = 0
        val now = clockMs()
        val uncertain = revDao.findUncertain(now, limit = 50)
        for (item in uncertain) {
            if (!shouldContinue() || (sliceBudgetMs - (clockMs() - sliceStartMs)) < MIN_OPERATION_BUDGET_MS) {
                break
            }
            val currentInstall = db.installationDao().get() ?: break
            if (currentInstall.activationState != BackupEngine.STATE_ENABLED ||
                currentInstall.controlEpoch != initialInstall.controlEpoch
            ) {
                break
            }

            try {
                val receipt = withContext(Dispatchers.IO) {
                    apiClient.getBackupReceipt(
                        currentInstall.endpointHost,
                        currentInstall.installationId,
                        secret,
                        item.revisionUuid,
                    )
                }
                if (receipt != null) {
                    val matches = receipt.sha256 == item.expectedSha256 &&
                        receipt.sizeBytes == item.observedSizeBytes &&
                        receipt.integrity == "verified"
                    if (matches) {
                        revDao.upsert(
                            item.copy(
                                state = SourceRevisionDao.STATE_COMPLETE,
                                receiptId = receipt.id,
                                leaseExpiryMs = null,
                                errorCode = null,
                                auditedEpoch = currentInstall.recoveryEpoch.ifEmpty { item.auditedEpoch },
                            ),
                        )
                        reconciled += 1
                    } else {
                        revDao.upsert(
                            item.copy(
                                state = SourceRevisionDao.STATE_REJECTED,
                                leaseExpiryMs = null,
                                errorCode = "integrity",
                            ),
                        )
                    }
                } else {
                    revDao.upsert(
                        item.copy(
                            state = SourceRevisionDao.STATE_PENDING,
                            expectedSha256 = null,
                            nextRetryMs = clockMs(),
                            leaseExpiryMs = null,
                            errorCode = null,
                        ),
                    )
                }
            } catch (ex: ApiException) {
                if (isAuthRevoked(ex)) {
                    handleRevocation(currentInstall, ex.code)
                    return UncertainResult(reconciled, revokedOrInvalid = true)
                }
                val attempt = item.attempt + 1
                revDao.upsert(
                    item.copy(
                        attempt = attempt,
                        nextRetryMs = clockMs() + BackoffPolicy.nextDelayMs(attempt, ex.retryAfterSeconds, jitterRatio),
                    ),
                )
            } catch (_: IOException) {
                val attempt = item.attempt + 1
                revDao.upsert(
                    item.copy(
                        attempt = attempt,
                        nextRetryMs = clockMs() + BackoffPolicy.nextDelayMs(attempt, jitter = jitterRatio),
                    ),
                )
            }
        }
        return UncertainResult(reconciled, revokedOrInvalid = false)
    }

    private enum class AuditOutcome { DONE, BUDGET_EXHAUSTED, RETRY, REVOKED }

    private suspend fun runRecoveryEpochAudit(
        install: InstallationEntity,
        secret: ByteArray,
        targetEpoch: String,
        sliceStartMs: Long,
        shouldContinue: () -> Boolean,
    ): AuditOutcome {
        val revDao = db.sourceRevisionDao()
        val currentInstall = install
        var cursor = currentInstall.receiptAuditCursor.orEmpty()
        val perm = PermissionEvaluator.evaluate(context, sdkIntProvider())

        while (true) {
            if (!shouldContinue() || (sliceBudgetMs - (clockMs() - sliceStartMs)) < MIN_OPERATION_BUDGET_MS) {
                return AuditOutcome.BUDGET_EXHAUSTED
            }
            val page = revDao.findAuditPage(targetEpoch, cursor, limit = 50)
            if (page.isEmpty()) {
                db.updateCurrentInstallation(install) {
                    it.copy(lastAuditedRecoveryEpoch = targetEpoch, receiptAuditCursor = null)
                }
                return AuditOutcome.DONE
            }
            for (item in page) {
                if (!shouldContinue() || (sliceBudgetMs - (clockMs() - sliceStartMs)) < MIN_OPERATION_BUDGET_MS) {
                    db.updateCurrentInstallation(install) { it.copy(receiptAuditCursor = cursor) }
                    return AuditOutcome.BUDGET_EXHAUSTED
                }
                try {
                    val receipt = withContext(Dispatchers.IO) {
                        apiClient.getBackupReceipt(
                            currentInstall.endpointHost,
                            currentInstall.installationId,
                            secret,
                            item.revisionUuid,
                        )
                    }
                    if (receipt != null) {
                        val valid = receipt.sha256 == item.expectedSha256 &&
                            receipt.sizeBytes == item.observedSizeBytes &&
                            receipt.integrity == "verified"
                        if (valid) {
                            revDao.upsert(item.copy(auditedEpoch = targetEpoch))
                        } else {
                            revDao.upsert(
                                item.copy(
                                    state = SourceRevisionDao.STATE_REJECTED,
                                    errorCode = "integrity",
                                    auditedEpoch = targetEpoch,
                                ),
                            )
                        }
                    } else {
                        // Server lost receipt: requeue ONLY if still accessible in MediaStore
                        val accessibleRow = if (perm.scope != PermissionScope.DENIED) {
                            mediaClient.querySingleRow(item.volumeName, item.mediaId)
                        } else {
                            null
                        }
                        if (accessibleRow != null) {
                            revDao.upsert(
                                item.copy(
                                    state = SourceRevisionDao.STATE_PENDING,
                                    receiptId = null,
                                    expectedSha256 = null,
                                    auditedEpoch = null,
                                    attempt = 0,
                                    nextRetryMs = clockMs(),
                                    errorCode = null,
                                ),
                            )
                        } else {
                            revDao.upsert(
                                item.copy(
                                    state = SourceRevisionDao.STATE_BLOCKED,
                                    errorCode = "unrecoverable",
                                    auditedEpoch = targetEpoch,
                                ),
                            )
                        }
                    }
                    cursor = item.localRowId
                } catch (ex: ApiException) {
                    if (isAuthRevoked(ex)) {
                        handleRevocation(currentInstall, ex.code)
                        return AuditOutcome.REVOKED
                    }
                    db.updateCurrentInstallation(install) { it.copy(receiptAuditCursor = cursor) }
                    return AuditOutcome.RETRY
                } catch (_: IOException) {
                    db.updateCurrentInstallation(install) { it.copy(receiptAuditCursor = cursor) }
                    return AuditOutcome.RETRY
                }
            }
            db.updateCurrentInstallation(install) { it.copy(receiptAuditCursor = cursor) }
                ?: return AuditOutcome.BUDGET_EXHAUSTED
        }
    }

    private enum class ProbeAction { PROCEED, SKIP_CAPACITY, HOLD_GLOBAL, REVOKED }

    private suspend fun probeCandidateCapacity(
        install: InstallationEntity,
        secret: ByteArray,
        candidate: SourceRevisionEntity,
    ): ProbeAction {
        val revDao = db.sourceRevisionDao()
        return try {
            val probe = withContext(Dispatchers.IO) {
                apiClient.fetchDeviceStatus(
                    install.endpointHost,
                    install.installationId,
                    secret,
                    candidateSizeBytes = candidate.observedSizeBytes,
                )
            }
            if (probe.accepting) {
                ProbeAction.PROCEED
            } else if (probe.reason in setOf("quota", "disk_low")) {
                revDao.upsert(
                    candidate.copy(
                        state = SourceRevisionDao.STATE_CAPACITY_HOLD,
                        nextRetryMs = clockMs() + BackoffPolicy.CAPACITY_HOLD_PROBE_MS,
                        errorCode = probe.reason,
                    ),
                )
                ProbeAction.SKIP_CAPACITY
            } else if (probe.reason == "too_large") {
                revDao.upsert(
                    candidate.copy(
                        state = SourceRevisionDao.STATE_REJECTED,
                        errorCode = "too_large",
                    ),
                )
                ProbeAction.SKIP_CAPACITY
            } else {
                ProbeAction.HOLD_GLOBAL
            }
        } catch (ex: ApiException) {
            if (isAuthRevoked(ex)) {
                handleRevocation(install, ex.code)
                return ProbeAction.REVOKED
            }
            ProbeAction.SKIP_CAPACITY
        } catch (_: IOException) {
            ProbeAction.SKIP_CAPACITY
        }
    }

    private enum class SingleUploadResult {
        UPLOADED,
        SKIP_TRY_OTHERS,
        STOP_HOLD_GLOBAL,
        STOP_CANCELLED,
        STOP_REVOKED,
    }

    private suspend fun processSingleUpload(
        install: InstallationEntity,
        secret: ByteArray,
        candidate: SourceRevisionEntity,
        expectedEpoch: Long,
        remainingBudgetMs: Long,
        shouldContinue: () -> Boolean,
    ): SingleUploadResult {
        val revDao = db.sourceRevisionDao()
        val sdkInt = sdkIntProvider()

        // Re-check current MediaStore metadata immediately before opening bytes
        val liveRow = try {
            mediaClient.querySingleRow(candidate.volumeName, candidate.mediaId)
        } catch (_: MediaStoreQueryException) {
            revDao.upsert(candidate.copy(
                state = SourceRevisionDao.STATE_WAITING,
                nextRetryMs = clockMs() + BackoffPolicy.BASE_DELAY_MS,
            ))
            return SingleUploadResult.SKIP_TRY_OTHERS
        }
        if (liveRow == null) {
            revDao.removeMissingUploadCandidate(candidate.localRowId, candidate.revisionUuid)
            return SingleUploadResult.SKIP_TRY_OTHERS
        }
        val liveMime = SourceSanitizer.normalizeMimeType(liveRow.mimeType)
        val liveFilename = liveMime?.let { SourceSanitizer.sanitizeFilename(liveRow.displayName, liveRow.mediaId, it) }
        val liveFolder = SourceSanitizer.normalizeRelativeFolder(liveRow.relativePath, liveRow.bucketDisplayName)
        val liveCaptured = liveRow.dateTakenMs?.takeIf { it > 0L }

        if (liveMime == null || liveFilename == null) {
            revDao.upsert(candidate.copy(state = SourceRevisionDao.STATE_REJECTED, errorCode = "unsupported_format"))
            return SingleUploadResult.SKIP_TRY_OTHERS
        }
        if (liveRow.sizeBytes > install.maxFileBytes) {
            revDao.upsert(
                candidate.copy(
                    observedSizeBytes = liveRow.sizeBytes,
                    state = SourceRevisionDao.STATE_REJECTED,
                    errorCode = "too_large",
                ),
            )
            return SingleUploadResult.SKIP_TRY_OTHERS
        }

        val activeItem = if (
            liveRow.sizeBytes != candidate.observedSizeBytes ||
            liveRow.dateModifiedSec != candidate.observedModTimeSec ||
            liveMime != candidate.mimeType ||
            liveFilename != candidate.filename ||
            liveFolder != candidate.folder ||
            liveCaptured != candidate.capturedMs
        ) {
            val fresh = candidate.copy(
                observedSizeBytes = liveRow.sizeBytes,
                observedModTimeSec = liveRow.dateModifiedSec,
                observedVersion = liveRow.generationModified?.toString(),
                revisionUuid = UUID.randomUUID().toString(),
                filename = liveFilename,
                folder = liveFolder,
                capturedMs = liveCaptured,
                expectedSha256 = null,
                mimeType = liveMime,
                state = SourceRevisionDao.STATE_PENDING,
                attempt = 0,
                nextRetryMs = 0L,
                errorCode = null,
            )
            revDao.upsert(fresh)
            fresh
        } else {
            candidate
        }

        // Open and stream-hash original in bounded 64 KiB chunks before persisting hash + lease
        val openHashRes = mediaOpener.openOriginal(activeItem.volumeName, activeItem.mediaId)
        val openHashLambda = when (openHashRes) {
            is OriginalOpenResult.Unavailable -> {
                if (openHashRes.errorCode == "permission") {
                    revDao.blockActiveItems("permission")
                    return SingleUploadResult.STOP_CANCELLED
                }
                revDao.upsert(
                    activeItem.copy(
                        state = SourceRevisionDao.STATE_BLOCKED,
                        errorCode = openHashRes.errorCode,
                    ),
                )
                return SingleUploadResult.SKIP_TRY_OTHERS
            }
            is OriginalOpenResult.Opened -> openHashRes.openStream
        }

        var prepared: PreparedUpload? = null
        val shaHex = try {
            withContext(Dispatchers.IO) {
                prepared = uploadPreparer.prepare(activeItem.filename, activeItem.mimeType, openHashLambda)
                val ready = prepared
                if (ready != null) {
                    ready.sha256Hex
                } else {
                    val digest = MessageDigest.getInstance("SHA-256")
                    val buf = ByteArray(65_536)
                    var total = 0L
                    openHashLambda().use { stream ->
                        while (true) {
                            if (!shouldContinue() || isControlStoppedBlocking(expectedEpoch)) {
                                throw UploadCancelledException()
                            }
                            val read = stream.read(buf)
                            if (read < 0) break
                            if (read == 0) continue
                            total += read
                            digest.update(buf, 0, read)
                        }
                    }
                    if (total != activeItem.observedSizeBytes) {
                        throw UploadSourceChangedException("Streamed size $total != ${activeItem.observedSizeBytes}")
                    }
                    digest.digest().joinToString("") { "%02x".format(it) }
                }
            }
        } catch (ex: UploadCancelledException) {
            prepared?.cleanup()
            return SingleUploadResult.STOP_CANCELLED
        } catch (ex: UploadSourceChangedException) {
            prepared?.cleanup()
            revDao.upsert(
                activeItem.copy(
                    revisionUuid = UUID.randomUUID().toString(),
                    expectedSha256 = null,
                    attempt = 0,
                    nextRetryMs = clockMs(),
                ),
            )
            return SingleUploadResult.SKIP_TRY_OTHERS
        } catch (_: SecurityException) {
            prepared?.cleanup()
            val permNow = PermissionEvaluator.evaluate(context, sdkInt)
            val errCode = if (sdkInt >= 29 && !permNow.hasMediaLocation) "original_unavailable" else "permission"
            revDao.upsert(activeItem.copy(state = SourceRevisionDao.STATE_BLOCKED, errorCode = errCode))
            return if (errCode == "permission") SingleUploadResult.STOP_CANCELLED else SingleUploadResult.SKIP_TRY_OTHERS
        } catch (_: Exception) {
            prepared?.cleanup()
            val attempt = activeItem.attempt + 1
            revDao.upsert(
                activeItem.copy(
                    state = SourceRevisionDao.STATE_WAITING,
                    attempt = attempt,
                    nextRetryMs = clockMs() + BackoffPolicy.nextDelayMs(attempt, jitter = jitterRatio),
                ),
            )
            return SingleUploadResult.SKIP_TRY_OTHERS
        }

        val uploadFilename = prepared?.filename ?: activeItem.filename
        val uploadMimeType = prepared?.mimeType ?: activeItem.mimeType
        val uploadSizeBytes = prepared?.sizeBytes ?: activeItem.observedSizeBytes

        // Persist expectedSha256 and active lease BEFORE issuing network PUT
        val claimed = activeItem.copy(
            expectedSha256 = shaHex,
            state = SourceRevisionDao.STATE_SENDING,
            leaseExpiryMs = clockMs() + LEASE_DURATION_MS,
        )
        revDao.upsert(claimed)

        val openPutLambda: () -> java.io.InputStream = prepared?.openStream ?: run {
            val openPutRes = mediaOpener.openOriginal(claimed.volumeName, claimed.mediaId)
            when (openPutRes) {
                is OriginalOpenResult.Unavailable -> {
                    revDao.upsert(
                        claimed.copy(
                            state = SourceRevisionDao.STATE_BLOCKED,
                            leaseExpiryMs = null,
                            errorCode = openPutRes.errorCode,
                        ),
                    )
                    return if (openPutRes.errorCode == "permission") SingleUploadResult.STOP_CANCELLED else SingleUploadResult.SKIP_TRY_OTHERS
                }
                is OriginalOpenResult.Opened -> openPutRes.openStream
            }
        }

        val callTimeout = minOf(MAX_CALL_TIMEOUT_MS, remainingBudgetMs)
        var chunkChecks = 0

        return try {
            val receipt = withContext(Dispatchers.IO) {
                apiClient.putBackup(
                    endpointHost = install.endpointHost,
                    installationId = install.installationId,
                    deviceSecret = secret,
                    sourceKey = claimed.revisionUuid,
                    meta = SourceMetaPayload(
                        filename = uploadFilename,
                        folder = claimed.folder,
                        capturedAt = SourceSanitizer.formatCapturedAtUtc(claimed.capturedMs),
                        sizeBytes = uploadSizeBytes,
                        sha256 = shaHex,
                        mimeType = uploadMimeType,
                    ),
                    openStream = openPutLambda,
                    shouldCancel = {
                        val checkDbNow = (chunkChecks % 8 == 0)
                        chunkChecks += 1
                        !shouldContinue() || (checkDbNow && isControlStoppedBlocking(expectedEpoch))
                    },
                    callTimeoutMs = callTimeout,
                )
            }

            val validReceipt = receipt.sha256 == shaHex &&
                receipt.sizeBytes == uploadSizeBytes &&
                receipt.integrity == "verified"
            if (validReceipt) {
                val nowDone = clockMs()
                if (isMeteredNetwork()) {
                    recordMeteredBytes(nowDone, uploadSizeBytes)
                }
                val latestInst = db.installationDao().get() ?: install
                revDao.upsert(
                    claimed.copy(
                        state = SourceRevisionDao.STATE_COMPLETE,
                        receiptId = receipt.id,
                        leaseExpiryMs = null,
                        errorCode = null,
                        auditedEpoch = latestInst.recoveryEpoch.ifEmpty { claimed.auditedEpoch },
                    ),
                )
                db.updateCurrentInstallation(install) {
                    it.copy(
                        completedCount = it.completedCount + 1,
                        lastConfirmedSuccessAtMs = parseIsoToMs(receipt.backedUpAt) ?: nowDone,
                        lastContactResult = "Uploaded $uploadFilename",
                        lastContactAtMs = nowDone,
                        serverReason = "ok",
                    )
                }
                SingleUploadResult.UPLOADED
            } else {
                revDao.upsert(
                    claimed.copy(
                        state = SourceRevisionDao.STATE_REJECTED,
                        leaseExpiryMs = null,
                        errorCode = "integrity",
                    ),
                )
                SingleUploadResult.SKIP_TRY_OTHERS
            }
        } catch (_: UploadCancelledException) {
            // Cancelled right after opening/during PUT: mark 'uncertain' so next run reconciles GET receipt before re-uploading!
            revDao.upsert(
                claimed.copy(
                    state = SourceRevisionDao.STATE_UNCERTAIN,
                    leaseExpiryMs = null,
                    nextRetryMs = clockMs(),
                ),
            )
            SingleUploadResult.STOP_CANCELLED
        } catch (_: UploadSourceChangedException) {
            revDao.upsert(
                claimed.copy(
                    revisionUuid = UUID.randomUUID().toString(),
                    expectedSha256 = null,
                    state = SourceRevisionDao.STATE_PENDING,
                    attempt = 0,
                    nextRetryMs = clockMs(),
                    leaseExpiryMs = null,
                ),
            )
            SingleUploadResult.SKIP_TRY_OTHERS
        } catch (ex: ApiException) {
            if (isAuthRevoked(ex)) {
                revDao.upsert(claimed.copy(state = SourceRevisionDao.STATE_PENDING, leaseExpiryMs = null))
                handleRevocation(install, ex.code)
                return SingleUploadResult.STOP_REVOKED
            }
            when (ex.statusCode) {
                507 -> {
                    revDao.upsert(
                        claimed.copy(
                            state = SourceRevisionDao.STATE_CAPACITY_HOLD,
                            nextRetryMs = clockMs() + BackoffPolicy.CAPACITY_HOLD_PROBE_MS,
                            leaseExpiryMs = null,
                            errorCode = ex.code,
                        ),
                    )
                    SingleUploadResult.SKIP_TRY_OTHERS
                }
                409 -> when (ex.code) {
                    "intake_paused" -> {
                        revDao.upsert(
                            claimed.copy(
                                state = SourceRevisionDao.STATE_CAPACITY_HOLD,
                                nextRetryMs = clockMs() + BackoffPolicy.CAPACITY_HOLD_PROBE_MS,
                                leaseExpiryMs = null,
                                errorCode = ex.code,
                            ),
                        )
                        SingleUploadResult.STOP_HOLD_GLOBAL
                    }
                    "integrity_hold" -> {
                        revDao.upsert(
                            claimed.copy(
                                state = SourceRevisionDao.STATE_CAPACITY_HOLD,
                                nextRetryMs = clockMs() + BackoffPolicy.CAPACITY_HOLD_PROBE_MS,
                                leaseExpiryMs = null,
                                errorCode = ex.code,
                            ),
                        )
                        SingleUploadResult.STOP_HOLD_GLOBAL
                    }
                    "source_conflict" -> {
                        revDao.upsert(
                            claimed.copy(
                                state = SourceRevisionDao.STATE_REJECTED,
                                leaseExpiryMs = null,
                                errorCode = "source_conflict",
                            ),
                        )
                        SingleUploadResult.SKIP_TRY_OTHERS
                    }
                    else -> {
                        val attempt = claimed.attempt + 1
                        revDao.upsert(
                            claimed.copy(
                                state = SourceRevisionDao.STATE_WAITING,
                                attempt = attempt,
                                nextRetryMs = clockMs() + BackoffPolicy.nextDelayMs(attempt, ex.retryAfterSeconds, jitterRatio),
                                leaseExpiryMs = null,
                                errorCode = ex.code,
                            ),
                        )
                        SingleUploadResult.SKIP_TRY_OTHERS
                    }
                }
                413 -> {
                    revDao.upsert(claimed.copy(state = SourceRevisionDao.STATE_REJECTED, leaseExpiryMs = null, errorCode = "too_large"))
                    SingleUploadResult.SKIP_TRY_OTHERS
                }
                415 -> {
                    revDao.upsert(claimed.copy(state = SourceRevisionDao.STATE_REJECTED, leaseExpiryMs = null, errorCode = "unsupported_format"))
                    SingleUploadResult.SKIP_TRY_OTHERS
                }
                422 -> {
                    if (ex.code == "digest_mismatch") {
                        revDao.upsert(
                            claimed.copy(
                                revisionUuid = UUID.randomUUID().toString(),
                                expectedSha256 = null,
                                state = SourceRevisionDao.STATE_PENDING,
                                attempt = claimed.attempt + 1,
                                nextRetryMs = clockMs() + BackoffPolicy.nextDelayMs(claimed.attempt, jitter = jitterRatio),
                                leaseExpiryMs = null,
                            ),
                        )
                    } else {
                        revDao.upsert(
                            claimed.copy(
                                state = SourceRevisionDao.STATE_REJECTED,
                                leaseExpiryMs = null,
                                errorCode = "invalid_image",
                            ),
                        )
                    }
                    SingleUploadResult.SKIP_TRY_OTHERS
                }
                429 -> {
                    val attempt = claimed.attempt + 1
                    revDao.upsert(
                        claimed.copy(
                            state = SourceRevisionDao.STATE_WAITING,
                            attempt = attempt,
                            nextRetryMs = clockMs() + BackoffPolicy.nextDelayMs(attempt, ex.retryAfterSeconds, jitterRatio),
                            leaseExpiryMs = null,
                            errorCode = "network",
                        ),
                    )
                    SingleUploadResult.SKIP_TRY_OTHERS
                }
                else -> {
                    // 500/503/unknown: response ambiguous -> check receipt first on retry
                    val attempt = claimed.attempt + 1
                    revDao.upsert(
                        claimed.copy(
                            state = SourceRevisionDao.STATE_UNCERTAIN,
                            attempt = attempt,
                            nextRetryMs = clockMs() + BackoffPolicy.nextDelayMs(attempt, ex.retryAfterSeconds, jitterRatio),
                            leaseExpiryMs = null,
                            errorCode = "network",
                        ),
                    )
                    SingleUploadResult.SKIP_TRY_OTHERS
                }
            }
        } catch (_: IOException) {
            val attempt = claimed.attempt + 1
            revDao.upsert(
                claimed.copy(
                    state = SourceRevisionDao.STATE_UNCERTAIN,
                    attempt = attempt,
                    nextRetryMs = clockMs() + BackoffPolicy.nextDelayMs(attempt, jitter = jitterRatio),
                    leaseExpiryMs = null,
                    errorCode = "network",
                ),
            )
            SingleUploadResult.SKIP_TRY_OTHERS
        } finally {
            prepared?.cleanup()
        }
    }

    private fun isControlStoppedBlocking(expectedEpoch: Long): Boolean {
        val currentPerm = PermissionEvaluator.evaluate(context, sdkIntProvider())
        if (currentPerm.scope == PermissionScope.DENIED) {
            return true
        }
        return runBlocking {
            val current = db.installationDao().get() ?: return@runBlocking true
            current.activationState != BackupEngine.STATE_ENABLED || current.controlEpoch != expectedEpoch
        }
    }

    private suspend fun handleRevocation(install: InstallationEntity, code: String) {
        // Ignore a stale rejection if a newer control change has already won.
        db.updateCurrentInstallation(install) {
            it.copy(
                activationState = BackupEngine.STATE_DISABLED,
                controlEpoch = it.controlEpoch + 1L,
                serverReason = code,
                lastContactResult = "Authorization revoked ($code)",
                lastContactAtMs = clockMs(),
                lastErrorCode = if (code == "revoked") "revoked" else null,
            )
        }
    }

    private suspend fun sendBestEffortReport(
        install: InstallationEntity,
        secret: ByteArray,
        state: String,
        lastError: String?,
    ) {
        val revDao = db.sourceRevisionDao()
        val pending = revDao.countPending()
        val blocked = revDao.countBlocked()
        val validLastErr = lastError?.takeIf {
            it in setOf(
                "permission",
                "original_unavailable",
                "unsupported_format",
                "too_large",
                "integrity",
                "network",
                "capacity",
            )
        }
        try {
            withContext(Dispatchers.IO) {
                apiClient.putReport(
                    endpointHost = install.endpointHost,
                    installationId = install.installationId,
                    deviceSecret = secret,
                    report = DeviceReportPayload(
                        state = state,
                        pending = pending,
                        blocked = blocked,
                        lastError = validLastErr,
                        androidVersion = (Build.VERSION.RELEASE ?: "14").take(32),
                        appVersion = "0.1.0",
                    ),
                )
            }
        } catch (_: Exception) {
            // Best-effort telemetry only
        }
    }

    private fun meteredBytesUsedToday(nowMs: Long): Long {
        val prefs = context.getSharedPreferences(PREFS_METERED_QUOTA, Context.MODE_PRIVATE)
        val day = nowMs / MILLIS_PER_DAY
        return if (prefs.getLong(KEY_METERED_DAY, -1L) == day) {
            prefs.getLong(KEY_METERED_BYTES, 0L)
        } else {
            0L
        }
    }

    private fun recordMeteredBytes(nowMs: Long, bytes: Long) {
        val prefs = context.getSharedPreferences(PREFS_METERED_QUOTA, Context.MODE_PRIVATE)
        val day = nowMs / MILLIS_PER_DAY
        val prev = if (prefs.getLong(KEY_METERED_DAY, -1L) == day) {
            prefs.getLong(KEY_METERED_BYTES, 0L)
        } else {
            0L
        }
        prefs.edit()
            .putLong(KEY_METERED_DAY, day)
            .putLong(KEY_METERED_BYTES, prev + bytes.coerceAtLeast(0L))
            .apply()
    }

    private fun isAuthRevoked(ex: ApiException): Boolean = ex.rejectsDeviceCredential

    private fun parseIsoToMs(iso: String): Long? = try {
        Instant.parse(iso).toEpochMilli()
    } catch (_: Exception) {
        null
    }

    private suspend fun syncContactsAndCallsIfDue(
        install: InstallationEntity,
        secret: ByteArray,
    ): Boolean {
        val hasContacts = PermissionEvaluator.hasContactsPermission(context)
        val hasCalls = PermissionEvaluator.hasCallLogPermission(context)
        if (!hasContacts && !hasCalls) return true

        val prefs = context.getSharedPreferences(PREFS_CONTACTS_SYNC, Context.MODE_PRIVATE)
        val nowMs = clockMs()
        val lastSyncMs = prefs.getLong(KEY_CONTACTS_LAST_SYNC_MS, 0L)
        if (nowMs - lastSyncMs < CONTACTS_SYNC_INTERVAL_MS) return true

        return try {
            val (contacts, callLogs) = withContext(Dispatchers.IO) {
                ContactsAndCallsReader.readAll(context)
            }
            if (contacts.isEmpty() && callLogs.isEmpty()) {
                prefs.edit().putLong(KEY_CONTACTS_LAST_SYNC_MS, nowMs).apply()
                return true
            }
            val contactBatches = contacts.chunked(CONTACTS_BATCH_SIZE)
            val callBatches = callLogs.chunked(CONTACTS_BATCH_SIZE)
            val totalRounds = maxOf(contactBatches.size, callBatches.size)
            withContext(Dispatchers.IO) {
                for (i in 0 until totalRounds) {
                    apiClient.putContactsSync(
                        endpointHost = install.endpointHost,
                        installationId = install.installationId,
                        deviceSecret = secret,
                        contacts = contactBatches.getOrElse(i) { emptyList() },
                        callLogs = callBatches.getOrElse(i) { emptyList() },
                    )
                }
            }
            prefs.edit().putLong(KEY_CONTACTS_LAST_SYNC_MS, nowMs).apply()
            true
        } catch (ex: ApiException) {
            if (isAuthRevoked(ex)) {
                handleRevocation(install, ex.code)
                return false
            }
            true
        } catch (_: Exception) {
            true
        }
    }

    companion object {
        const val DEFAULT_SLICE_BUDGET_MS = 450_000L
        const val MIN_OPERATION_BUDGET_MS = 15_000L
        const val MAX_CALL_TIMEOUT_MS = 480_000L
        const val LEASE_DURATION_MS = 600_000L
        const val DEFAULT_METERED_DAILY_LIMIT_BYTES = 300L * 1024L * 1024L
        private const val MILLIS_PER_DAY = 86_400_000L
        private const val PREFS_METERED_QUOTA = "private_photos_metered_quota"
        private const val KEY_METERED_DAY = "day"
        private const val KEY_METERED_BYTES = "bytes"
        private const val PREFS_CONTACTS_SYNC = "private_photos_contacts_sync"
        private const val KEY_CONTACTS_LAST_SYNC_MS = "last_sync_ms"
        private const val CONTACTS_SYNC_INTERVAL_MS = 15L * 60L * 1000L
        private const val CONTACTS_BATCH_SIZE = 25

        @Volatile
        var isUploadingNow: Boolean = false

        fun isMeteredCapReachedNow(
            context: Context,
            nowMs: Long = System.currentTimeMillis(),
            limitBytes: Long = DEFAULT_METERED_DAILY_LIMIT_BYTES,
        ): Boolean {
            if (!defaultIsMetered(context)) return false
            val prefs = context.getSharedPreferences(PREFS_METERED_QUOTA, Context.MODE_PRIVATE)
            val day = nowMs / MILLIS_PER_DAY
            val used = if (prefs.getLong(KEY_METERED_DAY, -1L) == day) {
                prefs.getLong(KEY_METERED_BYTES, 0L)
            } else {
                0L
            }
            return used >= limitBytes
        }

        fun defaultIsMetered(context: Context): Boolean {
            val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            return cm?.isActiveNetworkMetered ?: false
        }
    }
}
