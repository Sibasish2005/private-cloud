package com.privatephotos.storage

import android.content.Context
import androidx.room.Dao
import androidx.room.Database
import androidx.room.Entity
import androidx.room.Index
import androidx.room.Insert
import androidx.room.OnConflictStrategy
import androidx.room.PrimaryKey
import androidx.room.Query
import androidx.room.Room
import androidx.room.RoomDatabase
import androidx.room.Transaction
import androidx.room.migration.Migration
import androidx.room.withTransaction
import androidx.sqlite.db.SupportSQLiteDatabase
import kotlinx.coroutines.flow.Flow

@Entity(tableName = "installation")
data class InstallationEntity(
    @PrimaryKey val id: Int = 1,
    val installationId: String,
    val endpointHost: String,
    val controlEpoch: Long,
    val activationState: String,
    val encryptedSecretB64: String,
    val secretIvB64: String,
    val lastContactResult: String,
    val lastContactAtMs: Long?,
    val lastConfirmedSuccessAtMs: Long?,
    val serverReason: String,
    val recoveryEpoch: String,
    val completedCount: Int,
    val maxFileBytes: Long = 67_108_864L,
    val lastErrorCode: String? = null,
    val receiptAuditCursor: String? = null,
    val lastAuditedRecoveryEpoch: String = "",
    val lastPeriodicScanAtMs: Long? = null,
)

internal suspend fun PrivatePhotosDatabase.updateCurrentInstallation(
    expected: InstallationEntity,
    update: (InstallationEntity) -> InstallationEntity,
): InstallationEntity? = withTransaction {
    val dao = installationDao()
    val current = dao.get() ?: return@withTransaction null
    if (current.installationId != expected.installationId || current.controlEpoch != expected.controlEpoch) {
        return@withTransaction null
    }
    update(current).also { dao.upsert(it) }
}

@Entity(tableName = "volume_cursor")
data class VolumeCursorEntity(
    @PrimaryKey val volumeName: String,
    val providerVersion: String,
    val generationUpperBound: Long?,
    val scanEpoch: Long,
    val pageKey: String?,
    val updatedAtMs: Long,
)

@Entity(
    tableName = "source_revision",
    indices = [
        Index(value = ["revisionUuid"], unique = true),
        Index(value = ["state", "nextRetryMs"]),
    ],
)
data class SourceRevisionEntity(
    @PrimaryKey val localRowId: String,
    val volumeName: String,
    val mediaStoreEpoch: String,
    val mediaId: Long,
    val observedVersion: String?,
    val observedSizeBytes: Long,
    val observedModTimeSec: Long,
    val revisionUuid: String,
    val filename: String,
    val folder: String?,
    val capturedMs: Long?,
    val expectedSha256: String?,
    val state: String,
    val attempt: Int,
    val nextRetryMs: Long,
    val leaseExpiryMs: Long?,
    val receiptId: String?,
    val errorCode: String?,
    val mimeType: String = "image/jpeg",
    val lastSeenScanEpoch: Long = 0L,
    val auditedEpoch: String? = null,
)

@Dao
interface InstallationDao {
    @Query("SELECT * FROM installation WHERE id = 1")
    suspend fun get(): InstallationEntity?

    @Query("SELECT * FROM installation WHERE id = 1")
    fun observe(): Flow<InstallationEntity?>

    @Insert(onConflict = OnConflictStrategy.REPLACE)
    suspend fun upsert(entity: InstallationEntity)
}

@Dao
interface VolumeCursorDao {
    @Query("SELECT * FROM volume_cursor WHERE volumeName = :volume")
    suspend fun getByVolume(volume: String): VolumeCursorEntity?

    @Query("SELECT * FROM volume_cursor")
    suspend fun getAll(): List<VolumeCursorEntity>

    @Insert(onConflict = OnConflictStrategy.REPLACE)
    suspend fun upsert(cursor: VolumeCursorEntity)

    @Query("DELETE FROM volume_cursor WHERE volumeName = :volume")
    suspend fun deleteByVolume(volume: String)
}

@Dao
interface SourceRevisionDao {
    @Insert(onConflict = OnConflictStrategy.REPLACE)
    suspend fun upsert(item: SourceRevisionEntity)

    @Insert(onConflict = OnConflictStrategy.REPLACE)
    suspend fun upsertAll(items: List<SourceRevisionEntity>)

    @Query("SELECT COUNT(*) FROM source_revision WHERE state IN ('pending', 'sending', 'waiting', 'capacity_hold', 'uncertain')")
    fun observePendingCount(): Flow<Int>

    @Query("SELECT COUNT(*) FROM source_revision WHERE state = 'blocked'")
    fun observeBlockedCount(): Flow<Int>

    @Query("SELECT COUNT(*) FROM source_revision WHERE state = 'rejected'")
    fun observeUnsupportedCount(): Flow<Int>

    @Query("SELECT COUNT(*) FROM source_revision WHERE state = 'complete'")
    fun observeCompletedCountLocal(): Flow<Int>

    @Query("SELECT COUNT(*) FROM source_revision WHERE state IN ('pending', 'sending', 'waiting', 'capacity_hold', 'uncertain')")
    suspend fun countPending(): Int

    @Query("SELECT COUNT(*) FROM source_revision WHERE state = 'blocked'")
    suspend fun countBlocked(): Int

    @Query("SELECT COUNT(*) FROM source_revision WHERE state = 'rejected'")
    suspend fun countUnsupported(): Int

    @Query("SELECT COUNT(*) FROM source_revision WHERE state = 'complete'")
    suspend fun countCompletedLocal(): Int

    @Query("SELECT errorCode FROM source_revision WHERE state = 'blocked' AND errorCode IS NOT NULL LIMIT 1")
    suspend fun findPrimaryBlockedError(): String?

    @Query("SELECT * FROM source_revision WHERE localRowId = :localRowId LIMIT 1")
    suspend fun getByLocalRowId(localRowId: String): SourceRevisionEntity?

    @Query("SELECT * FROM source_revision WHERE volumeName = :volumeName AND mediaId IN (:mediaIds)")
    suspend fun findByMediaIds(volumeName: String, mediaIds: List<Long>): List<SourceRevisionEntity>

    @Query("SELECT * FROM source_revision WHERE state = :state AND nextRetryMs <= :nowMs ORDER BY nextRetryMs ASC")
    suspend fun findEligible(state: String, nowMs: Long): List<SourceRevisionEntity>

    @Query("SELECT * FROM source_revision WHERE state = 'uncertain' AND nextRetryMs <= :nowMs ORDER BY nextRetryMs ASC LIMIT :limit")
    suspend fun findUncertain(nowMs: Long, limit: Int = 50): List<SourceRevisionEntity>

    @Query("SELECT * FROM source_revision WHERE state = 'sending' AND (leaseExpiryMs IS NULL OR leaseExpiryMs <= :nowMs)")
    suspend fun findExpiredLeases(nowMs: Long): List<SourceRevisionEntity>

    @Query("SELECT MIN(leaseExpiryMs) FROM source_revision WHERE state = 'sending'")
    suspend fun findEarliestLeaseExpiryMs(): Long?

    @Query(
        """
        SELECT * FROM source_revision
        WHERE state IN ('pending', 'waiting', 'capacity_hold')
          AND nextRetryMs <= :nowMs
        ORDER BY
          CASE state
            WHEN 'pending' THEN 0
            WHEN 'waiting' THEN 1
            ELSE 2
          END ASC,
          COALESCE(capturedMs, observedModTimeSec * 1000) ASC,
          observedModTimeSec ASC,
          mediaId ASC,
          nextRetryMs ASC
        LIMIT :limit
        """,
    )
    suspend fun findNextUploadBatch(nowMs: Long, limit: Int = 64): List<SourceRevisionEntity>

    @Query("SELECT MIN(nextRetryMs) FROM source_revision WHERE state IN ('pending', 'waiting', 'capacity_hold', 'uncertain') AND nextRetryMs > :nowMs")
    suspend fun findEarliestNextRetryMs(nowMs: Long): Long?

    @Query(
        """
        SELECT * FROM source_revision
        WHERE state = 'complete'
          AND (auditedEpoch IS NULL OR auditedEpoch != :epoch)
          AND localRowId > :afterRowId
        ORDER BY localRowId ASC
        LIMIT :limit
        """,
    )
    suspend fun findAuditPage(epoch: String, afterRowId: String, limit: Int = 50): List<SourceRevisionEntity>

    @Query("UPDATE source_revision SET state = 'pending', errorCode = NULL, nextRetryMs = :nowMs, attempt = 0 WHERE state = 'blocked' AND errorCode = :errorCode")
    suspend fun promoteBlockedByError(errorCode: String, nowMs: Long): Int

    @Query("UPDATE source_revision SET state = 'blocked', errorCode = :errorCode, leaseExpiryMs = NULL WHERE state IN ('pending', 'waiting', 'capacity_hold', 'sending')")
    suspend fun blockActiveItems(errorCode: String): Int

    @Query("UPDATE source_revision SET state = 'pending', errorCode = NULL, nextRetryMs = :nowMs, attempt = 0 WHERE state = 'rejected' AND errorCode = 'too_large' AND observedSizeBytes <= :maxFileBytes")
    suspend fun promoteTooLargeUpTo(maxFileBytes: Long, nowMs: Long): Int

    @Query("DELETE FROM source_revision WHERE volumeName = :volumeName AND state IN ('pending', 'waiting', 'blocked', 'rejected', 'capacity_hold') AND lastSeenScanEpoch < :scanEpoch")
    suspend fun purgeMissingIncompleteFromVolume(volumeName: String, scanEpoch: Long): Int

    @Query("DELETE FROM source_revision WHERE localRowId = :localRowId AND revisionUuid = :revisionUuid AND state IN ('pending', 'waiting', 'capacity_hold')")
    suspend fun removeMissingUploadCandidate(localRowId: String, revisionUuid: String)

    @Query("UPDATE source_revision SET filename = '', folder = NULL WHERE volumeName = :volumeName AND state = 'complete' AND lastSeenScanEpoch < :scanEpoch")
    suspend fun scrubNamesForMissingCompleted(volumeName: String, scanEpoch: Long): Int

    @Query("DELETE FROM source_revision WHERE state IN ('pending', 'waiting', 'blocked', 'rejected', 'capacity_hold')")
    suspend fun purgeAllIncompleteOnDenied(): Int

    @Query("UPDATE source_revision SET filename = '', folder = NULL WHERE state = 'complete'")
    suspend fun scrubAllCompletedNames(): Int

    @Transaction
    suspend fun commitScanPage(
        volumeCursorDao: VolumeCursorDao,
        cursor: VolumeCursorEntity,
        items: List<SourceRevisionEntity>,
    ) {
        if (items.isNotEmpty()) {
            upsertAll(items)
        }
        volumeCursorDao.upsert(cursor)
    }

    companion object {
        const val STATE_PENDING = "pending"
        const val STATE_SENDING = "sending"
        const val STATE_UNCERTAIN = "uncertain"
        const val STATE_WAITING = "waiting"
        const val STATE_CAPACITY_HOLD = "capacity_hold"
        const val STATE_BLOCKED = "blocked"
        const val STATE_REJECTED = "rejected"
        const val STATE_COMPLETE = "complete"
    }
}

@Database(
    entities = [InstallationEntity::class, VolumeCursorEntity::class, SourceRevisionEntity::class],
    version = 2,
    exportSchema = true,
)
abstract class PrivatePhotosDatabase : RoomDatabase() {
    abstract fun installationDao(): InstallationDao
    abstract fun volumeCursorDao(): VolumeCursorDao
    abstract fun sourceRevisionDao(): SourceRevisionDao

    companion object {
        val MIGRATION_1_2 = object : Migration(1, 2) {
            override fun migrate(db: SupportSQLiteDatabase) {
                db.execSQL("ALTER TABLE installation ADD COLUMN maxFileBytes INTEGER NOT NULL DEFAULT 67108864")
                db.execSQL("ALTER TABLE installation ADD COLUMN lastErrorCode TEXT")
                db.execSQL("ALTER TABLE installation ADD COLUMN receiptAuditCursor TEXT")
                db.execSQL("ALTER TABLE installation ADD COLUMN lastAuditedRecoveryEpoch TEXT NOT NULL DEFAULT ''")
                db.execSQL("ALTER TABLE installation ADD COLUMN lastPeriodicScanAtMs INTEGER")
                db.execSQL("ALTER TABLE source_revision ADD COLUMN mimeType TEXT NOT NULL DEFAULT 'image/jpeg'")
                db.execSQL("ALTER TABLE source_revision ADD COLUMN lastSeenScanEpoch INTEGER NOT NULL DEFAULT 0")
                db.execSQL("ALTER TABLE source_revision ADD COLUMN auditedEpoch TEXT")
            }
        }

        @Volatile
        private var instance: PrivatePhotosDatabase? = null

        @Volatile
        private var instanceContext: Context? = null

        fun getInstance(context: Context): PrivatePhotosDatabase {
            val appCtx = context.applicationContext
            val existing = instance
            if (existing != null && instanceContext === appCtx) {
                return existing
            }
            return synchronized(this) {
                val cur = instance
                if (cur != null && instanceContext === appCtx) {
                    cur
                } else {
                    Room.databaseBuilder(
                        appCtx,
                        PrivatePhotosDatabase::class.java,
                        "private_photos.db",
                    ).addMigrations(MIGRATION_1_2)
                        .build()
                        .also {
                            instance = it
                            instanceContext = appCtx
                        }
                }
            }
        }
    }
}
