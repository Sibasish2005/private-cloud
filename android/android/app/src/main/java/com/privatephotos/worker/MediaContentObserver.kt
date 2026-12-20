package com.privatephotos.worker

import android.content.Context
import android.database.ContentObserver
import android.net.Uri
import android.os.Handler
import android.provider.MediaStore
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

class MediaContentObserver(
    private val handler: Handler,
    private val debounceMs: Long = DEFAULT_DEBOUNCE_MS,
    private val dispatcher: CoroutineDispatcher = Dispatchers.IO,
    private val isEnabledAndGranted: suspend () -> Boolean,
    private val onLocalRescanNeeded: suspend () -> Unit,
) : ContentObserver(handler) {

    private val scope = CoroutineScope(SupervisorJob() + dispatcher)
    private var registered = false

    private val scanRunnable = Runnable {
        scope.launch {
            if (isEnabledAndGranted()) {
                onLocalRescanNeeded()
            }
        }
    }

    override fun onChange(selfChange: Boolean) {
        onChange(selfChange, null)
    }

    override fun onChange(selfChange: Boolean, uri: Uri?) {
        handler.removeCallbacks(scanRunnable)
        handler.postDelayed(scanRunnable, debounceMs)
    }

    fun register(context: Context) {
        if (registered) return
        registered = true
        context.contentResolver.registerContentObserver(
            MediaStore.Images.Media.EXTERNAL_CONTENT_URI,
            true,
            this,
        )
    }

    fun unregister(context: Context) {
        handler.removeCallbacks(scanRunnable)
        if (registered) {
            registered = false
            context.contentResolver.unregisterContentObserver(this)
        }
        scope.cancel()
    }

    companion object {
        const val DEFAULT_DEBOUNCE_MS = 1_500L
    }
}
