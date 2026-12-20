-- no-transaction
PRAGMA foreign_keys = OFF;
BEGIN IMMEDIATE;

CREATE TABLE devices_new (
    id TEXT PRIMARY KEY NOT NULL,
    peer_id TEXT NOT NULL,
    token_digest BLOB,
    display_name TEXT NOT NULL CHECK (length(display_name) BETWEEN 1 AND 80),
    android_version TEXT NOT NULL CHECK (length(android_version) BETWEEN 1 AND 32),
    app_version TEXT NOT NULL CHECK (length(app_version) BETWEEN 1 AND 32),
    enrolled_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL,
    last_success_ms INTEGER,
    auth_status TEXT NOT NULL CHECK (auth_status IN ('active', 'revoked', 'removed')),
    revoked_ms INTEGER,
    reported_state TEXT CHECK (
        reported_state IS NULL
        OR reported_state IN ('enabled', 'paused', 'disabled', 'permission_blocked', 'capacity_hold')
    ),
    reported_pending INTEGER CHECK (
        reported_pending IS NULL
        OR (reported_pending >= 0 AND reported_pending <= 2147483647)
    ),
    reported_ms INTEGER,
    reported_blocked INTEGER CHECK (
        reported_blocked IS NULL
        OR (reported_blocked >= 0 AND reported_blocked <= 2147483647)
    ),
    reported_error TEXT CHECK (
        reported_error IS NULL
        OR reported_error IN (
            'permission',
            'original_unavailable',
            'unsupported_format',
            'too_large',
            'integrity',
            'network',
            'capacity'
        )
    ),
    CHECK (
        (
            auth_status = 'active'
            AND revoked_ms IS NULL
            AND token_digest IS NOT NULL
            AND length(token_digest) = 32
        )
        OR (
            auth_status = 'revoked'
            AND revoked_ms IS NOT NULL
            AND (token_digest IS NULL OR length(token_digest) = 32)
        )
        OR (
            auth_status = 'removed'
            AND revoked_ms IS NOT NULL
            AND token_digest IS NULL
        )
    )
);

INSERT INTO devices_new SELECT * FROM devices;
DROP TABLE devices;
ALTER TABLE devices_new RENAME TO devices;

CREATE UNIQUE INDEX idx_devices_active_peer_id
    ON devices(peer_id)
    WHERE auth_status = 'active';

CREATE UNIQUE INDEX idx_devices_token_digest
    ON devices(token_digest)
    WHERE token_digest IS NOT NULL;

CREATE INDEX idx_devices_enrolled_desc
    ON devices(enrolled_ms DESC, id DESC);

CREATE INDEX idx_devices_last_seen
    ON devices(last_seen_ms);

COMMIT;
PRAGMA foreign_keys = ON;
