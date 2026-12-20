-- Phase 1 initial relational schema matching DATABASE_DESIGN.md

CREATE TABLE devices (
    id TEXT PRIMARY KEY NOT NULL,
    peer_id TEXT NOT NULL,
    token_digest BLOB,
    display_name TEXT NOT NULL CHECK (length(display_name) BETWEEN 1 AND 80),
    android_version TEXT NOT NULL CHECK (length(android_version) BETWEEN 1 AND 32),
    app_version TEXT NOT NULL CHECK (length(app_version) BETWEEN 1 AND 32),
    enrolled_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL,
    last_success_ms INTEGER,
    auth_status TEXT NOT NULL CHECK (auth_status IN ('active', 'revoked')),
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
            AND token_digest IS NULL
        )
    )
);

CREATE TABLE images (
    id TEXT PRIMARY KEY NOT NULL,
    sha256 BLOB NOT NULL UNIQUE CHECK (length(sha256) = 32),
    storage_key TEXT NOT NULL UNIQUE,
    size_bytes INTEGER NOT NULL CHECK (size_bytes > 0),
    mime_type TEXT NOT NULL,
    width INTEGER NOT NULL CHECK (width > 0),
    height INTEGER NOT NULL CHECK (height > 0),
    stored_ms INTEGER NOT NULL,
    integrity TEXT NOT NULL CHECK (integrity IN ('verified', 'missing', 'corrupt')),
    verified_ms INTEGER NOT NULL
);

CREATE TABLE device_images (
    id TEXT PRIMARY KEY NOT NULL,
    device_id TEXT NOT NULL REFERENCES devices(id) ON DELETE RESTRICT,
    image_id TEXT NOT NULL REFERENCES images(id) ON DELETE RESTRICT,
    source_key TEXT NOT NULL,
    filename TEXT NOT NULL CHECK (length(CAST(filename AS BLOB)) BETWEEN 1 AND 255),
    folder TEXT CHECK (folder IS NULL OR length(CAST(folder AS BLOB)) <= 512),
    captured_ms INTEGER,
    backed_up_ms INTEGER NOT NULL,
    backup_status TEXT NOT NULL CHECK (backup_status = 'complete'),
    UNIQUE (device_id, source_key)
);

CREATE TABLE server_settings (
    id INTEGER PRIMARY KEY NOT NULL CHECK (id = 1),
    quota_bytes INTEGER NOT NULL CHECK (quota_bytes > 0),
    reserve_bytes INTEGER NOT NULL CHECK (reserve_bytes > 0),
    max_file_bytes INTEGER NOT NULL CHECK (
        max_file_bytes >= 1
        AND max_file_bytes <= 67108864
        AND max_file_bytes <= quota_bytes
    ),
    accepting INTEGER NOT NULL CHECK (accepting IN (0, 1)),
    version INTEGER NOT NULL CHECK (version >= 1)
);

INSERT INTO server_settings (
    id,
    quota_bytes,
    reserve_bytes,
    max_file_bytes,
    accepting,
    version
) VALUES (
    1,
    18000000000,
    4000000000,
    67108864,
    1,
    1
);
