package com.privatephotos

import android.Manifest
import android.app.Application
import android.app.NotificationManager
import android.content.Context
import android.os.Handler
import android.os.Looper
import androidx.room.Room
import androidx.test.core.app.ApplicationProvider
import androidx.work.Configuration
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.WorkInfo
import androidx.work.WorkManager
import androidx.work.testing.SynchronousExecutor
import androidx.work.testing.TestListenableWorkerBuilder
import androidx.work.testing.WorkManagerTestInitHelper
import com.privatephotos.engine.BackupEngine
import com.privatephotos.security.SecretStore
import com.privatephotos.storage.InstallationEntity
import com.privatephotos.storage.PrivatePhotosDatabase
import com.privatephotos.worker.AndroidWorkScheduler
import com.privatephotos.worker.BackupWorkScheduler
import com.privatephotos.worker.DailySyncWorker
import com.privatephotos.worker.MediaContentObserver
import com.privatephotos.worker.ScanWorker
import com.privatephotos.worker.nextDailySync
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.time.ZoneId
import java.time.ZonedDateTime
import java.util.UUID
import java.util.concurrent.TimeUnit

class RecordingWorkScheduler : BackupWorkScheduler {
    var catchUpCalls = 0
    var lastCatchUpForceFull = false
    var dailyCalls = 0
    var uploadDelays = mutableListOf<Long>()
    var cancelCalls = 0
    var reopenCalls = 0
    var cancelReopenCalls = 0

    override fun scheduleReopenCheck() { reopenCalls++ }
    override fun cancelReopenCheck() { cancelReopenCalls++ }

    override fun scheduleInitialCatchUp(forceFullReconciliation: Boolean, keepExisting: Boolean) {
        catchUpCalls += 1
        lastCatchUpForceFull = forceFullReconciliation
    }

    override fun scheduleDailyPeriodicSync() {
        dailyCalls += 1
    }

    override fun scheduleUploadSlice(delayMs: Long) {
        uploadDelays.add(delayMs)
    }

    override fun cancelAll() {
        cancelCalls += 1
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class BackupSchedulerTest {

    private lateinit var context: Application

    @Before
    fun setUpWorkManager() {
        context = ApplicationProvider.getApplicationContext<Application>()
        val config = Configuration.Builder()
            .setExecutor(SynchronousExecutor())
            .setTaskExecutor(SynchronousExecutor())
            .build()
        WorkManagerTestInitHelper.initializeTestWorkManager(context, config)
    }

    @org.junit.After
    fun tearDownWorkManager() {
        WorkManager.getInstance(context).cancelAllWork().result.get()
        shadowOf(Looper.getMainLooper()).idle()
    }

    @Test
    fun suspendedDeviceKeepsOneNetworkCheckUntilReopened() {
        val scheduler = AndroidWorkScheduler(context)
        val wm = WorkManager.getInstance(context)
        fun checkInfo() = wm.getWorkInfosForUniqueWork(AndroidWorkScheduler.UNIQUE_REOPEN_WORK).get().single()
        scheduler.scheduleReopenCheck()
        val check = checkInfo()
        assertEquals(WorkInfo.State.ENQUEUED, check.state)
        assertEquals(NetworkType.CONNECTED, check.constraints.requiredNetworkType)
        assertEquals(TimeUnit.MINUTES.toMillis(15), check.periodicityInfo?.repeatIntervalMillis)
        scheduler.scheduleReopenCheck()
        assertEquals(check.id, checkInfo().id)
        scheduler.cancelReopenCheck()
        assertEquals(WorkInfo.State.CANCELLED, checkInfo().state)
    }

    @Test
    fun targetsNextLocalTwoAmEvenWhenThePreviousRunWasLate() {
        val two = ZonedDateTime.of(2026, 12, 21, 2, 0, 0, 0, ZoneId.of("Asia/Kolkata"))
        assertEquals(two, nextDailySync(two.minusSeconds(1)))
        assertEquals(two, nextDailySync(two.minusHours(4)))
        assertEquals(two.plusDays(1), nextDailySync(two))
        assertEquals(two.plusDays(1), nextDailySync(two.plusHours(5)))

        // When 02:00 doesn't exist, use the first valid time and return to 02:00 the next day.
        val spring = ZonedDateTime.of(2026, 3, 8, 1, 30, 0, 0, ZoneId.of("America/New_York"))
        val afterGap = nextDailySync(spring)
        assertEquals(3, afterGap.hour)
        assertEquals(2, nextDailySync(afterGap).hour)
    }

    @Test
    fun dailyWorkerReschedulesAndOnlyQueuesScanForEnabledDevice() = runTest {
        val wm = WorkManager.getInstance(context)
        val scheduler = AndroidWorkScheduler(context)
        scheduler.scheduleDailyPeriodicSync()
        fun daily() = wm.getWorkInfosForUniqueWork(AndroidWorkScheduler.UNIQUE_DAILY_WORK).get().single()
        val id = daily().id
        suspend fun runDaily() {
            val worker = TestListenableWorkerBuilder<DailySyncWorker>(context).setId(id).build()
            assertEquals(androidx.work.ListenableWorker.Result.success(), worker.doWork())
        }
        val db = PrivatePhotosDatabase.getInstance(context)
        val paused = InstallationEntity(
            installationId = UUID.randomUUID().toString(), endpointHost = "localhost:8443",
            controlEpoch = 1L, activationState = BackupEngine.STATE_PAUSED,
            encryptedSecretB64 = "test", secretIvB64 = "test", lastContactResult = "Paired",
            lastContactAtMs = null, lastConfirmedSuccessAtMs = null,
            serverReason = "ok", recoveryEpoch = "epoch", completedCount = 0,
        )
        db.installationDao().upsert(paused)
        runDaily()
        assertTrue(wm.getWorkInfosForUniqueWork(AndroidWorkScheduler.UNIQUE_SCAN_WORK).get().isEmpty())
        db.installationDao().upsert(paused.copy(activationState = BackupEngine.STATE_ENABLED, controlEpoch = 2L))
        runDaily()
        assertEquals(1, wm.getWorkInfosForUniqueWork(AndroidWorkScheduler.UNIQUE_SCAN_WORK).get().size)
        assertEquals(id, daily().id)
        assertEquals(2, daily().generation)
        assertEquals(nextDailySync(ZonedDateTime.now()).toInstant().toEpochMilli(), daily().nextScheduleTimeMillis)
    }

    @Test
    fun schedulesDaily24hSyncAndSilentWork() {
        val scheduler = AndroidWorkScheduler(context)
        val wm = WorkManager.getInstance(context)

        wm.enqueueUniquePeriodicWork(
            AndroidWorkScheduler.LEGACY_DAILY_WORK, ExistingPeriodicWorkPolicy.KEEP,
            scheduler.dailyRequest().build(),
        )
        scheduler.scheduleDailyPeriodicSync()
        scheduler.scheduleDailyPeriodicSync()
        assertEquals(WorkInfo.State.CANCELLED,
            wm.getWorkInfosForUniqueWork(AndroidWorkScheduler.LEGACY_DAILY_WORK).get().single().state)
        val dailyInfos = wm.getWorkInfosForUniqueWork(AndroidWorkScheduler.UNIQUE_DAILY_WORK).get()
        assertEquals(1, dailyInfos.size)
        val daily = dailyInfos.first()
        assertEquals(WorkInfo.State.ENQUEUED, daily.state)
        assertEquals(
            TimeUnit.HOURS.toMillis(24),
            daily.periodicityInfo?.repeatIntervalMillis,
        )
        assertEquals(nextDailySync(ZonedDateTime.now()).toInstant().toEpochMilli(), daily.nextScheduleTimeMillis)
        assertEquals(NetworkType.NOT_REQUIRED, daily.constraints.requiredNetworkType)
        assertTrue(daily.constraints.requiresBatteryNotLow())

        scheduler.scheduleUploadSlice(delayMs = 3_600_000L)
        val uploadInfos = wm.getWorkInfosForUniqueWork(AndroidWorkScheduler.UNIQUE_UPLOAD_WORK).get()
        assertEquals(1, uploadInfos.size)
        assertEquals(NetworkType.CONNECTED, uploadInfos.first().constraints.requiredNetworkType)
        assertTrue(uploadInfos.first().constraints.requiresBatteryNotLow())
        assertEquals(WorkInfo.State.ENQUEUED, uploadInfos.first().state)

        scheduler.scheduleUploadSlice()
        val keptUploads = wm.getWorkInfosForUniqueWork(AndroidWorkScheduler.UNIQUE_UPLOAD_WORK).get()
        assertEquals(listOf(uploadInfos.single().id), keptUploads.map { it.id })

        scheduler.cancelAll()
        assertEquals(
            WorkInfo.State.CANCELLED,
            wm.getWorkInfosForUniqueWork(AndroidWorkScheduler.UNIQUE_DAILY_WORK).get().first().state,
        )
        assertEquals(
            WorkInfo.State.CANCELLED,
            wm.getWorkInfosForUniqueWork(AndroidWorkScheduler.UNIQUE_UPLOAD_WORK).get().first().state,
        )

        scheduler.scheduleInitialCatchUp(forceFullReconciliation = true)
        var scanState = wm.getWorkInfosForUniqueWork(AndroidWorkScheduler.UNIQUE_SCAN_WORK).get().first().state
        var spins = 0
        while (!scanState.isFinished && spins < 200) {
            Thread.sleep(15)
            shadowOf(Looper.getMainLooper()).idle()
            scanState = wm.getWorkInfosForUniqueWork(AndroidWorkScheduler.UNIQUE_SCAN_WORK).get().first().state
            spins += 1
        }
        val scanInfos = wm.getWorkInfosForUniqueWork(AndroidWorkScheduler.UNIQUE_SCAN_WORK).get()
        assertEquals(1, scanInfos.size)
        assertEquals(NetworkType.NOT_REQUIRED, scanInfos.first().constraints.requiredNetworkType)
        assertEquals(WorkInfo.State.SUCCEEDED, scanInfos.first().state)

        shadowOf(Looper.getMainLooper()).idle()

        // Zero routine notifications posted
        val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        assertEquals(0, shadowOf(nm).allNotifications.size)
    }

    @Test
    fun engineWiresSchedulerAndObserver() = runTest {
        val db = Room.inMemoryDatabaseBuilder(context, PrivatePhotosDatabase::class.java)
            .allowMainThreadQueries().build()
        try {
            val secretStore = SecretStore(InMemoryAesGcmCipher())
            val enc = secretStore.encryptSecret(ByteArray(32) { 1 })
            db.installationDao().upsert(
                InstallationEntity(
                    id = 1,
                    installationId = UUID.randomUUID().toString(),
                    endpointHost = "photos.tailnet.ts.net:8443",
                    controlEpoch = 1L,
                    activationState = "disabled",
                    encryptedSecretB64 = enc.ciphertextB64,
                    secretIvB64 = enc.ivB64,
                    lastContactResult = "Paired",
                    lastContactAtMs = 1000L,
                    lastConfirmedSuccessAtMs = null,
                    serverReason = "ok",
                    recoveryEpoch = UUID.randomUUID().toString(),
                    completedCount = 0,
                ),
            )
            shadowOf(context).grantPermissions(
                Manifest.permission.READ_MEDIA_IMAGES,
                Manifest.permission.ACCESS_MEDIA_LOCATION,
            )

            val recorder = RecordingWorkScheduler()
            val engine = BackupEngine(
                context = context,
                db = db,
                secretStore = secretStore,
                sdkIntProvider = { 34 },
                workScheduler = recorder,
            )

            // Changing permission while disabled must NOT schedule scan
            engine.onPermissionResult()
            assertEquals(0, recorder.catchUpCalls)

            // Enable -> daily + initial catch-up scan
            engine.enable()
            assertEquals(1, recorder.dailyCalls)
            assertEquals(1, recorder.catchUpCalls)
            assertTrue(recorder.lastCatchUpForceFull)

            // Permission change while enabled -> reconciliation scan
            engine.onPermissionResult()
            assertEquals(2, recorder.catchUpCalls)

            // Pause -> cancels all scheduled work
            engine.pause()
            assertEquals(1, recorder.cancelCalls)

            // Lifecycle observer ignores changes when paused, scans locally when enabled (zero upload enqueue)
            var localScans = 0
            val scanLatch = java.util.concurrent.CountDownLatch(1)
            val observer = MediaContentObserver(
                handler = Handler(Looper.getMainLooper()),
                debounceMs = 0L,
                dispatcher = Dispatchers.Unconfined,
                isEnabledAndGranted = {
                    val inst = db.installationDao().get()
                    inst?.activationState == BackupEngine.STATE_ENABLED
                },
                onLocalRescanNeeded = {
                    localScans += 1
                    scanLatch.countDown()
                },
            )
            observer.onChange(false)
            shadowOf(Looper.getMainLooper()).runToEndOfTasks()
            Thread.sleep(50)
            assertEquals(0, localScans)

            engine.resume()
            assertEquals(3, recorder.dailyCalls)
            observer.onChange(false)
            shadowOf(Looper.getMainLooper()).runToEndOfTasks()
            assertTrue(scanLatch.await(3, TimeUnit.SECONDS))
            assertEquals(1, localScans)
            // ContentObserver never schedules extra uploads directly
            assertEquals(0, recorder.uploadDelays.size)

            engine.disable()
            assertEquals(2, recorder.cancelCalls)

            // Worker constructs dependencies purely from Application context without JS and stays silent
            val worker = TestListenableWorkerBuilder<ScanWorker>(context).build()
            val workerRes = worker.doWork()
            assertEquals(androidx.work.ListenableWorker.Result.success(), workerRes)
            val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            assertEquals(0, shadowOf(nm).allNotifications.size)
        } finally {
            db.close()
        }
    }
}
