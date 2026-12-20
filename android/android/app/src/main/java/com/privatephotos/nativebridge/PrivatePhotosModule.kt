package com.privatephotos.nativebridge

import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import com.facebook.react.bridge.Arguments
import com.facebook.react.bridge.Promise
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.bridge.WritableMap
import com.facebook.react.modules.core.PermissionAwareActivity
import com.facebook.react.modules.core.PermissionListener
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

class PrivatePhotosModule(
    reactContext: ReactApplicationContext,
) : NativePrivatePhotosSpec(reactContext), PermissionListener {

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

    init {
        mediaObserver.register(appContext)
        scope.launch {
            engine.observeStatus().collect { snapshot ->
                emitOnStatusChanged(snapshot.toWritableMap())
            }
        }
    }

    override fun invalidate() {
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

    companion object {
        private const val PERMISSION_REQUEST_CODE = 4201
    }
}
