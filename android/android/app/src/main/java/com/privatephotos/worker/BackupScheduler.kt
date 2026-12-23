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
import java.time.LocalTime
import java.time.ZonedDateTime
import java.util.concurrent.TimeUnit

interface BackupWorkScheduler {
    fun scheduleInitialCatchUp(forceFullReconciliation: Boolean = false, keepExisting: Boolean = false)
    fun scheduleDailyPeriodicSync()
    fun scheduleUploadSlice(delayMs: Long = 0L)
    fun scheduleReopenCheck()
    fun cancelReopenCheck()
    fun cancelAll()
}

object NoOpWorkScheduler : BackupWorkScheduler {
    override fun scheduleInitialCatchUp(forceFullReconciliation: Boolean, keepExisting: Boolean) = Unit
    override fun scheduleDailyPeriodicSync() = Unit
    override fun scheduleUploadSlice(delayMs: Long) = Unit
    override fun scheduleReopenCheck() = Unit
    override fun cancelReopenCheck() = Unit
    override fun cancelAll() = Unit
}

internal fun nextDailySync(now: ZonedDateTime): ZonedDateTime {
    val twoAm = LocalTime.of(2, 0)
    val today = now.toLocalDate().atTime(twoAm).atZone(now.zone)
    if (today.isAfter(now)) return today
    return now.toLocalDate().plusDays(1).atTime(twoAm).atZone(now.zone)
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
        val wm = WorkManager.getInstance(context)
        // Retire the old midnight job on upgrade. KEEP preserves a late run across status polls.
        wm.cancelUniqueWork(LEGACY_DAILY_WORK)
        wm.enqueueUniquePeriodicWork(
            UNIQUE_DAILY_WORK,
            ExistingPeriodicWorkPolicy.KEEP,
            dailyRequest().build(),
        )
    }

    // Scanning is local. Only the upload worker needs a connection.
    internal fun dailyRequest() = PeriodicWorkRequestBuilder<DailySyncWorker>(24L, TimeUnit.HOURS)
        .setConstraints(Constraints.Builder().setRequiresBatteryNotLow(true).build())
        .setNextScheduleTimeOverride(nextDailySync(ZonedDateTime.now()).toInstant().toEpochMilli())

    override fun scheduleUploadSlice(delayMs: Long) =
        enqueueUpload(delayMs, ExistingWorkPolicy.KEEP)

    override fun scheduleReopenCheck() {
        val req = PeriodicWorkRequestBuilder<ReopenWorker>(15L, TimeUnit.MINUTES)
            .setInitialDelay(30L, TimeUnit.SECONDS)
            .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
            .build()
        WorkManager.getInstance(context).enqueueUniquePeriodicWork(
            UNIQUE_REOPEN_WORK, ExistingPeriodicWorkPolicy.KEEP, req,
        )
    }

    override fun cancelReopenCheck() {
        WorkManager.getInstance(context).cancelUniqueWork(UNIQUE_REOPEN_WORK)
    }

    fun scheduleUploadContinuation(delayMs: Long) =
        enqueueUpload(delayMs, ExistingWorkPolicy.APPEND_OR_REPLACE)

    private fun enqueueUpload(delayMs: Long, policy: ExistingWorkPolicy) {
        val constraints = Constraints.Builder()
            .setRequiredNetworkType(NetworkType.CONNECTED)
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
        wm.cancelUniqueWork(LEGACY_DAILY_WORK)
        cancelReopenCheck()
    }

    companion object {
        const val UNIQUE_SCAN_WORK = "private_photos_scan"
        const val UNIQUE_UPLOAD_WORK = "private_photos_upload"
        internal const val LEGACY_DAILY_WORK = "private_photos_daily_sync"
        const val UNIQUE_DAILY_WORK = "private_photos_daily_sync_2am"
        const val UNIQUE_REOPEN_WORK = "private_photos_reopen_check"
    }
}
