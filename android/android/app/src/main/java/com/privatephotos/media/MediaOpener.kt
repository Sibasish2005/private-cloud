package com.privatephotos.media

import android.content.ContentUris
import android.content.Context
import android.net.Uri
import android.os.Build
import android.provider.MediaStore
import com.privatephotos.model.PermissionScope
import com.privatephotos.permissions.PermissionEvaluator
import java.io.IOException
import java.io.InputStream

sealed class OriginalOpenResult {
    data class Opened(val openStream: () -> InputStream) : OriginalOpenResult()
    data class Unavailable(val errorCode: String, val reason: String) : OriginalOpenResult()
}

interface MediaOpener {
    fun openOriginal(volumeName: String, mediaId: Long): OriginalOpenResult
}

class AndroidMediaOpener(
    private val context: Context,
    private val sdkIntProvider: () -> Int = { Build.VERSION.SDK_INT },
) : MediaOpener {

    override fun openOriginal(volumeName: String, mediaId: Long): OriginalOpenResult {
        val sdkInt = sdkIntProvider()
        val perm = PermissionEvaluator.evaluate(context, sdkInt)
        if (perm.scope == PermissionScope.DENIED) {
            return OriginalOpenResult.Unavailable("permission", "Photo permission is denied")
        }
        if (sdkInt >= 29 && !perm.hasMediaLocation) {
            return OriginalOpenResult.Unavailable(
                "original_unavailable",
                "ACCESS_MEDIA_LOCATION is required so original EXIF bytes are not redacted",
            )
        }

        val baseUri = MediaStore.Images.Media.getContentUri(volumeName)
        val itemUri = ContentUris.withAppendedId(baseUri, mediaId)
        val targetUri: Uri = if (sdkInt >= 29) {
            try {
                MediaStore.setRequireOriginal(itemUri)
            } catch (_: UnsupportedOperationException) {
                return OriginalOpenResult.Unavailable(
                    "original_unavailable",
                    "Platform cannot supply an unredacted original for this item",
                )
            } catch (_: SecurityException) {
                return OriginalOpenResult.Unavailable(
                    "original_unavailable",
                    "Original unredacted access was denied",
                )
            }
        } else {
            itemUri
        }

        return OriginalOpenResult.Opened {
            val currentPerm = PermissionEvaluator.evaluate(context, sdkInt)
            if (currentPerm.scope == PermissionScope.DENIED) {
                throw SecurityException("Photo permission revoked before opening stream")
            }
            if (sdkInt >= 29 && !currentPerm.hasMediaLocation) {
                throw SecurityException("Media location permission revoked before opening original")
            }
            context.contentResolver.openInputStream(targetUri)
                ?: throw IOException("ContentResolver returned null InputStream for $targetUri")
        }
    }
}
