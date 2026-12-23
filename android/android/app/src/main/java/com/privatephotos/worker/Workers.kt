package com.privatephotos.worker

import android.content.Context
import androidx.work.CoroutineWorker
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import com.privatephotos.engine.BackupEngine
import com.privatephotos.engine.SyncCoordinator
import com.privatephotos.engine.awaitingReopen
import com.privatephotos.media.MediaStoreScanner
import com.privatephotos.security.SecretStore
import com.privatephotos.storage.PrivatePhotosDatabase
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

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
        val db = PrivatePhotosDatabase.getInstance(appContext)
        val coordinator = SyncCoordinator(
            context = appContext,
            db = db,
            secretStore = SecretStore(),
        )

        val outcome = coordinator.runUploadSlice(shouldContinue = { !isStopped })
        if (outcome.revokedOrInvalid) {
            val current = db.installationDao().get()
            if (current?.awaitingReopen == true) {
                scheduler.cancelAll()
                scheduler.scheduleReopenCheck()
            } else if (current?.serverReason == "invalid_credential") {
                scheduler.cancelAll()
            }
            return Result.success()
        }
        if (!outcome.blockedByPermission && outcome.followUpDelayMs != null && !isStopped) {
            scheduler.scheduleUploadContinuation(delayMs = outcome.followUpDelayMs)
        }
        return Result.success()
    }
}

class ReopenWorker(
    appContext: Context,
    params: WorkerParameters,
) : CoroutineWorker(appContext, params) {
    override suspend fun doWork(): Result {
        val db = PrivatePhotosDatabase.getInstance(applicationContext)
        val scheduler = AndroidWorkScheduler(applicationContext)
        if (db.installationDao().get()?.awaitingReopen != true) {
            scheduler.cancelReopenCheck()
            return Result.success()
        }
        // Only the status call runs while suspended. A successful response
        // reuses the original installation and schedules a catch-up scan.
        BackupEngine(applicationContext, db, SecretStore(), workScheduler = scheduler).refreshStatus()
        return Result.success()
    }
}

class DailySyncWorker(
    appContext: Context,
    params: WorkerParameters,
) : CoroutineWorker(appContext, params) {

    override suspend fun doWork(): Result {
        if (isStopped) return Result.success()
        val scheduler = AndroidWorkScheduler(applicationContext)
        val db = PrivatePhotosDatabase.getInstance(applicationContext)
        if (db.installationDao().get()?.activationState == BackupEngine.STATE_ENABLED) {
            // ScanWorker checks media access, discovers changes and queues UploadWorker.
            scheduler.scheduleInitialCatchUp(keepExisting = true)
        }
        // Recalculate from the local calendar so a late run doesn't shift all future backups.
        // Updating this ID also prevents a concurrent pause or revoke from recreating the job.
        if (!isStopped) {
            val next = scheduler.dailyRequest().setId(id).build()
            withContext(Dispatchers.IO) {
                WorkManager.getInstance(applicationContext).updateWork(next).get()
            }
        }
        return Result.success()
    }
}
