package com.privatephotos.media

import android.content.ContentResolver
import android.content.Context
import android.database.Cursor
import android.os.Build
import android.os.Bundle
import android.provider.MediaStore
import java.io.IOException

class MediaStoreQueryException(cause: Throwable? = null) : IOException("MediaStore is unavailable", cause)

data class MediaRow(
    val volumeName: String,
    val mediaId: Long,
    val displayName: String?,
    val relativePath: String?,
    val bucketDisplayName: String?,
    val sizeBytes: Long,
    val dateModifiedSec: Long,
    val dateTakenMs: Long?,
    val mimeType: String?,
    val generationModified: Long?,
)

data class VolumeVersionSnapshot(
    val volumeName: String,
    val providerVersion: String,
    val currentGeneration: Long?,
)

interface MediaStoreClient {
    fun listActiveVolumes(): List<String>
    fun readVolumeSnapshot(volumeName: String): VolumeVersionSnapshot?
    fun queryIncrementalPage(
        volumeName: String,
        afterGeneration: Long,
        upToGeneration: Long,
        afterMediaId: Long,
        limit: Int,
    ): List<MediaRow>

    fun queryFullPage(volumeName: String, afterMediaId: Long, limit: Int): List<MediaRow>
    fun querySingleRow(volumeName: String, mediaId: Long): MediaRow?
}

class AndroidMediaStoreClient(
    private val context: Context,
    private val sdkIntProvider: () -> Int = { Build.VERSION.SDK_INT },
) : MediaStoreClient {

    override fun listActiveVolumes(): List<String> {
        val sdkInt = sdkIntProvider()
        return if (sdkInt >= 29) {
            try {
                MediaStore.getExternalVolumeNames(context).sorted()
            } catch (ex: RuntimeException) {
                throw MediaStoreQueryException(ex)
            }
        } else {
            listOf(MediaStore.VOLUME_EXTERNAL)
        }
    }

    override fun readVolumeSnapshot(volumeName: String): VolumeVersionSnapshot? {
        val sdkInt = sdkIntProvider()
        return try {
            when {
                sdkInt >= 30 -> VolumeVersionSnapshot(
                    volumeName = volumeName,
                    providerVersion = MediaStore.getVersion(context, volumeName),
                    currentGeneration = MediaStore.getGeneration(context, volumeName),
                )
                sdkInt == 29 -> VolumeVersionSnapshot(
                    volumeName = volumeName,
                    providerVersion = MediaStore.getVersion(context, volumeName),
                    currentGeneration = null,
                )
                else -> VolumeVersionSnapshot(
                    volumeName = volumeName,
                    providerVersion = MediaStore.getVersion(context) ?: "api28",
                    currentGeneration = null,
                )
            }
        } catch (_: Exception) {
            null
        }
    }

    override fun queryIncrementalPage(
        volumeName: String,
        afterGeneration: Long,
        upToGeneration: Long,
        afterMediaId: Long,
        limit: Int,
    ): List<MediaRow> {
        val sdkInt = sdkIntProvider()
        if (sdkInt < 30) {
            return emptyList()
        }
        val selection =
            "(((${MediaStore.MediaColumns.GENERATION_MODIFIED} > ?) " +
                "OR (${MediaStore.MediaColumns.GENERATION_MODIFIED} = ? AND ${MediaStore.MediaColumns._ID} > ?)) " +
                "AND ${MediaStore.MediaColumns.GENERATION_MODIFIED} <= ?) " +
                "AND ${baseVisibilityPredicate(sdkInt)}"
        val args = arrayOf(
            afterGeneration.toString(),
            afterGeneration.toString(),
            afterMediaId.toString(),
            upToGeneration.toString(),
        )
        val sort = "${MediaStore.MediaColumns.GENERATION_MODIFIED} ASC, ${MediaStore.MediaColumns._ID} ASC"
        return queryVolume(volumeName, sdkInt, selection, args, sort, limit)
    }

    override fun queryFullPage(volumeName: String, afterMediaId: Long, limit: Int): List<MediaRow> {
        val sdkInt = sdkIntProvider()
        val selection = "${MediaStore.MediaColumns._ID} > ? AND ${baseVisibilityPredicate(sdkInt)}"
        val args = arrayOf(afterMediaId.toString())
        val sort = "${MediaStore.MediaColumns._ID} ASC"
        return queryVolume(volumeName, sdkInt, selection, args, sort, limit)
    }

    override fun querySingleRow(volumeName: String, mediaId: Long): MediaRow? {
        val sdkInt = sdkIntProvider()
        val selection = "${MediaStore.MediaColumns._ID} = ? AND ${baseVisibilityPredicate(sdkInt)}"
        val args = arrayOf(mediaId.toString())
        return queryVolume(volumeName, sdkInt, selection, args, "${MediaStore.MediaColumns._ID} ASC", 1).firstOrNull()
    }

    private fun baseVisibilityPredicate(sdkInt: Int): String = buildString {
        append("${MediaStore.MediaColumns.SIZE} > 0")
        if (sdkInt >= 29) {
            append(" AND (${MediaStore.MediaColumns.IS_PENDING} IS NULL OR ${MediaStore.MediaColumns.IS_PENDING} = 0)")
        }
        if (sdkInt >= 30) {
            append(" AND (${MediaStore.MediaColumns.IS_TRASHED} IS NULL OR ${MediaStore.MediaColumns.IS_TRASHED} = 0)")
        }
    }

    private fun projectionFor(sdkInt: Int): Array<String> {
        val cols = mutableListOf(
            MediaStore.MediaColumns._ID,
            MediaStore.MediaColumns.DISPLAY_NAME,
            MediaStore.MediaColumns.SIZE,
            MediaStore.MediaColumns.DATE_MODIFIED,
            MediaStore.Images.ImageColumns.DATE_TAKEN,
            MediaStore.MediaColumns.MIME_TYPE,
            MediaStore.Images.ImageColumns.BUCKET_DISPLAY_NAME,
        )
        if (sdkInt >= 29) {
            cols.add(MediaStore.MediaColumns.RELATIVE_PATH)
        }
        if (sdkInt >= 30) {
            cols.add(MediaStore.MediaColumns.GENERATION_MODIFIED)
        }
        return cols.toTypedArray()
    }

    private fun queryVolume(
        volumeName: String,
        sdkInt: Int,
        selection: String,
        selectionArgs: Array<String>,
        sortOrder: String,
        limit: Int,
    ): List<MediaRow> {
        val uri = MediaStore.Images.Media.getContentUri(volumeName)
        val projection = projectionFor(sdkInt)
        val cursor: Cursor? = try {
            if (sdkInt >= 30) {
                val bundle = Bundle().apply {
                    putString(ContentResolver.QUERY_ARG_SQL_SELECTION, selection)
                    putStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS, selectionArgs)
                    putString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER, sortOrder)
                    putInt(ContentResolver.QUERY_ARG_LIMIT, limit)
                }
                context.contentResolver.query(uri, projection, bundle, null)
            } else {
                context.contentResolver.query(uri, projection, selection, selectionArgs, sortOrder)
            }
        } catch (ex: RuntimeException) {
            throw MediaStoreQueryException(ex)
        }

        try {
            (cursor ?: throw MediaStoreQueryException()).use { c ->
                val rows = ArrayList<MediaRow>(limit.coerceAtMost(200))
                while (rows.size < limit && c.moveToNext()) {
                    val id = c.getNullableLong(MediaStore.MediaColumns._ID) ?: continue
                    rows.add(
                        MediaRow(
                            volumeName = volumeName,
                            mediaId = id,
                            displayName = c.getNullableString(MediaStore.MediaColumns.DISPLAY_NAME),
                            relativePath = if (sdkInt >= 29) c.getNullableString(MediaStore.MediaColumns.RELATIVE_PATH) else null,
                            bucketDisplayName = c.getNullableString(MediaStore.Images.ImageColumns.BUCKET_DISPLAY_NAME),
                            sizeBytes = c.getNullableLong(MediaStore.MediaColumns.SIZE) ?: 0L,
                            dateModifiedSec = c.getNullableLong(MediaStore.MediaColumns.DATE_MODIFIED) ?: 0L,
                            dateTakenMs = c.getNullableLong(MediaStore.Images.ImageColumns.DATE_TAKEN),
                            mimeType = c.getNullableString(MediaStore.MediaColumns.MIME_TYPE),
                            generationModified = if (sdkInt >= 30) c.getNullableLong(MediaStore.MediaColumns.GENERATION_MODIFIED) else null,
                        ),
                    )
                }
                return rows
            }
        } catch (ex: RuntimeException) {
            throw MediaStoreQueryException(ex)
        }
    }

    private fun Cursor.getNullableLong(columnName: String): Long? {
        val idx = getColumnIndex(columnName)
        return if (idx >= 0 && !isNull(idx)) getLong(idx) else null
    }

    private fun Cursor.getNullableString(columnName: String): String? {
        val idx = getColumnIndex(columnName)
        return if (idx >= 0 && !isNull(idx)) getString(idx) else null
    }
}
