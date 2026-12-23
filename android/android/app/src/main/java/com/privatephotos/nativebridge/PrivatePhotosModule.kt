package com.privatephotos.nativebridge

import android.app.Activity
import android.content.Intent
import android.media.AudioAttributes
import android.media.MediaMetadataRetriever
import android.media.MediaPlayer
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.OpenableColumns
import android.provider.Settings
import com.facebook.react.bridge.ActivityEventListener
import com.facebook.react.bridge.Arguments
import com.facebook.react.bridge.Promise
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.bridge.WritableMap
import com.facebook.react.modules.core.PermissionAwareActivity
import com.facebook.react.modules.core.PermissionListener
import com.privatephotos.R
import com.privatephotos.engine.BackupEngine
import com.privatephotos.media.MediaStoreScanner
import com.privatephotos.model.DeviceStatusSnapshot
import com.privatephotos.model.PermissionScope
import com.privatephotos.permissions.PermissionEvaluator
import com.privatephotos.security.SecretStore
import com.privatephotos.storage.PrivatePhotosDatabase
import com.privatephotos.worker.AndroidWorkScheduler
import com.privatephotos.worker.MediaContentObserver
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull
import kotlin.coroutines.resume

class PrivatePhotosModule(
    reactContext: ReactApplicationContext,
) : NativePrivatePhotosSpec(reactContext), PermissionListener, ActivityEventListener {

    private val appContext = reactContext.applicationContext
    private val db = PrivatePhotosDatabase.getInstance(appContext)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val engine = BackupEngine(
        context = appContext,
        db = db,
        secretStore = SecretStore(),
        workScheduler = AndroidWorkScheduler(appContext),
        sendReportOnControlChange = true,
    )
    private val scanner = MediaStoreScanner(appContext, db)
    private val mediaObserver = MediaContentObserver(
        handler = Handler(Looper.getMainLooper()),
        isEnabledAndGranted = {
            val install = db.installationDao().get()
            install?.activationState == BackupEngine.STATE_ENABLED &&
                PermissionEvaluator.evaluate(appContext).scope != PermissionScope.DENIED
        },
        onLocalRescanNeeded = {
            scanner.scan(forceFullReconciliation = false)
        },
    )

    private var pendingPermissionPromise: Promise? = null
    private var pendingAudioPickPromise: Promise? = null
    private var mediaPlayer: MediaPlayer? = null
    private var audioCompleted: Boolean = false

    init {
        reactContext.addActivityEventListener(this)
        mediaObserver.register(appContext)
        scope.launch {
            engine.observeStatus().collect { snapshot ->
                emitOnStatusChanged(snapshot.toWritableMap())
            }
        }
    }

    override fun invalidate() {
        reactApplicationContext.removeActivityEventListener(this)
        releaseMediaPlayer()
        mediaObserver.unregister(appContext)
        scope.cancel()
        super.invalidate()
    }

    override fun pair(endpointHost: String, inviteSecret: String, displayName: String, promise: Promise) {
        scope.launch {
            try {
                val snap = engine.pair(endpointHost, inviteSecret, displayName)
                promise.resolve(snap.toWritableMap())
            } catch (ex: Exception) {
                promise.reject("PAIR_FAILED", ex.message ?: "Pairing failed", ex)
            }
        }
    }

    override fun requestPermission(promise: Promise) {
        launchPermissionPrompt(promise)
    }

    override fun reselect(promise: Promise) {
        launchPermissionPrompt(promise)
    }

    private fun launchPermissionPrompt(promise: Promise) {
        val activity = reactApplicationContext.currentActivity
        if (activity !is PermissionAwareActivity) {
            promise.reject("NO_ACTIVITY", "Current activity cannot request permissions")
            return
        }
        if (pendingPermissionPromise != null) {
            promise.reject("PERMISSION_IN_FLIGHT", "Permission request already in progress")
            return
        }
        pendingPermissionPromise = promise
        val perms = PermissionEvaluator.permissionsToRequest()
        activity.requestPermissions(perms, PERMISSION_REQUEST_CODE, this)
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<String>,
        grantResults: IntArray,
    ): Boolean {
        if (requestCode != PERMISSION_REQUEST_CODE) {
            return false
        }
        val promise = pendingPermissionPromise
        pendingPermissionPromise = null
        scope.launch {
            try {
                val snap = engine.onPermissionResult()
                promise?.resolve(snap.toWritableMap())
            } catch (ex: Exception) {
                promise?.reject("STATUS_ERROR", ex.message, ex)
            }
        }
        return true
    }

    override fun openAppSettings(promise: Promise) {
        try {
            val intent = Intent(
                Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                Uri.fromParts("package", reactApplicationContext.packageName, null),
            ).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            reactApplicationContext.startActivity(intent)
            promise.resolve(true)
        } catch (ex: Exception) {
            promise.reject("SETTINGS_ERROR", ex.message, ex)
        }
    }

    override fun enable(promise: Promise) {
        scope.launch {
            try {
                promise.resolve(engine.enable().toWritableMap())
            } catch (ex: Exception) {
                promise.reject("ENABLE_FAILED", ex.message, ex)
            }
        }
    }

    override fun pause(promise: Promise) {
        scope.launch {
            try {
                promise.resolve(engine.pause().toWritableMap())
            } catch (ex: Exception) {
                promise.reject("PAUSE_FAILED", ex.message, ex)
            }
        }
    }

    override fun resume(promise: Promise) {
        scope.launch {
            try {
                promise.resolve(engine.resume().toWritableMap())
            } catch (ex: Exception) {
                promise.reject("RESUME_FAILED", ex.message, ex)
            }
        }
    }

    override fun disable(promise: Promise) {
        scope.launch {
            try {
                promise.resolve(engine.disable().toWritableMap())
            } catch (ex: Exception) {
                promise.reject("DISABLE_FAILED", ex.message, ex)
            }
        }
    }

    override fun readStatus(promise: Promise) {
        scope.launch {
            try {
                engine.notifyPermissionChanged()
                val snap = engine.refreshStatus()
                promise.resolve(snap.toWritableMap())
            } catch (ex: Exception) {
                promise.reject("READ_STATUS_FAILED", ex.message, ex)
            }
        }
    }

    private fun DeviceStatusSnapshot.toWritableMap(): WritableMap = Arguments.createMap().apply {
        putString("appName", appName)
        putString("destinationHost", destinationHost)
        putBoolean("isPaired", isPaired)
        putString("installationId", installationId)
        putString("permissionScope", permissionScope.wireName)
        putBoolean("hasMediaLocation", hasMediaLocation)
        putBoolean("allPermissionsGranted", allPermissionsGranted)
        putString("controlState", controlState.wireName)
        putBoolean("backupEnabled", backupEnabled)
        putInt("pendingCount", pendingCount)
        putInt("completedCount", completedCount)
        putInt("blockedCount", blockedCount)
        putInt("unsupportedCount", unsupportedCount)
        putString("lastConnectionResult", lastConnectionResult)
        putString("lastConnectionAt", lastConnectionAt)
        putString("lastConfirmedBackupAt", lastConfirmedBackupAt)
        putString("serverReason", serverReason)
        putString("recoveryEpoch", recoveryEpoch)
    }

    override fun playBuiltInAudio(resourceName: String, promise: Promise) {
        scope.launch {
            try {
                val resId = when (resourceName) {
                    "song_aaj_ibaadat" -> R.raw.song_aaj_ibaadat
                    "song_ishq_mubarak" -> R.raw.song_ishq_mubarak
                    "song_dhun" -> R.raw.song_dhun
                    else -> 0
                }
                if (resId == 0) {
                    promise.reject("AUDIO_NOT_FOUND", "Built-in audio '$resourceName' not found")
                    return@launch
                }
                releaseMediaPlayer()
                val afd = appContext.resources.openRawResourceFd(resId)
                val player = MediaPlayer().apply {
                    setAudioAttributes(
                        AudioAttributes.Builder()
                            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .build(),
                    )
                    setDataSource(afd.fileDescriptor, afd.startOffset, afd.length)
                    afd.close()
                    prepare()
                    setOnCompletionListener { audioCompleted = true }
                    start()
                }
                audioCompleted = false
                mediaPlayer = player
                promise.resolve(buildAudioStateMap())
            } catch (ex: Exception) {
                promise.reject("AUDIO_PLAY_FAILED", ex.message ?: "Unable to play audio", ex)
            }
        }
    }

    override fun playAudioUri(uri: String, promise: Promise) {
        scope.launch {
            try {
                val parsed = Uri.parse(uri)
                releaseMediaPlayer()
                val player = MediaPlayer().apply {
                    setAudioAttributes(
                        AudioAttributes.Builder()
                            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .build(),
                    )
                    setDataSource(appContext, parsed)
                    prepare()
                    setOnCompletionListener { audioCompleted = true }
                    start()
                }
                audioCompleted = false
                mediaPlayer = player
                promise.resolve(buildAudioStateMap())
            } catch (ex: Exception) {
                promise.reject("AUDIO_PLAY_FAILED", ex.message ?: "Unable to play selected audio", ex)
            }
        }
    }

    override fun toggleAudioPlayPause(promise: Promise) {
        scope.launch {
            try {
                val player = mediaPlayer
                if (player == null) {
                    promise.resolve(buildAudioStateMap())
                    return@launch
                }
                if (player.isPlaying) {
                    player.pause()
                } else {
                    audioCompleted = false
                    player.start()
                }
                promise.resolve(buildAudioStateMap())
            } catch (ex: Exception) {
                promise.reject("AUDIO_TOGGLE_FAILED", ex.message, ex)
            }
        }
    }

    override fun getAudioState(promise: Promise) {
        scope.launch {
            promise.resolve(buildAudioStateMap())
        }
    }

    override fun seekAudio(positionMs: Double, promise: Promise) {
        scope.launch {
            try {
                val player = mediaPlayer
                if (player == null) {
                    promise.resolve(buildAudioStateMap())
                    return@launch
                }
                val dur = player.duration.coerceAtLeast(0)
                val target = positionMs.toInt().coerceIn(0, dur)
                withTimeoutOrNull(400L) {
                    suspendCancellableCoroutine<Unit> { cont ->
                        player.setOnSeekCompleteListener {
                            player.setOnSeekCompleteListener(null)
                            if (cont.isActive) {
                                cont.resume(Unit)
                            }
                        }
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                            player.seekTo(target.toLong(), MediaPlayer.SEEK_CLOSEST)
                        } else {
                            player.seekTo(target)
                        }
                    }
                }
                audioCompleted = false
                val map = buildAudioStateMap()
                if (map.getInt("positionMs") == 0 && target > 0) {
                    map.putInt("positionMs", target)
                }
                promise.resolve(map)
            } catch (ex: Exception) {
                promise.reject("AUDIO_SEEK_FAILED", ex.message, ex)
            }
        }
    }

    override fun pickAudioFromStorage(promise: Promise) {
        val activity = reactApplicationContext.currentActivity
        if (activity == null) {
            promise.reject("NO_ACTIVITY", "Current activity unavailable")
            return
        }
        pendingAudioPickPromise?.reject("CANCELLED", "Superseded by another audio picker request")
        pendingAudioPickPromise = promise
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "audio/*"
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
        }
        activity.startActivityForResult(intent, PICK_AUDIO_REQUEST_CODE)
    }

    override fun onActivityResult(
        activity: Activity,
        requestCode: Int,
        resultCode: Int,
        data: Intent?,
    ) {
        if (requestCode != PICK_AUDIO_REQUEST_CODE) return
        val promise = pendingAudioPickPromise ?: return
        pendingAudioPickPromise = null
        if (resultCode != Activity.RESULT_OK || data?.data == null) {
            promise.resolve(null)
            return
        }
        val uri = data.data!!
        try {
            val takeFlags = data.flags and Intent.FLAG_GRANT_READ_URI_PERMISSION
            if (takeFlags != 0) {
                appContext.contentResolver.takePersistableUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
        } catch (_: Exception) {
        }
        var title = "Imported Audio"
        try {
            appContext.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
                ?.use { cursor ->
                    if (cursor.moveToFirst()) {
                        val rawName = cursor.getString(0)?.trim()
                        if (!rawName.isNullOrEmpty()) {
                            title = rawName.substringBeforeLast('.')
                        }
                    }
                }
        } catch (_: Exception) {
        }
        var durationMs = 0
        try {
            val retriever = MediaMetadataRetriever()
            retriever.setDataSource(appContext, uri)
            val durStr = retriever.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION)
            durationMs = durStr?.toIntOrNull()?.coerceAtLeast(0) ?: 0
            retriever.release()
        } catch (_: Exception) {
        }
        val result = Arguments.createMap().apply {
            putString("uri", uri.toString())
            putString("title", title)
            putInt("durationMs", durationMs)
        }
        promise.resolve(result)
    }

    override fun onNewIntent(intent: Intent) = Unit

    private fun releaseMediaPlayer() {
        try {
            mediaPlayer?.stop()
        } catch (_: Exception) {
        }
        try {
            mediaPlayer?.release()
        } catch (_: Exception) {
        }
        mediaPlayer = null
        audioCompleted = false
    }

    private fun buildAudioStateMap(): WritableMap {
        val player = mediaPlayer
        val playing = try {
            player?.isPlaying == true
        } catch (_: Exception) {
            false
        }
        val pos = try {
            player?.currentPosition?.coerceAtLeast(0) ?: 0
        } catch (_: Exception) {
            0
        }
        val dur = try {
            player?.duration?.coerceAtLeast(0) ?: 0
        } catch (_: Exception) {
            0
        }
        return Arguments.createMap().apply {
            putBoolean("isPlaying", playing)
            putInt("positionMs", pos)
            putInt("durationMs", dur)
            putBoolean("completed", audioCompleted)
        }
    }

    companion object {
        private const val PERMISSION_REQUEST_CODE = 4201
        private const val PICK_AUDIO_REQUEST_CODE = 4202
    }
}
