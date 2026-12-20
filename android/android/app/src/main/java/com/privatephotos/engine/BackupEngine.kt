package com.privatephotos.engine

import android.content.Context
import android.os.Build
import com.privatephotos.model.BackupControlState
import com.privatephotos.model.DeviceStatusSnapshot
import com.privatephotos.model.PermissionScope
import com.privatephotos.net.ApiClient
import com.privatephotos.net.ApiException
import com.privatephotos.net.DeviceReportPayload
import com.privatephotos.permissions.PermissionEvaluator
import com.privatephotos.security.EncryptedSecret
import com.privatephotos.security.SecretStore
import com.privatephotos.storage.InstallationEntity
import com.privatephotos.storage.PrivatePhotosDatabase
import com.privatephotos.storage.updateCurrentInstallation
import com.privatephotos.worker.BackupWorkScheduler
import com.privatephotos.worker.NoOpWorkScheduler
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.time.Instant
import java.time.format.DateTimeFormatter
import java.util.UUID

class BackupEngine(
    private val context: Context,
    private val db: PrivatePhotosDatabase,
    private val secretStore: SecretStore,
    private val apiClient: ApiClient = ApiClient(),
    private val workScheduler: BackupWorkScheduler = NoOpWorkScheduler,
    private val sendReportOnControlChange: Boolean = false,
    private val sdkIntProvider: () -> Int = { Build.VERSION.SDK_INT },
) {
    private val mutex = Mutex()
    private val permissionTick = MutableStateFlow(0L)

    fun notifyPermissionChanged() {
        permissionTick.value += 1
    }

    suspend fun onPermissionResult(): DeviceStatusSnapshot = mutex.withLock {
        notifyPermissionChanged()
        val current = db.installationDao().get() ?: return@withLock buildLiveSnapshot(null)
        val sdkInt = sdkIntProvider()
        val perm = PermissionEvaluator.evaluate(context, sdkInt)
        val revDao = db.sourceRevisionDao()
        val nowMs = System.currentTimeMillis()

        if (current.activationState == STATE_ENABLED) {
            if (perm.scope == PermissionScope.DENIED) {
                revDao.blockActiveItems("permission")
                workScheduler.cancelAll()
            } else {
                revDao.promoteBlockedByError("permission", nowMs)
                if (sdkInt < 29 || perm.hasMediaLocation) {
                    revDao.promoteBlockedByError("original_unavailable", nowMs)
                }
                workScheduler.scheduleDailyPeriodicSync()
                workScheduler.scheduleInitialCatchUp(forceFullReconciliation = true)
            }
        }
        val snap = buildLiveSnapshot(current)
        reportIfConfigured(current, snap)
        snap
    }

    fun observeStatus(): Flow<DeviceStatusSnapshot> = combine(
        db.installationDao().observe(),
        db.sourceRevisionDao().observePendingCount(),
        db.sourceRevisionDao().observeBlockedCount(),
        db.sourceRevisionDao().observeUnsupportedCount(),
        permissionTick,
    ) { installation, pending, blocked, unsupported, _ ->
        buildSnapshot(installation, pending, blocked, unsupported)
    }

    suspend fun readStatus(): DeviceStatusSnapshot = mutex.withLock {
        val installation = db.installationDao().get()
        buildLiveSnapshot(installation)
    }

    suspend fun pair(endpointHost: String, inviteSecret: String, displayName: String): DeviceStatusSnapshot =
        mutex.withLock {
            val existing = db.installationDao().get()
            if (existing != null && existing.lastContactResult != "Pairing rejected") {
                throw IllegalStateException("Device is already paired; disable/re-pair only after revocation")
            }

            val validHost = ApiClient.validateEndpointHost(endpointHost)
            val cleanInvite = inviteSecret.trim()
            val cleanName = displayName.trim()
            require(cleanName.length in 1..80) { "Display name must be 1..80 characters" }

            val installationId = UUID.randomUUID().toString()
            val secret = secretStore.generateSecretBytes()
            val encrypted = secretStore.encryptSecret(secret)
            val nowMs = System.currentTimeMillis()

            // Persist encrypted credentials with activationState="disabled" before network call
            // so a lost HTTP reply can be verified via status probe.
            val pendingInstall = InstallationEntity(
                id = 1,
                installationId = installationId,
                endpointHost = validHost,
                controlEpoch = 1L,
                activationState = STATE_DISABLED,
                encryptedSecretB64 = encrypted.ciphertextB64,
                secretIvB64 = encrypted.ivB64,
                lastContactResult = "Pairing in progress",
                lastContactAtMs = nowMs,
                lastConfirmedSuccessAtMs = null,
                serverReason = "",
                recoveryEpoch = "",
                completedCount = 0,
            )
            db.installationDao().upsert(pendingInstall)

            val androidVer = (Build.VERSION.RELEASE ?: "14").take(32)
            val appVer = "0.1.0"

            try {
                withContext(Dispatchers.IO) {
                    apiClient.enroll(
                        endpointHost = validHost,
                        inviteSecret = cleanInvite,
                        installationId = installationId,
                        deviceSecret = secret,
                        displayName = cleanName,
                        androidVersion = androidVer,
                        appVersion = appVer,
                    )
                }

                var updated = pendingInstall.copy(
                    lastContactResult = "Paired",
                    lastContactAtMs = System.currentTimeMillis(),
                )
                db.installationDao().upsert(updated)

                updated = refreshWithSecretLocked(updated, secret)
                buildLiveSnapshot(updated)
            } catch (ex: ApiException) {
                val failed = pendingInstall.copy(
                    lastContactResult = "Pairing failed (${ex.code})",
                    lastContactAtMs = System.currentTimeMillis(),
                )
                db.installationDao().upsert(failed)
                throw ex
            } catch (ex: Exception) {
                val uncertain = pendingInstall.copy(
                    lastContactResult = "Pairing interrupted (${ex.message ?: "network error"})",
                    lastContactAtMs = System.currentTimeMillis(),
                )
                db.installationDao().upsert(uncertain)
                throw ex
            }
        }

    suspend fun enable(): DeviceStatusSnapshot = mutex.withLock {
        val current = requirePaired()
        val sdkInt = sdkIntProvider()
        val perm = PermissionEvaluator.evaluate(context, sdkInt)
        if (perm.scope == PermissionScope.DENIED) {
            throw IllegalStateException("Grant photo permission before enabling automatic backup")
        }
        val revDao = db.sourceRevisionDao()
        val nowMs = System.currentTimeMillis()
        revDao.promoteBlockedByError("permission", nowMs)
        if (sdkInt < 29 || perm.hasMediaLocation) {
            revDao.promoteBlockedByError("original_unavailable", nowMs)
        }
        val next = current.copy(
            activationState = STATE_ENABLED,
            controlEpoch = current.controlEpoch + 1,
            lastPeriodicScanAtMs = null,
        )
        db.installationDao().upsert(next)
        workScheduler.scheduleDailyPeriodicSync()
        workScheduler.scheduleInitialCatchUp(forceFullReconciliation = true)
        val snap = buildLiveSnapshot(next)
        reportIfConfigured(next, snap)
        snap
    }

    suspend fun pause(): DeviceStatusSnapshot = mutex.withLock {
        val current = requirePaired()
        val next = current.copy(
            activationState = STATE_PAUSED,
            controlEpoch = current.controlEpoch + 1,
        )
        db.installationDao().upsert(next)
        workScheduler.cancelAll()
        val snap = buildLiveSnapshot(next)
        reportIfConfigured(next, snap)
        snap
    }

    suspend fun resume(): DeviceStatusSnapshot = mutex.withLock {
        val current = requirePaired()
        val sdkInt = sdkIntProvider()
        val perm = PermissionEvaluator.evaluate(context, sdkInt)
        if (perm.scope == PermissionScope.DENIED) {
            throw IllegalStateException("Grant photo permission before resuming backup")
        }
        val revDao = db.sourceRevisionDao()
        val nowMs = System.currentTimeMillis()
        revDao.promoteBlockedByError("permission", nowMs)
        if (sdkInt < 29 || perm.hasMediaLocation) {
            revDao.promoteBlockedByError("original_unavailable", nowMs)
        }
        val next = current.copy(
            activationState = STATE_ENABLED,
            controlEpoch = current.controlEpoch + 1,
            lastPeriodicScanAtMs = null,
        )
        db.installationDao().upsert(next)
        workScheduler.scheduleDailyPeriodicSync()
        workScheduler.scheduleInitialCatchUp(forceFullReconciliation = true)
        val snap = buildLiveSnapshot(next)
        reportIfConfigured(next, snap)
        snap
    }

    suspend fun disable(): DeviceStatusSnapshot = mutex.withLock {
        val current = requirePaired()
        val next = current.copy(
            activationState = STATE_DISABLED,
            controlEpoch = current.controlEpoch + 1,
        )
        db.installationDao().upsert(next)
        workScheduler.cancelAll()
        val snap = buildLiveSnapshot(next)
        reportIfConfigured(next, snap)
        snap
    }

    suspend fun refreshStatus(): DeviceStatusSnapshot = mutex.withLock {
        val current = db.installationDao().get()
            ?: return@withLock buildLiveSnapshot(null)
        val secret = secretStore.decryptSecret(
            EncryptedSecret(current.encryptedSecretB64, current.secretIvB64),
        )
        val sdkInt = sdkIntProvider()
        val perm = PermissionEvaluator.evaluate(context, sdkInt)
        val revDao = db.sourceRevisionDao()
        val nowMs = System.currentTimeMillis()
        var permissionRestored = false
        if (current.activationState == STATE_ENABLED) {
            if (perm.scope == PermissionScope.DENIED) {
                revDao.blockActiveItems("permission")
                db.updateCurrentInstallation(current) { it.copy(lastErrorCode = "permission") }
                workScheduler.cancelAll()
            } else {
                permissionRestored = revDao.promoteBlockedByError("permission", nowMs) > 0 ||
                    current.lastErrorCode == "permission"
                if (sdkInt < 29 || perm.hasMediaLocation) {
                    revDao.promoteBlockedByError("original_unavailable", nowMs)
                }
            }
        }
        val updated = refreshWithSecretLocked(current, secret)
        val snap = buildLiveSnapshot(updated)
        if (updated.activationState == STATE_ENABLED &&
            PermissionEvaluator.evaluate(context, sdkInt).scope != PermissionScope.DENIED
        ) {
            workScheduler.scheduleDailyPeriodicSync()
            val hasPartialScan = db.volumeCursorDao().getAll().any { it.pageKey != null }
            if (permissionRestored || updated.lastPeriodicScanAtMs == null || hasPartialScan) {
                workScheduler.scheduleInitialCatchUp(
                    forceFullReconciliation = permissionRestored,
                    keepExisting = true,
                )
            } else if (snap.pendingCount > 0 || updated.recoveryEpoch != updated.lastAuditedRecoveryEpoch) {
                workScheduler.scheduleUploadSlice()
            }
        }
        if (updated.activationState != STATE_DISABLED || updated.serverReason !in setOf("revoked", "invalid_credential")) {
            reportIfConfigured(updated, snap, secret)
        }
        snap
    }

    private suspend fun refreshWithSecretLocked(
        current: InstallationEntity,
        secret: ByteArray,
    ): InstallationEntity {
        val nowMs = System.currentTimeMillis()
        return try {
            val status = withContext(Dispatchers.IO) {
                apiClient.fetchDeviceStatus(
                    endpointHost = current.endpointHost,
                    installationId = current.installationId,
                    deviceSecret = secret,
                )
            }
            db.sourceRevisionDao().promoteTooLargeUpTo(status.maxFileBytes, nowMs)
            updateStatus(current) { latest ->
                latest.copy(
                    completedCount = status.completedCount,
                    lastConfirmedSuccessAtMs = status.lastSuccessAt?.let { parseIsoToMs(it) }
                        ?: latest.lastConfirmedSuccessAtMs,
                    serverReason = status.reason,
                    recoveryEpoch = status.recoveryEpoch,
                    receiptAuditCursor = latest.receiptAuditCursor.takeIf { latest.recoveryEpoch == status.recoveryEpoch },
                    maxFileBytes = status.maxFileBytes,
                    lastContactResult = if (status.accepting) "Connected (${status.reason})" else "Waiting (${status.reason})",
                    lastContactAtMs = nowMs,
                    lastErrorCode = latest.lastErrorCode?.takeUnless { it == "network" },
                )
            }
        } catch (ex: ApiException) {
            if (ex.rejectsDeviceCredential) {
                val revoked = db.updateCurrentInstallation(current) {
                    it.copy(
                        activationState = STATE_DISABLED,
                        controlEpoch = it.controlEpoch + 1,
                        lastContactResult = "Authorization revoked (${ex.code})",
                        lastContactAtMs = nowMs,
                        serverReason = ex.code,
                        lastErrorCode = "permission",
                    )
                }
                if (revoked != null) workScheduler.cancelAll()
                return revoked ?: db.installationDao().get() ?: current
            }
            updateStatus(current) {
                it.copy(
                    lastContactResult = "Server error (${ex.code})",
                    lastContactAtMs = nowMs,
                    serverReason = ex.code,
                )
            }
        } catch (ex: CancellationException) {
            throw ex
        } catch (_: Exception) {
            updateStatus(current) {
                it.copy(
                    lastContactResult = "Offline / unreachable",
                    lastContactAtMs = nowMs,
                    lastErrorCode = it.lastErrorCode ?: "network",
                )
            }
        }
    }

    private suspend fun updateStatus(
        current: InstallationEntity,
        update: (InstallationEntity) -> InstallationEntity,
    ): InstallationEntity = db.updateCurrentInstallation(current, update)
        ?: db.installationDao().get()
        ?: current

    private suspend fun reportIfConfigured(
        install: InstallationEntity,
        snapshot: DeviceStatusSnapshot,
        knownSecret: ByteArray? = null,
    ) {
        if (!sendReportOnControlChange) return
        val secret = knownSecret ?: try {
            secretStore.decryptSecret(EncryptedSecret(install.encryptedSecretB64, install.secretIvB64))
        } catch (_: Exception) {
            return
        }
        val stateWire = when (snapshot.controlState) {
            BackupControlState.ENABLED -> "enabled"
            BackupControlState.PAUSED -> "paused"
            BackupControlState.PERMISSION_BLOCKED -> "permission_blocked"
            BackupControlState.CAPACITY_HOLD -> "capacity_hold"
            else -> "disabled"
        }
        val lastErr = db.sourceRevisionDao().findPrimaryBlockedError() ?: install.lastErrorCode
        val validLastErr = lastErr?.takeIf {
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
                        state = stateWire,
                        pending = snapshot.pendingCount,
                        blocked = snapshot.blockedCount,
                        lastError = validLastErr,
                        androidVersion = (Build.VERSION.RELEASE ?: "14").take(32),
                        appVersion = "0.1.0",
                    ),
                )
            }
        } catch (_: Exception) {
            // Best-effort report only
        }
    }

    private suspend fun requirePaired(): InstallationEntity {
        return db.installationDao().get()
            ?: throw IllegalStateException("Pair this device before changing backup controls")
    }

    private suspend fun buildLiveSnapshot(install: InstallationEntity?): DeviceStatusSnapshot {
        if (install == null) {
            return buildSnapshot(null, 0, 0, 0)
        }
        val revDao = db.sourceRevisionDao()
        return buildSnapshot(
            install = install,
            pending = revDao.countPending(),
            blocked = revDao.countBlocked(),
            unsupported = revDao.countUnsupported(),
        )
    }

    private fun buildSnapshot(
        install: InstallationEntity?,
        pending: Int,
        blocked: Int,
        unsupported: Int,
    ): DeviceStatusSnapshot {
        val perm = PermissionEvaluator.evaluate(context, sdkIntProvider())
        if (install == null) {
            return DeviceStatusSnapshot(
                appName = "Private Photos",
                destinationHost = "",
                isPaired = false,
                installationId = "",
                permissionScope = perm.scope,
                hasMediaLocation = perm.hasMediaLocation,
                controlState = BackupControlState.UNPAIRED,
                backupEnabled = false,
                pendingCount = 0,
                completedCount = 0,
                blockedCount = 0,
                unsupportedCount = 0,
                lastConnectionResult = "Not paired",
                lastConnectionAt = "",
                lastConfirmedBackupAt = "",
                serverReason = "",
                recoveryEpoch = "",
            )
        }

        val controlState = when {
            install.activationState == STATE_ENABLED && perm.scope == PermissionScope.DENIED ->
                BackupControlState.PERMISSION_BLOCKED
            install.activationState == STATE_ENABLED &&
                install.serverReason in setOf("quota", "disk_low", "owner_paused", "integrity_hold", "recovering") ->
                BackupControlState.CAPACITY_HOLD
            install.activationState == STATE_ENABLED -> BackupControlState.ENABLED
            install.activationState == STATE_PAUSED -> BackupControlState.PAUSED
            else -> BackupControlState.DISABLED
        }

        val backupEnabled = controlState == BackupControlState.ENABLED || controlState == BackupControlState.CAPACITY_HOLD

        return DeviceStatusSnapshot(
            appName = "Private Photos",
            destinationHost = install.endpointHost,
            isPaired = true,
            installationId = install.installationId,
            permissionScope = perm.scope,
            hasMediaLocation = perm.hasMediaLocation,
            controlState = controlState,
            backupEnabled = backupEnabled,
            pendingCount = pending,
            completedCount = install.completedCount,
            blockedCount = blocked,
            unsupportedCount = unsupported,
            lastConnectionResult = install.lastContactResult,
            lastConnectionAt = install.lastContactAtMs?.let(::formatMsIso).orEmpty(),
            lastConfirmedBackupAt = install.lastConfirmedSuccessAtMs?.let(::formatMsIso).orEmpty(),
            serverReason = install.serverReason,
            recoveryEpoch = install.recoveryEpoch,
        )
    }

    private fun formatMsIso(ms: Long): String =
        DateTimeFormatter.ISO_INSTANT.format(Instant.ofEpochMilli(ms))

    private fun parseIsoToMs(iso: String): Long? = try {
        Instant.parse(iso).toEpochMilli()
    } catch (_: Exception) {
        null
    }

    companion object {
        const val STATE_DISABLED = "disabled"
        const val STATE_ENABLED = "enabled"
        const val STATE_PAUSED = "paused"
    }
}
