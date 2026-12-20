package com.privatephotos

import com.privatephotos.media.SourceSanitizer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class SourceSanitizerTest {

    @Test
    fun normalizesSupportedMimeTypesAndRejectsOthers() {
        assertEquals("image/jpeg", SourceSanitizer.normalizeMimeType("image/jpeg"))
        assertEquals("image/jpeg", SourceSanitizer.normalizeMimeType(" IMAGE/JPG "))
        assertEquals("image/png", SourceSanitizer.normalizeMimeType("image/png"))
        assertEquals("image/webp", SourceSanitizer.normalizeMimeType("image/webp"))

        assertNull(SourceSanitizer.normalizeMimeType("image/heic"))
        assertNull(SourceSanitizer.normalizeMimeType("image/gif"))
        assertNull(SourceSanitizer.normalizeMimeType("image/svg+xml"))
        assertNull(SourceSanitizer.normalizeMimeType("video/mp4"))
        assertNull(SourceSanitizer.normalizeMimeType(null))
    }

    @Test
    fun validatesFilenamesAndNormalizesFoldersStrictly() {
        assertEquals("IMG_2026.jpg", SourceSanitizer.sanitizeFilename("IMG_2026.jpg", 1L, "image/jpeg"))
        assertEquals("image_42.png", SourceSanitizer.sanitizeFilename(null, 42L, "image/png"))
        assertNull(SourceSanitizer.sanitizeFilename("../evil.jpg", 1L, "image/jpeg"))
        assertNull(SourceSanitizer.sanitizeFilename("a/b.jpg", 1L, "image/jpeg"))
        assertNull(SourceSanitizer.sanitizeFilename("a\\b.jpg", 1L, "image/jpeg"))
        assertNull(SourceSanitizer.sanitizeFilename(".", 1L, "image/jpeg"))
        assertNull(SourceSanitizer.sanitizeFilename("..", 1L, "image/jpeg"))
        assertNull(SourceSanitizer.sanitizeFilename("bad\u0000name.jpg", 1L, "image/jpeg"))
        assertNull(SourceSanitizer.sanitizeFilename("a".repeat(256), 1L, "image/jpeg"))

        assertEquals("DCIM/Camera", SourceSanitizer.normalizeRelativeFolder("DCIM/Camera/", "Camera"))
        assertEquals("Pictures/Screenshots", SourceSanitizer.normalizeRelativeFolder("/Pictures//Screenshots/", null))
        assertEquals("Camera", SourceSanitizer.normalizeRelativeFolder(null, "Camera"))
        assertNull(SourceSanitizer.normalizeRelativeFolder("/", null))
        assertNull(SourceSanitizer.normalizeRelativeFolder("DCIM/../Secret", null))
        assertNull(SourceSanitizer.normalizeRelativeFolder("bad\u0001dir", null))

        assertEquals("2023-11-14T22:13:20.123Z", SourceSanitizer.formatCapturedAtUtc(1_700_000_000_123L))
        assertNull(SourceSanitizer.formatCapturedAtUtc(0L))
        assertNull(SourceSanitizer.formatCapturedAtUtc(null))
    }
}
