package com.privatephotos.media

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Matrix
import android.media.ExifInterface
import android.os.Build
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.InputStream
import java.security.MessageDigest

data class PreparedUpload(
    val tempFile: File?,
    val filename: String,
    val mimeType: String,
    val sizeBytes: Long,
    val sha256Hex: String,
    val openStream: () -> InputStream,
) {
    fun cleanup() {
        tempFile?.delete()
    }
}

interface UploadMediaPreparer {
    fun prepare(
        filename: String,
        mimeType: String,
        openOriginal: () -> InputStream,
    ): PreparedUpload?
}

object PassThroughUploadPreparer : UploadMediaPreparer {
    override fun prepare(
        filename: String,
        mimeType: String,
        openOriginal: () -> InputStream,
    ): PreparedUpload? = null
}

class AndroidWebpPreparer(
    private val cacheDir: File,
    private val quality: Int = 85,
) : UploadMediaPreparer {

    override fun prepare(
        filename: String,
        mimeType: String,
        openOriginal: () -> InputStream,
    ): PreparedUpload? {
        if (mimeType.equals("image/webp", ignoreCase = true)) {
            return null
        }

        val orientation = runCatching {
            openOriginal().use { stream ->
                ExifInterface(stream).getAttributeInt(
                    ExifInterface.TAG_ORIENTATION,
                    ExifInterface.ORIENTATION_NORMAL,
                )
            }
        }.getOrDefault(ExifInterface.ORIENTATION_NORMAL)

        val decoded = runCatching {
            openOriginal().use { stream -> BitmapFactory.decodeStream(stream) }
        }.getOrNull() ?: return null

        val oriented = applyExifOrientation(decoded, orientation)
        if (oriented !== decoded) {
            decoded.recycle()
        }

        if (!cacheDir.exists()) {
            cacheDir.mkdirs()
        }
        val outFile = File.createTempFile("upload_webp_", ".webp", cacheDir)
        return try {
            @Suppress("DEPRECATION")
            val format = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                Bitmap.CompressFormat.WEBP_LOSSY
            } else {
                Bitmap.CompressFormat.WEBP
            }
            FileOutputStream(outFile).use { fos ->
                if (!oriented.compress(format, quality, fos)) {
                    outFile.delete()
                    return null
                }
            }

            val digest = MessageDigest.getInstance("SHA-256")
            val buf = ByteArray(65_536)
            var totalBytes = 0L
            FileInputStream(outFile).use { fis ->
                while (true) {
                    val read = fis.read(buf)
                    if (read < 0) break
                    if (read == 0) continue
                    totalBytes += read
                    digest.update(buf, 0, read)
                }
            }
            if (totalBytes <= 0L) {
                outFile.delete()
                return null
            }
            val shaHex = digest.digest().joinToString("") { "%02x".format(it) }
            PreparedUpload(
                tempFile = outFile,
                filename = replaceExtensionWithWebp(filename),
                mimeType = "image/webp",
                sizeBytes = totalBytes,
                sha256Hex = shaHex,
                openStream = { FileInputStream(outFile) },
            )
        } catch (ex: Exception) {
            outFile.delete()
            throw ex
        } finally {
            oriented.recycle()
        }
    }

    companion object {
        fun replaceExtensionWithWebp(filename: String): String {
            val dot = filename.lastIndexOf('.')
            val base = if (dot > 0) filename.substring(0, dot) else filename
            val candidate = "$base.webp"
            return if (candidate.length <= 255) candidate else candidate.take(250) + ".webp"
        }

        private fun applyExifOrientation(bitmap: Bitmap, orientation: Int): Bitmap {
            val matrix = Matrix()
            when (orientation) {
                ExifInterface.ORIENTATION_FLIP_HORIZONTAL -> matrix.setScale(-1f, 1f)
                ExifInterface.ORIENTATION_ROTATE_180 -> matrix.setRotate(180f)
                ExifInterface.ORIENTATION_FLIP_VERTICAL -> {
                    matrix.setRotate(180f)
                    matrix.postScale(-1f, 1f)
                }
                ExifInterface.ORIENTATION_TRANSPOSE -> {
                    matrix.setRotate(90f)
                    matrix.postScale(-1f, 1f)
                }
                ExifInterface.ORIENTATION_ROTATE_90 -> matrix.setRotate(90f)
                ExifInterface.ORIENTATION_TRANSVERSE -> {
                    matrix.setRotate(-90f)
                    matrix.postScale(-1f, 1f)
                }
                ExifInterface.ORIENTATION_ROTATE_270 -> matrix.setRotate(-90f)
                else -> return bitmap
            }
            return Bitmap.createBitmap(bitmap, 0, 0, bitmap.width, bitmap.height, matrix, true)
        }
    }
}
