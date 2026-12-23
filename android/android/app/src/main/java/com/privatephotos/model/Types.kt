package com.privatephotos.model

enum class PermissionScope(val wireName: String) {
    DENIED("denied"),
    SELECTED("selected"),
    FULL("full"),
}

enum class BackupControlState(val wireName: String) {
    UNPAIRED("unpaired"),
    DISABLED("disabled"),
    ENABLED("enabled"),
    PAUSED("paused"),
    PERMISSION_BLOCKED("permission_blocked"),
    CAPACITY_HOLD("capacity_hold"),
}

data class PermissionState(
    val scope: PermissionScope,
    val hasMediaLocation: Boolean,
)

data class DeviceStatusSnapshot(
    val appName: String,
    val destinationHost: String,
    val isPaired: Boolean,
    val installationId: String,
    val permissionScope: PermissionScope,
    val hasMediaLocation: Boolean,
    val allPermissionsGranted: Boolean = false,
    val controlState: BackupControlState,
    val backupEnabled: Boolean,
    val pendingCount: Int,
    val completedCount: Int,
    val blockedCount: Int,
    val unsupportedCount: Int,
    val lastConnectionResult: String,
    val lastConnectionAt: String,
    val lastConfirmedBackupAt: String,
    val serverReason: String,
    val recoveryEpoch: String,
)
