package com.privatephotos

import android.Manifest
import android.app.Application
import android.content.ContentProvider
import android.content.ContentValues
import android.database.Cursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import androidx.test.core.app.ApplicationProvider
import com.privatephotos.media.AndroidMediaOpener
import com.privatephotos.media.OriginalOpenResult
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.io.File
import java.security.MessageDigest

class TestExifMediaProvider : ContentProvider() {
    var openFileCalls = 0
    var payloadFile: File? = null

    override fun onCreate(): Boolean = true
    override fun query(uri: Uri, p: Array<out String>?, s: String?, sa: Array<out String>?, so: String?): Cursor? = null
    override fun getType(uri: Uri): String = "image/jpeg"
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = 0
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int = 0

    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor? {
        openFileCalls += 1
        val file = payloadFile ?: return null
        return ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class MediaOpenerExifTest {

    private fun buildSyntheticExifJpeg(): ByteArray {
        // Minimal valid JPEG SOI + APP1 ("Exif\0\0" TIFF orientation marker) + EOI
        return byteArrayOf(
            0xFF.toByte(), 0xD8.toByte(),
            0xFF.toByte(), 0xE1.toByte(), 0x00, 0x16,
            'E'.code.toByte(), 'x'.code.toByte(), 'i'.code.toByte(), 'f'.code.toByte(), 0x00, 0x00,
            'M'.code.toByte(), 'M'.code.toByte(), 0x00, 0x2A, 0x00, 0x00, 0x00, 0x08,
            0x00, 0x00, 0x00, 0x00,
            0xFF.toByte(), 0xD9.toByte(),
        )
    }

    @Test
    fun withheldAccessMediaLocationRefusesRedactedStreamAndOpensZeroBytes() {
        val context = ApplicationProvider.getApplicationContext<Application>()
        val tempFile = File.createTempFile("exif_test_", ".jpg", context.cacheDir)
        val expectedBytes = buildSyntheticExifJpeg()
        tempFile.writeBytes(expectedBytes)

        val provider = Robolectric.setupContentProvider(TestExifMediaProvider::class.java, "media")
        provider.payloadFile = tempFile
        try {
            shadowOf(context).grantPermissions(Manifest.permission.READ_MEDIA_IMAGES)
            shadowOf(context).denyPermissions(Manifest.permission.ACCESS_MEDIA_LOCATION)

            val opener = AndroidMediaOpener(context, sdkIntProvider = { 34 })
            val res = opener.openOriginal("external_primary", 42L)
            assertTrue(res is OriginalOpenResult.Unavailable)
            assertEquals("original_unavailable", (res as OriginalOpenResult.Unavailable).errorCode)
            assertEquals(0, provider.openFileCalls)

            // Grant ACCESS_MEDIA_LOCATION -> preserves EXIF bytes and SHA-256 identically
            shadowOf(context).grantPermissions(Manifest.permission.ACCESS_MEDIA_LOCATION)
            val ok = opener.openOriginal("external_primary", 42L)
            assertTrue(ok is OriginalOpenResult.Opened)
            val readBytes = (ok as OriginalOpenResult.Opened).openStream().use { it.readBytes() }
            assertArrayEquals(expectedBytes, readBytes)
            assertEquals(1, provider.openFileCalls)

            val expectedSha = MessageDigest.getInstance("SHA-256").digest(expectedBytes).toList()
            val actualSha = MessageDigest.getInstance("SHA-256").digest(readBytes).toList()
            assertEquals(expectedSha, actualSha)
        } finally {
            tempFile.delete()
        }
    }
}
