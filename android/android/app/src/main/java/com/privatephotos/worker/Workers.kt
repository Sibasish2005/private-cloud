package com.privatephotos.worker

import android.content.Context
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import com.privatephotos.engine.BackupEngine
import com.privatephotos.engine.SyncCoordinator
import com.privatephotos.media.MediaStoreScanner
import com.privatephotos.security.SecretStore
import com.privatephotos.storage.PrivatePhotosDatabase

class ScanWorker(
    appContext: Context,
    params: WorkerParameters,
) : CoroutineWorker(appContext, params) {

    override suspend fun doWork(): Result {
        val appContext = applicationContext
        val db = PrivatePhotosDatabase.getInstance(appContext)
        val scheduler = AndroidWorkScheduler(appContext)
        val scanner = MediaStoreScanner(appContext, db)
        val forceFull = inputData.getBoolean(KEY_FORCE_FULL, false)

        val res = scanner.scan(
            forceFullReconciliation = forceFull,
            shouldContinue = { !isStopped },
        )
        if (res.blockedByPermission) return Result.success()
        if (res.retryRequired) return Result.retry()
        if (res.interrupted && !isStopped) {
            scheduler.scheduleInitialCatchUp(forceFullReconciliation = false)
            return Result.success()
        }
        if (!isStopped &&
            db.installationDao().get()?.activationState == BackupEngine.STATE_ENABLED
        ) {
            scheduler.scheduleUploadSlice()
        }
        return Result.success()
    }

    companion object {
        const val KEY_FORCE_FULL = "force_full"
    }
}

class UploadWorker(
    appContext: Context,
    params: WorkerParameters,
) : CoroutineWorker(appContext, params) {

    override suspend fun doWork(): Result {
        val appContext = applicationContext
        val scheduler = AndroidWorkScheduler(appContext)
        val coordinator = SyncCoordinator(
            context = appContext,
            db = PrivatePhotosDatabase.getInstance(appContext),
            secretStore = SecretStore(),
        )

        val outcome = coordinator.runUploadSlice(shouldContinue = { !isStopped })
        if (outcome.revokedOrInvalid) {
            scheduler.cancelAll()
            return Result.success()
        }
        if (!outcome.blockedByPermission && outcome.followUpDelayMs != null && !isStopped) {
            scheduler.scheduleUploadContinuation(delayMs = outcome.followUpDelayMs)
        }
        return Result.success()
    }
}

class DailySyncWorker(
    appContext: Context,
    params: WorkerParameters,
) : CoroutineWorker(appContext, params) {

    override suspend fun doWork(): Result {
        if (!isStopped) AndroidWorkScheduler(applicationContext).scheduleInitialCatchUp(keepExisting = true)
        return Result.success()
    }
}
