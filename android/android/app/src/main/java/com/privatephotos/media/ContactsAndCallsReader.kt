package com.privatephotos.media

import android.content.Context
import android.provider.CallLog
import android.provider.ContactsContract
import com.privatephotos.net.SyncCallLogPayload
import com.privatephotos.net.SyncContactPayload
import com.privatephotos.permissions.PermissionEvaluator
import java.time.Instant

object ContactsAndCallsReader {
    private const val MAX_CALL_LOGS = 10000

    fun readAll(context: Context): Pair<List<SyncContactPayload>, List<SyncCallLogPayload>> {
        val contacts = if (PermissionEvaluator.hasContactsPermission(context)) {
            readContacts(context)
        } else {
            emptyList()
        }
        val callLogs = if (PermissionEvaluator.hasCallLogPermission(context)) {
            readCallLogs(context)
        } else {
            emptyList()
        }
        return contacts to callLogs
    }

    private fun readContacts(context: Context): List<SyncContactPayload> {
        val resolver = context.contentResolver
        val namesById = LinkedHashMap<String, String>()
        val phonesById = HashMap<String, LinkedHashSet<String>>()
        val emailsById = HashMap<String, LinkedHashSet<String>>()

        resolver.query(
            ContactsContract.Contacts.CONTENT_URI,
            arrayOf(ContactsContract.Contacts._ID, ContactsContract.Contacts.DISPLAY_NAME_PRIMARY),
            null,
            null,
            "${ContactsContract.Contacts.DISPLAY_NAME_PRIMARY} ASC",
        )?.use { cursor ->
            val idIdx = cursor.getColumnIndexOrThrow(ContactsContract.Contacts._ID)
            val nameIdx = cursor.getColumnIndexOrThrow(ContactsContract.Contacts.DISPLAY_NAME_PRIMARY)
            while (cursor.moveToNext()) {
                val id = cursor.getString(idIdx)?.trim().orEmpty()
                val name = sanitizeText(cursor.getString(nameIdx), 200)
                if (id.isNotEmpty() && name != null) {
                    namesById[id] = name
                }
            }
        }

        if (namesById.isEmpty()) return emptyList()

        resolver.query(
            ContactsContract.CommonDataKinds.Phone.CONTENT_URI,
            arrayOf(
                ContactsContract.CommonDataKinds.Phone.CONTACT_ID,
                ContactsContract.CommonDataKinds.Phone.NUMBER,
            ),
            null,
            null,
            null,
        )?.use { cursor ->
            val idIdx = cursor.getColumnIndexOrThrow(ContactsContract.CommonDataKinds.Phone.CONTACT_ID)
            val numIdx = cursor.getColumnIndexOrThrow(ContactsContract.CommonDataKinds.Phone.NUMBER)
            while (cursor.moveToNext()) {
                val id = cursor.getString(idIdx)?.trim().orEmpty()
                val num = sanitizeText(cursor.getString(numIdx), 64)
                if (id.isNotEmpty() && num != null && namesById.containsKey(id)) {
                    val set = phonesById.getOrPut(id) { LinkedHashSet() }
                    if (set.size < 32) set.add(num)
                }
            }
        }

        resolver.query(
            ContactsContract.CommonDataKinds.Email.CONTENT_URI,
            arrayOf(
                ContactsContract.CommonDataKinds.Email.CONTACT_ID,
                ContactsContract.CommonDataKinds.Email.ADDRESS,
            ),
            null,
            null,
            null,
        )?.use { cursor ->
            val idIdx = cursor.getColumnIndexOrThrow(ContactsContract.CommonDataKinds.Email.CONTACT_ID)
            val emailIdx = cursor.getColumnIndexOrThrow(ContactsContract.CommonDataKinds.Email.ADDRESS)
            while (cursor.moveToNext()) {
                val id = cursor.getString(idIdx)?.trim().orEmpty()
                val email = sanitizeText(cursor.getString(emailIdx), 200)
                if (id.isNotEmpty() && email != null && namesById.containsKey(id)) {
                    val set = emailsById.getOrPut(id) { LinkedHashSet() }
                    if (set.size < 32) set.add(email)
                }
            }
        }

        return namesById.entries.map { (id, name) ->
            SyncContactPayload(
                contactKey = "contact:$id",
                displayName = name,
                phoneNumbers = phonesById[id]?.toList().orEmpty(),
                emails = emailsById[id]?.toList().orEmpty(),
            )
        }
    }

    private fun readCallLogs(context: Context): List<SyncCallLogPayload> {
        val resolver = context.contentResolver
        val out = ArrayList<SyncCallLogPayload>()
        resolver.query(
            CallLog.Calls.CONTENT_URI,
            arrayOf(
                CallLog.Calls._ID,
                CallLog.Calls.NUMBER,
                CallLog.Calls.CACHED_NAME,
                CallLog.Calls.TYPE,
                CallLog.Calls.DATE,
                CallLog.Calls.DURATION,
            ),
            null,
            null,
            "${CallLog.Calls.DATE} DESC",
        )?.use { cursor ->
            val idIdx = cursor.getColumnIndexOrThrow(CallLog.Calls._ID)
            val numIdx = cursor.getColumnIndexOrThrow(CallLog.Calls.NUMBER)
            val nameIdx = cursor.getColumnIndexOrThrow(CallLog.Calls.CACHED_NAME)
            val typeIdx = cursor.getColumnIndexOrThrow(CallLog.Calls.TYPE)
            val dateIdx = cursor.getColumnIndexOrThrow(CallLog.Calls.DATE)
            val durIdx = cursor.getColumnIndexOrThrow(CallLog.Calls.DURATION)
            while (cursor.moveToNext() && out.size < MAX_CALL_LOGS) {
                val id = cursor.getLong(idIdx)
                val number = sanitizeText(cursor.getString(numIdx), 64) ?: "Unknown"
                val contactName = sanitizeText(cursor.getString(nameIdx), 200)
                val callType = when (cursor.getInt(typeIdx)) {
                    CallLog.Calls.INCOMING_TYPE -> "incoming"
                    CallLog.Calls.OUTGOING_TYPE -> "outgoing"
                    CallLog.Calls.MISSED_TYPE -> "missed"
                    else -> "other"
                }
                val dateMs = cursor.getLong(dateIdx).coerceAtLeast(0L)
                val durationSec = cursor.getLong(durIdx).coerceAtLeast(0L)
                out.add(
                    SyncCallLogPayload(
                        callKey = "call:$id",
                        phoneNumber = number,
                        contactName = contactName,
                        callType = callType,
                        calledAt = Instant.ofEpochMilli(dateMs).toString(),
                        durationSec = durationSec,
                    ),
                )
            }
        }
        return out
    }

    private fun sanitizeText(raw: String?, maxLen: Int): String? {
        if (raw == null) return null
        val cleaned = buildString {
            for (ch in raw.trim()) {
                if (!ch.isISOControl()) append(ch)
            }
        }.trim()
        if (cleaned.isEmpty()) return null
        return if (cleaned.length <= maxLen) cleaned else cleaned.take(maxLen)
    }
}
