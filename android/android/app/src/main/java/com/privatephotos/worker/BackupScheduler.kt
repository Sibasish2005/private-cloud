package com.privatephotos.worker

import android.content.Context
import androidx.work.Constraints
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.workDataOf
import java.util.concurrent.TimeUnit

interface BackupWorkScheduler {
    fun scheduleInitialCatchUp(forceFullReconciliation: Boolean = false, keepExisting: Boolean = false)
    fun scheduleDailyPeriodicSync()
    fun scheduleUploadSlice(delayMs: Long = 0L)
    fun cancelAll()
}

object NoOpWorkScheduler : BackupWorkScheduler {
    override fun scheduleInitialCatchUp(forceFullReconciliation: Boolean, keepExisting: Boolean) = Unit
    override fun scheduleDailyPeriodicSync() = Unit
    override fun scheduleUploadSlice(delayMs: Long) = Unit
    override fun cancelAll() = Unit
}

class AndroidWorkScheduler(private val context: Context) : BackupWorkScheduler {

    override fun scheduleInitialCatchUp(forceFullReconciliation: Boolean, keepExisting: Boolean) {
        val req = OneTimeWorkRequestBuilder<ScanWorker>()
            .setInputData(workDataOf(ScanWorker.KEY_FORCE_FULL to forceFullReconciliation))
            .build()
        WorkManager.getInstance(context).enqueueUniqueWork(
            UNIQUE_SCAN_WORK,
            if (keepExisting) ExistingWorkPolicy.KEEP else ExistingWorkPolicy.REPLACE,
            req,
        )
    }

    override fun scheduleDailyPeriodicSync() {
        val constraints = Constraints.Builder()
            .setRequiredNetworkType(NetworkType.UNMETERED)
            .setRequiresBatteryNotLow(true)
            .build()
        val req = PeriodicWorkRequestBuilder<DailySyncWorker>(24L, TimeUnit.HOURS)
            .setConstraints(constraints)
            .build()
        WorkManager.getInstance(context).enqueueUniquePeriodicWork(
            UNIQUE_DAILY_WORK,
            ExistingPeriodicWorkPolicy.KEEP,
            req,
        )
    }

    override fun scheduleUploadSlice(delayMs: Long) =
        enqueueUpload(delayMs, ExistingWorkPolicy.KEEP)

    fun scheduleUploadContinuation(delayMs: Long) =
        enqueueUpload(delayMs, ExistingWorkPolicy.APPEND_OR_REPLACE)

    private fun enqueueUpload(delayMs: Long, policy: ExistingWorkPolicy) {
        val constraints = Constraints.Builder()
            .setRequiredNetworkType(NetworkType.UNMETERED)
            .setRequiresBatteryNotLow(true)
            .build()
        val req = OneTimeWorkRequestBuilder<UploadWorker>()
            .setConstraints(constraints)
            .setInitialDelay(delayMs.coerceAtLeast(0L), TimeUnit.MILLISECONDS)
            .build()
        WorkManager.getInstance(context).enqueueUniqueWork(
            UNIQUE_UPLOAD_WORK,
            policy,
            req,
        )
    }

    override fun cancelAll() {
        val wm = WorkManager.getInstance(context)
        wm.cancelUniqueWork(UNIQUE_SCAN_WORK)
        wm.cancelUniqueWork(UNIQUE_UPLOAD_WORK)
        wm.cancelUniqueWork(UNIQUE_DAILY_WORK)
    }

    companion object {
        const val UNIQUE_SCAN_WORK = "private_photos_scan"
        const val UNIQUE_UPLOAD_WORK = "private_photos_upload"
        const val UNIQUE_DAILY_WORK = "private_photos_daily_sync"
    }
}
