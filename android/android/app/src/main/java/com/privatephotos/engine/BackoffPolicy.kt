package com.privatephotos.engine

import kotlin.random.Random

object BackoffPolicy {
    const val BASE_DELAY_MS = 30_000L
    const val MAX_DELAY_MS = 6L * 60L * 60L * 1000L
    const val CAPACITY_HOLD_PROBE_MS = 60L * 60L * 1000L

    fun nextDelayMs(
        attempt: Int,
        retryAfterSeconds: Long? = null,
        jitter: () -> Double = { Random.nextDouble(0.8, 1.2) },
    ): Long {
        val clampedAttempt = attempt.coerceIn(0, 10)
        val raw = BASE_DELAY_MS * (1L shl clampedAttempt)
        val capped = raw.coerceAtMost(MAX_DELAY_MS)
        val jittered = (capped * jitter()).toLong().coerceIn(BASE_DELAY_MS, MAX_DELAY_MS)
        val retryAfterMs = retryAfterSeconds?.times(1000L) ?: 0L
        return maxOf(jittered, retryAfterMs)
    }
}
