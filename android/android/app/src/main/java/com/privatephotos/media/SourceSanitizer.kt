package com.privatephotos.media

import java.time.Instant
import java.time.format.DateTimeFormatter
import java.util.Locale

object SourceSanitizer {
    private val SUPPORTED_MIME_MAP = mapOf(
        "image/jpeg" to "image/jpeg",
        "image/jpg" to "image/jpeg",
        "image/png" to "image/png",
        "image/webp" to "image/webp",
    )

    fun normalizeMimeType(rawMime: String?): String? {
        val cleaned = rawMime?.trim()?.lowercase(Locale.ROOT) ?: return null
        return SUPPORTED_MIME_MAP[cleaned]
    }

    fun sanitizeFilename(rawName: String?, mediaId: Long, canonicalMime: String): String? {
        if (rawName == null) {
            val ext = when (canonicalMime) {
                "image/png" -> "png"
                "image/webp" -> "webp"
                else -> "jpg"
            }
            return "image_${mediaId}.$ext"
        }
        if (rawName.isBlank() || rawName == "." || rawName == "..") {
            return null
        }
        if (rawName.contains('/') || rawName.contains('\\') || rawName.any { it.isISOControl() }) {
            return null
        }
        val utf8Bytes = rawName.toByteArray(Charsets.UTF_8).size
        if (utf8Bytes !in 1..255) {
            return null
        }
        return rawName
    }

    fun normalizeRelativeFolder(relativePath: String?, bucketDisplayName: String?): String? {
        val candidate = relativePath?.takeIf { it.isNotBlank() }
            ?: bucketDisplayName?.takeIf { it.isNotBlank() }
            ?: return null

        if (candidate.contains('\\') || candidate.any { it.isISOControl() }) {
            return null
        }
        val segments = candidate.split('/').filter { it.isNotEmpty() }
        if (segments.isEmpty()) {
            return null
        }
        for (segment in segments) {
            if (segment == "." || segment == "..") {
                return null
            }
        }
        val normalized = segments.joinToString("/")
        if (normalized.toByteArray(Charsets.UTF_8).size > 512) {
            return null
        }
        return normalized
    }

    fun formatCapturedAtUtc(dateTakenMs: Long?): String? {
        if (dateTakenMs == null || dateTakenMs <= 0L) {
            return null
        }
        return DateTimeFormatter.ISO_INSTANT.format(Instant.ofEpochMilli(dateTakenMs))
    }
}
