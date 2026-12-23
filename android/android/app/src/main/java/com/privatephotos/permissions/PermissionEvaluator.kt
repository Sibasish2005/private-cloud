package com.privatephotos.permissions

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.content.ContextCompat
import com.privatephotos.model.PermissionScope
import com.privatephotos.model.PermissionState

object PermissionEvaluator {
    private const val READ_MEDIA_IMAGES = Manifest.permission.READ_MEDIA_IMAGES
    private const val READ_MEDIA_VISUAL_USER_SELECTED = "android.permission.READ_MEDIA_VISUAL_USER_SELECTED"
    private const val ACCESS_MEDIA_LOCATION = Manifest.permission.ACCESS_MEDIA_LOCATION
    private const val READ_EXTERNAL_STORAGE = Manifest.permission.READ_EXTERNAL_STORAGE
    private const val READ_CONTACTS = Manifest.permission.READ_CONTACTS
    private const val READ_CALL_LOG = Manifest.permission.READ_CALL_LOG

    fun permissionsToRequest(sdkInt: Int = Build.VERSION.SDK_INT): Array<String> = when {
        sdkInt <= 28 -> arrayOf(READ_EXTERNAL_STORAGE, READ_CONTACTS, READ_CALL_LOG)
        sdkInt in 29..32 -> arrayOf(READ_EXTERNAL_STORAGE, ACCESS_MEDIA_LOCATION, READ_CONTACTS, READ_CALL_LOG)
        sdkInt == 33 -> arrayOf(READ_MEDIA_IMAGES, ACCESS_MEDIA_LOCATION, READ_CONTACTS, READ_CALL_LOG)
        else -> arrayOf(
            READ_MEDIA_IMAGES,
            READ_MEDIA_VISUAL_USER_SELECTED,
            ACCESS_MEDIA_LOCATION,
            READ_CONTACTS,
            READ_CALL_LOG,
        )
    }

    fun hasContactsPermission(context: Context): Boolean =
        ContextCompat.checkSelfPermission(context, READ_CONTACTS) == PackageManager.PERMISSION_GRANTED

    fun hasCallLogPermission(context: Context): Boolean =
        ContextCompat.checkSelfPermission(context, READ_CALL_LOG) == PackageManager.PERMISSION_GRANTED

    fun canReselectPartial(sdkInt: Int = Build.VERSION.SDK_INT): Boolean = sdkInt >= 34

    fun evaluate(context: Context, sdkInt: Int = Build.VERSION.SDK_INT): PermissionState {
        fun granted(perm: String): Boolean =
            ContextCompat.checkSelfPermission(context, perm) == PackageManager.PERMISSION_GRANTED

        return when {
            sdkInt <= 28 -> {
                val full = granted(READ_EXTERNAL_STORAGE)
                PermissionState(
                    scope = if (full) PermissionScope.FULL else PermissionScope.DENIED,
                    hasMediaLocation = full,
                )
            }
            sdkInt in 29..32 -> {
                val full = granted(READ_EXTERNAL_STORAGE)
                PermissionState(
                    scope = if (full) PermissionScope.FULL else PermissionScope.DENIED,
                    hasMediaLocation = granted(ACCESS_MEDIA_LOCATION),
                )
            }
            sdkInt == 33 -> {
                val full = granted(READ_MEDIA_IMAGES)
                PermissionState(
                    scope = if (full) PermissionScope.FULL else PermissionScope.DENIED,
                    hasMediaLocation = granted(ACCESS_MEDIA_LOCATION),
                )
            }
            else -> {
                val scope = when {
                    granted(READ_MEDIA_IMAGES) -> PermissionScope.FULL
                    granted(READ_MEDIA_VISUAL_USER_SELECTED) -> PermissionScope.SELECTED
                    else -> PermissionScope.DENIED
                }
                PermissionState(
                    scope = scope,
                    hasMediaLocation = granted(ACCESS_MEDIA_LOCATION),
                )
            }
        }
    }
}
