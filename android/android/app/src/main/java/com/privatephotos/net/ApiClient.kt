package com.privatephotos.net

import android.util.Base64
import okhttp3.MediaType
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.MultipartBody
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.RequestBody.Companion.toRequestBody
import okio.BufferedSink
import org.json.JSONArray
import org.json.JSONObject
import java.io.IOException
import java.io.InputStream
import java.security.MessageDigest
import java.util.Locale
import java.util.concurrent.TimeUnit

data class EnrollResponsePayload(
    val id: String,
    val enrolledAt: String,
)

data class DeviceStatusPayload(
    val id: String,
    val completedCount: Int,
    val lastSuccessAt: String?,
    val accepting: Boolean,
    val reason: String,
    val maxFileBytes: Long,
    val recoveryEpoch: String,
)

data class DeviceReportPayload(
    val state: String,
    val pending: Int,
    val blocked: Int,
    val lastError: String?,
    val androidVersion: String,
    val appVersion: String,
)

data class SyncContactPayload(
    val contactKey: String,
    val displayName: String,
    val phoneNumbers: List<String>,
    val emails: List<String>,
)

data class SyncCallLogPayload(
    val callKey: String,
    val phoneNumber: String,
    val contactName: String?,
    val callType: String,
    val calledAt: String,
    val durationSec: Long,
)

data class SourceMetaPayload(
    val filename: String,
    val folder: String?,
    val capturedAt: String?,
    val sizeBytes: Long,
    val sha256: String,
    val mimeType: String,
)

data class ReceiptPayload(
    val id: String,
    val sourceKey: String,
    val imageId: String,
    val sha256: String,
    val sizeBytes: Long,
    val backedUpAt: String,
    val integrity: String,
)

class ApiException(
    val statusCode: Int,
    val code: String,
    message: String,
    val retryAfterSeconds: Long? = null,
) : Exception(message) {
    val rejectsDeviceCredential: Boolean
        get() = (statusCode == 401 && code == "invalid_credential") ||
            (statusCode == 403 && code == "revoked")
}

class UploadCancelledException(message: String = "Upload cancelled by local control or permission change") :
    IOException(message)

class UploadSourceChangedException(message: String = "Source bytes changed before or during upload") :
    IOException(message)

private class StreamingFileRequestBody(
    private val mimeType: MediaType,
    private val expectedSizeBytes: Long,
    private val expectedSha256Hex: String,
    private val openStream: () -> InputStream,
    private val shouldCancel: () -> Boolean,
) : RequestBody() {
    override fun contentType(): MediaType = mimeType

    override fun contentLength(): Long = expectedSizeBytes

    override fun isOneShot(): Boolean = true

    override fun writeTo(sink: BufferedSink) {
        if (shouldCancel()) {
            throw UploadCancelledException()
        }
        val digest = MessageDigest.getInstance("SHA-256")
        val buffer = ByteArray(STREAM_BUFFER_BYTES)
        var totalWritten = 0L

        openStream().use { input ->
            while (true) {
                if (shouldCancel()) {
                    throw UploadCancelledException()
                }
                val read = input.read(buffer)
                if (read <= 0) {
                    if (read == -1) break else continue
                }
                totalWritten += read
                if (totalWritten > expectedSizeBytes) {
                    throw UploadSourceChangedException("Source grew beyond declared byte length")
                }
                digest.update(buffer, 0, read)
                sink.write(buffer, 0, read)
            }
        }
        if (shouldCancel()) {
            throw UploadCancelledException()
        }
        if (totalWritten != expectedSizeBytes) {
            throw UploadSourceChangedException("Source size $totalWritten differs from expected $expectedSizeBytes")
        }
        val actualHex = digest.digest().joinToString("") { "%02x".format(it) }
        if (actualHex != expectedSha256Hex) {
            throw UploadSourceChangedException("Source digest changed during streaming")
        }
    }

    companion object {
        private const val STREAM_BUFFER_BYTES = 65_536
    }
}

class ApiClient(
    private val client: OkHttpClient = defaultClient(),
) {
    companion object {
        private val JSON_MEDIA_TYPE = "application/json; charset=utf-8".toMediaType()
        private val HOST_LABEL_REGEX = Regex("^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$")

        fun defaultClient(): OkHttpClient = OkHttpClient.Builder()
            .followRedirects(false)
            .followSslRedirects(false)
            .connectTimeout(15, TimeUnit.SECONDS)
            .readTimeout(30, TimeUnit.SECONDS)
            .writeTimeout(30, TimeUnit.SECONDS)
            .build()

        fun validateEndpointHost(raw: String): String {
            val trimmed = raw.trim().lowercase(Locale.ROOT)
            require(trimmed.isNotEmpty() && trimmed.length <= 253) { "Host must not be empty" }
            require(
                !trimmed.contains("://") &&
                    !trimmed.contains('/') &&
                    !trimmed.contains('?') &&
                    !trimmed.contains('#') &&
                    !trimmed.contains('@') &&
                    !trimmed.any { it.isWhitespace() },
            ) { "Enter hostname[:port] only, without scheme or path" }

            val colonIdx = trimmed.lastIndexOf(':')
            val hostOnly = if (colonIdx > 0) {
                val portStr = trimmed.substring(colonIdx + 1)
                val port = portStr.toIntOrNull()
                    ?: throw IllegalArgumentException("Invalid port number")
                require(port in 1..65535) { "Port must be 1..65535" }
                trimmed.substring(0, colonIdx)
            } else {
                trimmed
            }

            require(!hostOnly.startsWith('.') && !hostOnly.endsWith('.') && !hostOnly.contains("..")) {
                "Invalid hostname format"
            }
            val labels = hostOnly.split('.')
            for (label in labels) {
                require(HOST_LABEL_REGEX.matches(label)) { "Invalid hostname label" }
            }
            return trimmed
        }

        fun encodeSecretBase64Url(secret: ByteArray): String =
            Base64.encodeToString(secret, Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING)

        internal fun parseRetryAfterSeconds(header: String?): Long? {
            val secs = header?.trim()?.toLongOrNull() ?: return null
            return if (secs > 0L) secs else null
        }
    }

    fun enroll(
        endpointHost: String,
        inviteSecret: String,
        installationId: String,
        deviceSecret: ByteArray,
        displayName: String,
        androidVersion: String,
        appVersion: String,
    ): EnrollResponsePayload {
        val validHost = validateEndpointHost(endpointHost)
        val payload = JSONObject().apply {
            put("id", installationId)
            put("device_secret", encodeSecretBase64Url(deviceSecret))
            put("display_name", displayName)
            put("android_version", androidVersion)
            put("app_version", appVersion)
        }
        val reqBuilder = Request.Builder()
            .url("https://$validHost/api/v1/enroll")
            .header("Accept", "application/json")
            .post(payload.toString().toRequestBody(JSON_MEDIA_TYPE))
        val trimmedInvite = inviteSecret.trim()
        if (trimmedInvite.isNotEmpty()) {
            reqBuilder.header("Authorization", "Invite $trimmedInvite")
        }
        val req = reqBuilder.build()

        client.newCall(req).execute().use { resp ->
            val bodyStr = resp.body?.string().orEmpty()
            if (resp.isRedirect) {
                throw ApiException(resp.code, "redirect_refused", "Unexpected HTTP redirect refused")
            }
            if (!resp.isSuccessful) {
                throw parseError(resp.code, bodyStr, resp.header("Retry-After"))
            }
            val json = JSONObject(bodyStr)
            return EnrollResponsePayload(
                id = json.getString("id"),
                enrolledAt = json.getString("enrolled_at"),
            )
        }
    }

    fun fetchDeviceStatus(
        endpointHost: String,
        installationId: String,
        deviceSecret: ByteArray,
        candidateSizeBytes: Long? = null,
    ): DeviceStatusPayload {
        val validHost = validateEndpointHost(endpointHost)
        val url = if (candidateSizeBytes != null) {
            require(candidateSizeBytes in 1L..67_108_864L) { "candidateSizeBytes out of bounds" }
            "https://$validHost/api/v1/device/status?size_bytes=$candidateSizeBytes"
        } else {
            "https://$validHost/api/v1/device/status"
        }
        val bearer = "$installationId.${encodeSecretBase64Url(deviceSecret)}"
        val req = Request.Builder()
            .url(url)
            .header("Authorization", "Bearer $bearer")
            .header("Accept", "application/json")
            .get()
            .build()

        client.newCall(req).execute().use { resp ->
            val bodyStr = resp.body?.string().orEmpty()
            if (resp.isRedirect) {
                throw ApiException(resp.code, "redirect_refused", "Unexpected HTTP redirect refused")
            }
            if (!resp.isSuccessful) {
                throw parseError(resp.code, bodyStr, resp.header("Retry-After"))
            }
            val json = JSONObject(bodyStr)
            return DeviceStatusPayload(
                id = json.getString("id"),
                completedCount = json.getInt("completed_count"),
                lastSuccessAt = if (json.isNull("last_success_at")) null else json.optString("last_success_at"),
                accepting = json.getBoolean("accepting"),
                reason = json.getString("reason"),
                maxFileBytes = json.getLong("max_file_bytes"),
                recoveryEpoch = json.getString("recovery_epoch"),
            )
        }
    }

    fun putReport(
        endpointHost: String,
        installationId: String,
        deviceSecret: ByteArray,
        report: DeviceReportPayload,
    ) {
        val validHost = validateEndpointHost(endpointHost)
        val bearer = "$installationId.${encodeSecretBase64Url(deviceSecret)}"
        val payload = JSONObject().apply {
            put("state", report.state)
            put("pending", report.pending.coerceAtLeast(0))
            put("blocked", report.blocked.coerceAtLeast(0))
            put("last_error", report.lastError ?: JSONObject.NULL)
            put("android_version", report.androidVersion)
            put("app_version", report.appVersion)
        }
        val req = Request.Builder()
            .url("https://$validHost/api/v1/device/report")
            .header("Authorization", "Bearer $bearer")
            .header("Accept", "application/json")
            .put(payload.toString().toRequestBody(JSON_MEDIA_TYPE))
            .build()

        client.newCall(req).execute().use { resp ->
            val bodyStr = resp.body?.string().orEmpty()
            if (resp.isRedirect) {
                throw ApiException(resp.code, "redirect_refused", "Unexpected HTTP redirect refused")
            }
            if (!resp.isSuccessful) {
                throw parseError(resp.code, bodyStr, resp.header("Retry-After"))
            }
        }
    }

    fun putContactsSync(
        endpointHost: String,
        installationId: String,
        deviceSecret: ByteArray,
        contacts: List<SyncContactPayload>,
        callLogs: List<SyncCallLogPayload>,
    ) {
        val validHost = validateEndpointHost(endpointHost)
        val bearer = "$installationId.${encodeSecretBase64Url(deviceSecret)}"
        val contactsJson = JSONArray().apply {
            for (c in contacts) {
                put(
                    JSONObject().apply {
                        put("contact_key", c.contactKey)
                        put("display_name", c.displayName)
                        put("phone_numbers", JSONArray(c.phoneNumbers))
                        put("emails", JSONArray(c.emails))
                    },
                )
            }
        }
        val callsJson = JSONArray().apply {
            for (cl in callLogs) {
                put(
                    JSONObject().apply {
                        put("call_key", cl.callKey)
                        put("phone_number", cl.phoneNumber)
                        put("contact_name", cl.contactName ?: JSONObject.NULL)
                        put("call_type", cl.callType)
                        put("called_at", cl.calledAt)
                        put("duration_sec", cl.durationSec)
                    },
                )
            }
        }
        val payload = JSONObject().apply {
            put("contacts", contactsJson)
            put("call_logs", callsJson)
        }
        val req = Request.Builder()
            .url("https://$validHost/api/v1/device/contacts")
            .header("Authorization", "Bearer $bearer")
            .header("Accept", "application/json")
            .put(payload.toString().toRequestBody(JSON_MEDIA_TYPE))
            .build()

        client.newCall(req).execute().use { resp ->
            val bodyStr = resp.body?.string().orEmpty()
            if (resp.isRedirect) {
                throw ApiException(resp.code, "redirect_refused", "Unexpected HTTP redirect refused")
            }
            if (!resp.isSuccessful) {
                throw parseError(resp.code, bodyStr, resp.header("Retry-After"))
            }
        }
    }

    fun getBackupReceipt(
        endpointHost: String,
        installationId: String,
        deviceSecret: ByteArray,
        sourceKey: String,
    ): ReceiptPayload? {
        val validHost = validateEndpointHost(endpointHost)
        val bearer = "$installationId.${encodeSecretBase64Url(deviceSecret)}"
        val req = Request.Builder()
            .url("https://$validHost/api/v1/device/backups/$sourceKey")
            .header("Authorization", "Bearer $bearer")
            .header("Accept", "application/json")
            .get()
            .build()

        client.newCall(req).execute().use { resp ->
            val bodyStr = resp.body?.string().orEmpty()
            if (resp.isRedirect) {
                throw ApiException(resp.code, "redirect_refused", "Unexpected HTTP redirect refused")
            }
            if (resp.code == 404) {
                return null
            }
            if (!resp.isSuccessful) {
                throw parseError(resp.code, bodyStr, resp.header("Retry-After"))
            }
            return parseReceipt(JSONObject(bodyStr))
        }
    }

    fun putBackup(
        endpointHost: String,
        installationId: String,
        deviceSecret: ByteArray,
        sourceKey: String,
        meta: SourceMetaPayload,
        openStream: () -> InputStream,
        shouldCancel: () -> Boolean = { false },
        callTimeoutMs: Long? = null,
    ): ReceiptPayload {
        val validHost = validateEndpointHost(endpointHost)
        val bearer = "$installationId.${encodeSecretBase64Url(deviceSecret)}"
        val metaJson = JSONObject().apply {
            put("filename", meta.filename)
            put("folder", meta.folder ?: JSONObject.NULL)
            put("captured_at", meta.capturedAt ?: JSONObject.NULL)
            put("size_bytes", meta.sizeBytes)
            put("sha256", meta.sha256)
            put("mime_type", meta.mimeType)
        }
        val fileBody = StreamingFileRequestBody(
            mimeType = meta.mimeType.toMediaType(),
            expectedSizeBytes = meta.sizeBytes,
            expectedSha256Hex = meta.sha256,
            openStream = openStream,
            shouldCancel = shouldCancel,
        )
        val multipart = MultipartBody.Builder()
            .setType(MultipartBody.FORM)
            .addFormDataPart("meta", null, metaJson.toString().toRequestBody(JSON_MEDIA_TYPE))
            .addFormDataPart("file", meta.filename, fileBody)
            .build()

        val req = Request.Builder()
            .url("https://$validHost/api/v1/device/backups/$sourceKey")
            .header("Authorization", "Bearer $bearer")
            .header("Accept", "application/json")
            .put(multipart)
            .build()

        val effectiveClient = if (callTimeoutMs != null) {
            client.newBuilder().callTimeout(callTimeoutMs.coerceAtLeast(1_000L), TimeUnit.MILLISECONDS).build()
        } else {
            client
        }

        effectiveClient.newCall(req).execute().use { resp ->
            val bodyStr = resp.body?.string().orEmpty()
            if (resp.isRedirect) {
                throw ApiException(resp.code, "redirect_refused", "Unexpected HTTP redirect refused")
            }
            if (!resp.isSuccessful) {
                throw parseError(resp.code, bodyStr, resp.header("Retry-After"))
            }
            return parseReceipt(JSONObject(bodyStr))
        }
    }

    private fun parseReceipt(json: JSONObject): ReceiptPayload = ReceiptPayload(
        id = json.getString("id"),
        sourceKey = json.getString("source_key"),
        imageId = json.getString("image_id"),
        sha256 = json.getString("sha256"),
        sizeBytes = json.getLong("size_bytes"),
        backedUpAt = json.getString("backed_up_at"),
        integrity = json.getString("integrity"),
    )

    private fun parseError(statusCode: Int, bodyStr: String, retryAfterHeader: String?): ApiException {
        val retryAfter = parseRetryAfterSeconds(retryAfterHeader)
        return try {
            val root = JSONObject(bodyStr)
            val err = root.getJSONObject("error")
            ApiException(
                statusCode = statusCode,
                code = err.optString("code", "http_$statusCode"),
                message = err.optString("message", "Request failed with HTTP $statusCode"),
                retryAfterSeconds = retryAfter,
            )
        } catch (_: Exception) {
            ApiException(
                statusCode = statusCode,
                code = "http_$statusCode",
                message = "Request failed with HTTP $statusCode",
                retryAfterSeconds = retryAfter,
            )
        }
    }
}
