package com.privatephotos

import android.app.Application
import com.privatephotos.net.ApiClient
import com.privatephotos.net.ApiException
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.net.InetAddress
import java.util.UUID

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class ApiClientTest {

    @Test
    fun validatesTailnetHostAndRejectsUnsafeSchemesOrPaths() {
        assertEquals("photos.tailnet.ts.net:8443", ApiClient.validateEndpointHost("  PHOTOS.tailnet.ts.net:8443 "))
        assertEquals("photos.tailnet.ts.net", ApiClient.validateEndpointHost("photos.tailnet.ts.net"))

        for (bad in listOf(
            "",
            "http://photos.tailnet.ts.net",
            "https://photos.tailnet.ts.net",
            "photos.tailnet.ts.net/api",
            "user@photos.tailnet.ts.net",
            "photos.tailnet.ts.net?x=1",
            "photos tailnet",
        )) {
            assertThrows("expected rejection for $bad", IllegalArgumentException::class.java) {
                ApiClient.validateEndpointHost(bad)
            }
        }
    }

    @Test
    fun enrollAndStatusWorkOverHttpsAndRefuseRedirects() {
        val localhost = InetAddress.getByName("127.0.0.1").canonicalHostName
        val heldCert = HeldCertificate.Builder()
            .addSubjectAlternativeName(localhost)
            .addSubjectAlternativeName("localhost")
            .build()
        val serverCerts = HandshakeCertificates.Builder()
            .heldCertificate(heldCert)
            .build()
        val clientCerts = HandshakeCertificates.Builder()
            .addTrustedCertificate(heldCert.certificate)
            .build()

        val server = MockWebServer()
        server.useHttps(serverCerts.sslSocketFactory(), false)
        server.start()
        try {
            val okClient = OkHttpClient.Builder()
                .sslSocketFactory(clientCerts.sslSocketFactory(), clientCerts.trustManager)
                .followRedirects(false)
                .followSslRedirects(false)
                .build()
            val api = ApiClient(okClient)
            val host = "localhost:${server.port}"
            val id = UUID.randomUUID().toString()
            val secret = ByteArray(32) { 5 }

            // 1. Enroll sends Invite auth & JSON payload
            server.enqueue(
                MockResponse()
                    .setResponseCode(201)
                    .setBody("""{"id":"$id","enrolled_at":"2026-12-04T12:00:00Z"}"""),
            )
            val enrollRes = api.enroll(host, "invite-secret-123", id, secret, "Pixel 8", "15", "0.1.0")
            assertEquals(id, enrollRes.id)

            val enrollReq = server.takeRequest()
            assertEquals("POST", enrollReq.method)
            assertEquals("/api/v1/enroll", enrollReq.path)
            assertEquals("Invite invite-secret-123", enrollReq.getHeader("Authorization"))

            // 2. Status sends Bearer <id>.<base64url>
            val epoch = UUID.randomUUID().toString()
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setBody("""{"id":"$id","completed_count":7,"last_success_at":"2026-12-04T12:05:00Z","accepting":true,"reason":"ok","max_file_bytes":67108864,"recovery_epoch":"$epoch"}"""),
            )
            val st = api.fetchDeviceStatus(host, id, secret)
            assertEquals(7, st.completedCount)
            assertEquals("ok", st.reason)
            assertEquals(epoch, st.recoveryEpoch)

            val stReq = server.takeRequest()
            assertEquals("/api/v1/device/status", stReq.path)
            assertTrue(stReq.getHeader("Authorization")!!.startsWith("Bearer $id."))

            // 3. HTTP redirect must be refused, never followed
            server.enqueue(
                MockResponse()
                    .setResponseCode(302)
                    .setHeader("Location", "https://evil.example/api/v1/device/status"),
            )
            val ex = assertThrows(ApiException::class.java) {
                api.fetchDeviceStatus(host, id, secret)
            }
            assertEquals("redirect_refused", ex.code)
        } finally {
            server.shutdown()
        }
    }

    @Test
    fun statusWithSizeQueryPutReportGetReceiptAndStreamingPutBackupWorkOverHttps() {
        val localhost = InetAddress.getByName("127.0.0.1").canonicalHostName
        val heldCert = HeldCertificate.Builder()
            .addSubjectAlternativeName(localhost)
            .addSubjectAlternativeName("localhost")
            .build()
        val serverCerts = HandshakeCertificates.Builder().heldCertificate(heldCert).build()
        val clientCerts = HandshakeCertificates.Builder().addTrustedCertificate(heldCert.certificate).build()

        val server = MockWebServer()
        server.useHttps(serverCerts.sslSocketFactory(), false)
        server.start()
        try {
            val okClient = OkHttpClient.Builder()
                .sslSocketFactory(clientCerts.sslSocketFactory(), clientCerts.trustManager)
                .followRedirects(false)
                .followSslRedirects(false)
                .build()
            val api = ApiClient(okClient)
            val host = "localhost:${server.port}"
            val id = UUID.randomUUID().toString()
            val secret = ByteArray(32) { (it + 3).toByte() }
            val sourceKey = UUID.randomUUID().toString()
            val epoch = UUID.randomUUID().toString()
            val payloadBytes = "fake-jpeg-exif-original-bytes-0123456789".toByteArray()
            val shaHex = java.security.MessageDigest.getInstance("SHA-256")
                .digest(payloadBytes)
                .joinToString("") { "%02x".format(it) }

            // 1. Status with size_bytes query
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setBody("""{"id":"$id","completed_count":1,"last_success_at":null,"accepting":true,"reason":"ok","max_file_bytes":67108864,"recovery_epoch":"$epoch"}"""),
            )
            val st = api.fetchDeviceStatus(host, id, secret, candidateSizeBytes = 1024L)
            assertTrue(st.accepting)
            val stReq = server.takeRequest()
            assertEquals("/api/v1/device/status?size_bytes=1024", stReq.path)

            // 2. Report returns 204
            server.enqueue(MockResponse().setResponseCode(204))
            api.putReport(
                host,
                id,
                secret,
                com.privatephotos.net.DeviceReportPayload(
                    state = "enabled",
                    pending = 2,
                    blocked = 1,
                    lastError = "original_unavailable",
                    androidVersion = "15",
                    appVersion = "0.1.0",
                ),
            )
            val repReq = server.takeRequest()
            assertEquals("PUT", repReq.method)
            assertEquals("/api/v1/device/report", repReq.path)
            val repBody = repReq.body.readUtf8()
            assertTrue(repBody.contains(""""state":"enabled""""))
            assertTrue(repBody.contains(""""pending":2"""))
            assertTrue(repBody.contains(""""last_error":"original_unavailable""""))

            // 3. Receipt probe returns null on 404, receipt on 200
            server.enqueue(MockResponse().setResponseCode(404).setBody("""{"error":{"code":"not_found","message":"missing","request_id":"1"}}"""))
            val missing = api.getBackupReceipt(host, id, secret, sourceKey)
            assertEquals(null, missing)
            assertEquals("/api/v1/device/backups/$sourceKey", server.takeRequest().path)

            val receiptId = UUID.randomUUID().toString()
            val imageId = UUID.randomUUID().toString()
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setBody("""{"id":"$receiptId","source_key":"$sourceKey","image_id":"$imageId","sha256":"$shaHex","size_bytes":${payloadBytes.size},"backed_up_at":"2026-12-04T12:10:00Z","integrity":"verified"}"""),
            )
            val found = api.getBackupReceipt(host, id, secret, sourceKey)!!
            assertEquals(receiptId, found.id)
            assertEquals("verified", found.integrity)
            assertEquals("GET", server.takeRequest().method)

            // 4. Streaming multipart upload PUT /device/backups/{source_key}
            server.enqueue(
                MockResponse()
                    .setResponseCode(201)
                    .setBody("""{"id":"$receiptId","source_key":"$sourceKey","image_id":"$imageId","sha256":"$shaHex","size_bytes":${payloadBytes.size},"backed_up_at":"2026-12-04T12:11:00Z","integrity":"verified"}"""),
            )
            val receipt = api.putBackup(
                endpointHost = host,
                installationId = id,
                deviceSecret = secret,
                sourceKey = sourceKey,
                meta = com.privatephotos.net.SourceMetaPayload(
                    filename = "IMG_001.jpg",
                    folder = "DCIM/Camera",
                    capturedAt = "2026-12-04T11:59:00Z",
                    sizeBytes = payloadBytes.size.toLong(),
                    sha256 = shaHex,
                    mimeType = "image/jpeg",
                ),
                openStream = { java.io.ByteArrayInputStream(payloadBytes) },
            )
            assertEquals(receiptId, receipt.id)
            val putReq = server.takeRequest()
            assertEquals("PUT", putReq.method)
            assertEquals("/api/v1/device/backups/$sourceKey", putReq.path)
            val rawMultipart = putReq.body.readUtf8()
            assertTrue(rawMultipart.contains("name=\"meta\""))
            assertTrue(rawMultipart.contains("\"filename\":\"IMG_001.jpg\""))
            assertTrue(rawMultipart.contains("\"sha256\":\"$shaHex\""))
            assertTrue(rawMultipart.contains("name=\"file\"; filename=\"IMG_001.jpg\""))
            assertTrue(rawMultipart.contains("fake-jpeg-exif-original-bytes-0123456789"))

            // 5. Retry-After header preserved on 429
            server.enqueue(
                MockResponse()
                    .setResponseCode(429)
                    .setHeader("Retry-After", "45")
                    .setBody("""{"error":{"code":"busy","message":"busy","request_id":"2"}}"""),
            )
            val busyEx = assertThrows(ApiException::class.java) {
                api.getBackupReceipt(host, id, secret, sourceKey)
            }
            assertEquals("busy", busyEx.code)
            assertEquals(45L, busyEx.retryAfterSeconds)

            // 6. Cancellation mid-stream aborts before finishing multipart upload
            var aborted = false
            val exCancel = assertThrows(Exception::class.java) {
                api.putBackup(
                    endpointHost = host,
                    installationId = id,
                    deviceSecret = secret,
                    sourceKey = sourceKey,
                    meta = com.privatephotos.net.SourceMetaPayload(
                        filename = "IMG_001.jpg",
                        folder = "DCIM/Camera",
                        capturedAt = null,
                        sizeBytes = payloadBytes.size.toLong(),
                        sha256 = shaHex,
                        mimeType = "image/jpeg",
                    ),
                    openStream = { java.io.ByteArrayInputStream(payloadBytes) },
                    shouldCancel = {
                        aborted = true
                        true
                    },
                )
            }
            assertTrue(aborted)
            assertTrue(exCancel.message!!.contains("cancel", ignoreCase = true) || exCancel is java.io.IOException)
        } finally {
            server.shutdown()
        }
    }
}
